//! Block ids on tables in the index (`blocks`, SPECs/charts-spec.md "Block ids on tables"): a
//! `^id` line after a table is recorded with the table's line range and found by `Index::block`.
//! Which lines name which table is `md_table::named_tables` (its own tests and
//! `shared/block-id-vectors.json`); these pin what the index stores and keeps current. Synthetic
//! vaults in temp dirs.

use super::tests::{write, Fixture};
use super::*;
use tempfile::TempDir;

fn vault(notes: &[(&str, &str)]) -> (Fixture, Index) {
    let fx = Fixture {
        vault: TempDir::new().unwrap(),
        data: TempDir::new().unwrap(),
    };
    for (rel, text) in notes {
        write(fx.vault.path(), rel, text);
    }
    let index = Index::open_for_cli(fx.vault.path(), Some(fx.data.path())).unwrap();
    (fx, index)
}

fn range(b: &Option<BlockRange>) -> Option<(&str, u32, u32, u32)> {
    b.as_ref()
        .map(|b| (b.kind.as_str(), b.start_line, b.end_line, b.id_line))
}

fn ids(index: &Index, path: &str) -> Vec<String> {
    index
        .read(|c| {
            let mut st = c.prepare(
                "SELECT b.block_id FROM blocks b JOIN files f ON f.id = b.file_id \
                 WHERE f.path = ?1 ORDER BY b.id_line",
            )?;
            let rows = st.query_map([path], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<String>, _>>()?)
        })
        .unwrap()
}

const BUDGET: &str = "---\ntags: [money]\n---\n# Budget\n\n| month | revenue |\n| --- | --- |\n| Jan | 10 |\n| Feb | 12 |\n\n^sales-q3\n\nAfter.\n";

#[test]
fn a_table_with_an_id_is_recorded_with_its_lines() {
    let (_fx, index) = vault(&[("Budget.md", BUDGET), ("Plain.md", "| a |\n| - |\n| 1 |\n")]);
    let b = index.block("Budget.md", "sales-q3").unwrap();
    assert_eq!(range(&b), Some(("table", 6, 9, 11)));
    assert_eq!(b.unwrap().id, "sales-q3");
    // the caret is optional and the id matches without regard to case
    assert_eq!(
        range(&index.block("Budget.md", "^Sales-Q3").unwrap()),
        Some(("table", 6, 9, 11))
    );
    // a table without an id records nothing
    assert!(ids(&index, "Plain.md").is_empty());
}

#[test]
fn a_missing_id_and_an_unknown_note_are_told_apart() {
    let (_fx, index) = vault(&[("Budget.md", BUDGET)]);
    assert_eq!(index.block("Budget.md", "nope").unwrap(), None);
    let err = index.block("Nowhere.md", "sales-q3").unwrap_err();
    assert!(err.to_string().contains("not in the index"), "{err}");
}

#[test]
fn two_tables_each_with_its_id() {
    let text = "| a |\n| - |\n| 1 |\n\n^one\n\nText.\n\n| b |\n| - |\n| 2 |\n| 3 |\n^two\n";
    let (_fx, index) = vault(&[("Two.md", text)]);
    assert_eq!(ids(&index, "Two.md"), ["one", "two"]);
    assert_eq!(
        range(&index.block("Two.md", "one").unwrap()),
        Some(("table", 1, 3, 5))
    );
    // the id directly under the last row names the table and is not one of its rows
    assert_eq!(
        range(&index.block("Two.md", "two").unwrap()),
        Some(("table", 9, 12, 13))
    );
}

#[test]
fn ids_in_code_comments_and_front_matter_are_not_indexed() {
    let fenced = "```\n| a |\n| - |\n\n^in-fence\n```\n";
    let commented = "| a |\n| - |\n\n%%\n^in-comment\n%%\n\n<!--\n| b |\n| - |\n\n^in-html\n-->\n";
    let front = "---\nnote: |\n  | a |\n  | - |\n\n  ^in-front\n---\nBody\n";
    let (_fx, index) = vault(&[
        ("Fenced.md", fenced),
        ("Commented.md", commented),
        ("Front.md", front),
    ]);
    for path in ["Fenced.md", "Commented.md", "Front.md"] {
        assert!(ids(&index, path).is_empty(), "{path}");
    }
}

#[test]
fn an_edit_renames_or_removes_the_id_incrementally() {
    let (_fx, index) = vault(&[
        ("Budget.md", BUDGET),
        ("Other.md", "| x |\n| - |\n\n^keep\n"),
    ]);
    let root = &index.root().to_path_buf();
    write(
        root,
        "Budget.md",
        &BUDGET.replace("^sales-q3", "^sales-2026"),
    );
    let changed = index
        .index_paths_blocking(vec![root.join("Budget.md")])
        .unwrap();
    assert_eq!(changed, vec!["Budget.md"]);
    assert_eq!(index.block("Budget.md", "sales-q3").unwrap(), None);
    assert_eq!(
        range(&index.block("Budget.md", "sales-2026").unwrap()),
        Some(("table", 6, 9, 11))
    );
    // the id gone (text glued under it makes it no block id): nothing is left behind
    write(
        root,
        "Budget.md",
        &BUDGET.replace("^sales-q3\n", "^sales-2026\nmore text\n"),
    );
    index
        .index_paths_blocking(vec![root.join("Budget.md")])
        .unwrap();
    assert!(ids(&index, "Budget.md").is_empty());
    // the other note was not touched
    assert_eq!(ids(&index, "Other.md"), ["keep"]);
    // a deleted note takes its ids with it
    std::fs::remove_file(root.join("Other.md")).unwrap();
    index
        .index_paths_blocking(vec![root.join("Other.md")])
        .unwrap();
    let left: i64 = index
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM blocks", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn an_index_from_before_blocks_is_rebuilt_with_them() {
    let (fx, index) = vault(&[("Budget.md", BUDGET)]);
    let db = index.db_path().to_path_buf();
    drop(index);
    {
        // what a schema 10 index looks like to the opener: an older version and no `blocks` rows
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute("DELETE FROM blocks", []).unwrap();
        c.execute(
            "UPDATE meta SET value = '10' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
    }
    let index = Index::open_for_cli(fx.vault.path(), Some(fx.data.path())).unwrap();
    let st = index.status().unwrap();
    assert!(
        st.rebuilt_reason
            .as_deref()
            .unwrap()
            .contains("schema version"),
        "{st:?}"
    );
    assert_eq!(
        range(&index.block("Budget.md", "sales-q3").unwrap()),
        Some(("table", 6, 9, 11))
    );
}
