//! Chat notes as the `chat` file kind (ADR 2026-12-01): indexed for their links and their text,
//! found only by kind, never listed. Synthetic vaults in temp dirs.

use super::graph::NeighborQuery;
use super::names::{NameCache, NameFilter};
use super::*;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::TempDir;

const PARENT: &str = "Projects/Demo/.chats/2026-12-01-0912-plan-the-review-aaaaaaaa.md";
const CHILD: &str = "Projects/Demo/.chats/2026-12-01-1000-continue-bbbbbbbb.md";
const OWN: &str = ".writer/chats/2026-12-01-1100-no-project-cccccccc.md";

fn chat(id: &str, title: &str, extra: &str, body: &str) -> String {
    format!(
        "---\nwriter-chat-id: {id}\nwriter-chat-title: {title}\nwriter-chat-backend: claude\n\
         writer-chat-preview: {title} preview\nwriter-chat-pinned: false\n{extra}---\n\n\
         ## user · 2026-12-01 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\n{body}\n"
    )
}

struct V {
    vault: TempDir,
    data: TempDir,
}

impl V {
    fn write(&self, rel: &str, content: &str) {
        let p = self.vault.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
    fn index(&self) -> Index {
        Index::open_for_cli(self.vault.path(), Some(self.data.path())).unwrap()
    }
}

/// A vault with a note, a parent chat that mentions it, a child that branched from the parent, a
/// vault-level chat, and hidden folders that must stay unread.
fn vault() -> V {
    let v = V {
        vault: TempDir::new().unwrap(),
        data: TempDir::new().unwrap(),
    };
    v.write("Notes/Plan.md", "# Plan\nThe quarterly plan.\n");
    v.write(
        PARENT,
        &chat(
            "aaaaaaaa-0000-4000-8000-000000000001",
            "Plan the review",
            "",
            "Please read [[Plan]] about #client and the zebracrossing issue.\n\n> context: [[Plan]], #client",
        ),
    );
    v.write(
        CHILD,
        &chat(
            "bbbbbbbb-0000-4000-8000-000000000002",
            "Continue",
            "branched-from: \"[[2026-12-01-0912-plan-the-review-aaaaaaaa]]\"\nwriter-chat-parent: aaaaaaaa-0000-4000-8000-000000000001\nwriter-chat-branch-message: m1\nwriter-chat-branched-at: 5\n",
            "Carry on.",
        ),
    );
    v.write(
        OWN,
        &chat(
            "cccccccc-0000-4000-8000-000000000003",
            "No project",
            "",
            "A vault chat about zebracrossing.",
        ),
    );
    v.write(
        ".hidden/.chats/x.md",
        "---\nwriter-chat-id: x\n---\nzebracrossing\n",
    );
    v.write(".git/.chats/x.md", "zebracrossing\n");
    v.write(".obsidian/notes.md", "zebracrossing\n");
    v.write("Notes/.secret/y.md", "zebracrossing\n");
    v.write(".writer/config", "{}");
    v.write(".writer/other/z.md", "zebracrossing\n");
    v.write("Projects/Demo/.chats/assets/pasted.md", "zebracrossing\n");
    v
}

fn all_paths(index: &Index) -> Vec<String> {
    index
        .read(|c| {
            let mut st = c.prepare("SELECT path FROM files ORDER BY path")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

#[test]
fn chat_notes_of_projects_and_the_vault_are_indexed_as_the_chat_kind_and_no_other_dot_folder() {
    let v = vault();
    let index = v.index();
    let mut want: Vec<String> = [OWN, "Notes/Plan.md", CHILD, PARENT]
        .into_iter()
        .map(String::from)
        .collect();
    want.sort();
    assert_eq!(all_paths(&index), want);
    let kind = |p: &str| -> String {
        index
            .read(|c| Ok(c.query_row("SELECT kind FROM files WHERE path = ?1", [p], |r| r.get(0))?))
            .unwrap()
    };
    assert_eq!(kind(PARENT), "chat");
    assert_eq!(kind(OWN), "chat");
    assert_eq!(kind("Notes/Plan.md"), "note");
}

#[test]
fn a_chat_contributes_links_and_text_but_no_properties_tags_or_tasks() {
    let v = vault();
    let index = v.index();
    let props: Vec<String> = index
        .properties()
        .unwrap()
        .into_iter()
        .map(|p| p.key)
        .collect();
    assert!(
        !props
            .iter()
            .any(|k| k.starts_with("writer-chat") || k == "branched-from"),
        "{props:?}"
    );
    // the `#client` of the chat's context line is no tag of the vault
    let tags = index.tags().unwrap();
    assert!(tags.iter().all(|t| t.tag != "client"), "{tags:?}");
    let rows: i64 = index
        .read(|c| {
            Ok(c.query_row(
                "SELECT (SELECT COUNT(*) FROM props) + (SELECT COUNT(*) FROM tags) + (SELECT COUNT(*) FROM headings) + (SELECT COUNT(*) FROM tasks)",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(rows, 1, "only the plain note's heading is a row"); // `# Plan`
}

#[test]
fn the_branch_link_is_a_property_edge_so_backlinks_show_the_children() {
    let v = vault();
    let index = v.index();
    // the parent's children, derived: the notes whose `branched-from` property points at it
    let children: Vec<(String, bool, Option<String>)> = index
        .backlinks(PARENT)
        .unwrap()
        .into_iter()
        .map(|b| (b.source, b.link.in_fm, b.link.target))
        .collect();
    assert_eq!(
        children,
        vec![(CHILD.to_string(), true, Some(PARENT.to_string()))]
    );
    // a chat-to-note edge: the plain note's backlinks name the chats that mention it
    let mut sources: Vec<String> = index
        .backlinks("Notes/Plan.md")
        .unwrap()
        .into_iter()
        .map(|b| b.source)
        .collect();
    sources.sort();
    sources.dedup();
    assert_eq!(sources, vec![PARENT.to_string()]);
}

#[test]
fn the_graph_has_the_chat_to_chat_and_chat_to_note_edges() {
    let v = vault();
    let index = v.index();
    let hood = index.neighbors(PARENT, &NeighborQuery::default()).unwrap();
    let paths: Vec<&str> = hood.nodes.iter().map(|n| n.node.path.as_str()).collect();
    assert!(
        paths.contains(&CHILD) && paths.contains(&"Notes/Plan.md"),
        "{paths:?}"
    );
    let label = |n: &str| {
        hood.edges
            .iter()
            .find(|e| e.target == n)
            .and_then(|e| e.label.clone())
    };
    assert_eq!(
        label("2026-12-01-0912-plan-the-review-aaaaaaaa").as_deref(),
        Some("branched-from")
    );
}

#[test]
fn chats_are_out_of_the_default_search_and_in_the_chats_scope() {
    let v = vault();
    let index = v.index();
    let hits = |q: &str, kinds: &[&str]| -> Vec<String> {
        let opts = SearchOptions {
            kinds: kinds.iter().map(|k| k.to_string()).collect(),
            ..SearchOptions::default()
        };
        let mut p: Vec<String> = index
            .search(q, &opts)
            .unwrap()
            .hits
            .into_iter()
            .map(|h| h.path)
            .collect();
        p.sort();
        p
    };
    // the default (All): not one chat, whatever the query is
    assert_eq!(hits("zebracrossing", &[]), Vec::<String>::new());
    assert_eq!(hits("quarterly", &[]), vec!["Notes/Plan.md".to_string()]);
    // the Chats scope (the chip, or `kind:chat` in the query)
    let want = vec![OWN.to_string(), PARENT.to_string()];
    assert_eq!(hits("zebracrossing", &["chat"]), want);
    assert_eq!(hits("zebracrossing kind:chat", &[]), want);
    // a chat's title and its first message are searchable, its front matter keys are not
    assert!(hits("continue", &["chat"]).contains(&CHILD.to_string()));
    assert!(hits("writer-chat-backend", &["chat"]).is_empty());
    // a filter-only query lists chats in their scope and nothing by default
    assert_eq!(hits("kind:chat", &[]).len(), 3);
    // the kinds the palette offers: chat is one, and scoped
    let listed = kinds::listed(&crate::code_files::policy());
    assert!(listed.iter().any(|k| k.id == "chat" && k.scoped));
    assert!(listed.iter().filter(|k| k.id != "chat").all(|k| !k.scoped));
}

#[test]
fn chats_are_out_of_quick_open_the_listing_folders_and_orphans() {
    let v = vault();
    let cache = Arc::new(NameCache::default());
    let generation = cache.reset();
    let feed = Arc::clone(&cache);
    let index = Index::open(OpenParams {
        root: v.vault.path().to_path_buf(),
        app_data_dir: v.data.path().to_path_buf(),
        cancel: Arc::new(AtomicBool::new(false)),
        on_change: Some(Arc::new(move |b| feed.apply(generation, &b).unwrap())),
    })
    .unwrap();
    cache.bind(
        generation,
        index.root().to_path_buf(),
        index.db_path().to_path_buf(),
    );
    index.refresh_blocking().unwrap();
    // Quick Open: the chats' file names (and anything in them) match nothing
    for q in ["plan", "continue", "2026-12-01", "review", "chats"] {
        let found: Vec<String> = cache
            .search(q, 50, &NameFilter::default())
            .unwrap()
            .matches
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert!(
            found
                .iter()
                .all(|p| !p.contains(".chats") && !p.contains(".writer")),
            "{q}: {found:?}"
        );
    }
    assert_eq!(cache.len(), 1, "only the plain note is a listed name");
    // the file listing, the folders, the summary and the orphan list
    let page = index.query_files(&FileFilter::default()).unwrap();
    assert_eq!(
        page.rows
            .iter()
            .map(|r| r.path.as_str())
            .collect::<Vec<_>>(),
        ["Notes/Plan.md"]
    );
    let folders: Vec<String> = index
        .list_folders(None)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(folders, ["Notes"]);
    assert_eq!(index.vault_summary().unwrap().files, 1);
    assert_eq!(index.orphans().unwrap(), Vec::<String>::new());
    assert_eq!(
        index
            .find_files_by_name("2026-12-01-0912-plan-the-review-aaaaaaaa.md", None)
            .unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_saved_chat_is_picked_up_by_the_watcher_feed_and_removed_with_its_file() {
    let v = vault();
    let index = v.index();
    let root = v.vault.path().canonicalize().unwrap();
    let late = "Projects/Demo/.chats/2026-12-01-1200-late-dddddddd.md";
    v.write(
        late,
        &chat(
            "dddddddd-0000-4000-8000-000000000004",
            "Late",
            "",
            "pelicancrossing",
        ),
    );
    index.index_paths_blocking(vec![root.join(late)]).unwrap();
    let page = index
        .search(
            "pelicancrossing",
            &SearchOptions {
                kinds: vec!["chat".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    // a hidden file that is not a chat note is refused even when its event arrives
    v.write(".hidden/.chats/q.md", "pelicancrossing\n");
    index
        .index_paths_blocking(vec![root.join(".hidden/.chats/q.md")])
        .unwrap();
    assert!(!all_paths(&index).iter().any(|p| p.starts_with(".hidden")));
    // deleting the chats folder drops its rows
    fs::remove_dir_all(root.join("Projects/Demo/.chats")).unwrap();
    index
        .index_paths_blocking(vec![root.join("Projects/Demo/.chats")])
        .unwrap();
    assert!(!all_paths(&index).iter().any(|p| p.contains(".chats")));
}

#[test]
fn with_the_agent_off_chat_notes_are_not_read_at_all() {
    let v = vault();
    let index = v.index();
    assert_eq!(all_paths(&index).len(), 4);
    let mut off = crate::code_files::Policy::default();
    off.features_off.insert("agent".into());
    *index.shared.policy_override.lock() = Some(off);
    index.refresh_blocking().unwrap();
    // not plain notes either: not in the index at all
    assert_eq!(all_paths(&index), vec!["Notes/Plan.md".to_string()]);
    *index.shared.policy_override.lock() = None;
    index.refresh_blocking().unwrap();
    assert_eq!(all_paths(&index).len(), 4);
}

#[test]
fn a_chat_with_an_image_embed_and_no_links_is_in_no_unresolved_isolated_or_stats_listing() {
    let v = V {
        vault: TempDir::new().unwrap(),
        data: TempDir::new().unwrap(),
    };
    v.write("Notes/Plan.md", "# Plan\nAlone.\n");
    v.write(
        PARENT,
        &chat(
            "aaaaaaaa-0000-4000-8000-000000000001",
            "Plan the review",
            "",
            "look ![[Projects/Demo/.chats/assets/pasted-1.png]] and [[Missing Note]]",
        ),
    );
    let index = v.index();
    index.refresh_blocking().unwrap();
    // the chat's own image is no edge at all; its link to a missing note is a chat's, not the vault's
    let edges: Vec<String> = index
        .links(PARENT)
        .unwrap()
        .into_iter()
        .map(|l| l.raw)
        .collect();
    assert_eq!(
        edges,
        ["Missing Note"],
        "the chat's assets are not link targets"
    );
    assert!(index.unresolved().unwrap().is_empty());
    assert_eq!(index.isolated_notes().unwrap(), ["Notes/Plan.md"]);
    assert_eq!(index.graph_stats().unwrap().unresolved, 0);
}

#[test]
fn only_the_chat_kind_has_a_path_rule_and_reads_links_and_text_only() {
    use crate::index::kinds::{registry, IndexAs};
    let owners: Vec<&str> = registry()
        .iter()
        .filter(|k| k.path_rule.is_some())
        .map(|k| k.id)
        .collect();
    assert_eq!(owners, ["chat"]);
    for k in registry() {
        assert_eq!(
            matches!(k.index_as, IndexAs::LinksAndText { .. }),
            k.id == "chat",
            "{}",
            k.id
        );
    }
}

#[test]
fn the_message_comments_of_a_chat_are_not_searchable_text() {
    let v = V {
        vault: TempDir::new().unwrap(),
        data: TempDir::new().unwrap(),
    };
    v.write(
        PARENT,
        &chat(
            "aaaaaaaa-0000-4000-8000-000000000001",
            "Plan the review",
            "",
            "the harbour plan\n<!-- writer:changes {\"files\":[{\"path\":\"secretfilename.md\"}]} -->\n<!-- writer:tools [{\"tool\":\"Bash\",\"input\":{\"command\":\"zebrabash\"}}] -->",
        ),
    );
    let index = v.index();
    index.refresh_blocking().unwrap();
    let hits = |q: &str| -> usize {
        let opts = SearchOptions {
            kinds: vec!["chat".into()],
            ..SearchOptions::default()
        };
        index.search(q, &opts).unwrap().hits.len()
    };
    assert_eq!(hits("harbour"), 1, "the words of the chat are");
    assert_eq!(hits("secretfilename"), 0, "the `writer:*` comments are not");
    assert_eq!(hits("zebrabash"), 0);
}

#[test]
fn a_folder_scope_keeps_only_the_chats_under_that_folder_and_no_scope_is_unchanged() {
    let v = vault();
    let index = v.index();
    let hits = |q: &str, folder: Option<&str>| -> Result<Vec<String>, IndexError> {
        let opts = SearchOptions {
            kinds: vec!["chat".into()],
            folder: folder.map(str::to_string),
            ..SearchOptions::default()
        };
        let mut p: Vec<String> = index
            .search(q, &opts)?
            .hits
            .into_iter()
            .map(|h| h.path)
            .collect();
        p.sort();
        Ok(p)
    };
    // no scope: both the project's chat and the vault's own, as before
    assert_eq!(
        hits("zebracrossing", None).unwrap(),
        vec![OWN.to_string(), PARENT.to_string()]
    );
    // a project's chats folder (hidden folder, trailing slash tolerated), and the vault's own
    assert_eq!(
        hits("zebracrossing", Some("Projects/Demo/.chats")).unwrap(),
        vec![PARENT.to_string()]
    );
    assert_eq!(
        hits("zebracrossing", Some("Projects/Demo/.chats/")).unwrap(),
        vec![PARENT.to_string()]
    );
    assert_eq!(
        hits("zebracrossing", Some(".writer/chats")).unwrap(),
        vec![OWN.to_string()]
    );
    // a sibling folder that shares the prefix is not inside it
    assert!(hits("zebracrossing", Some("Projects/Dem"))
        .unwrap()
        .is_empty());
    // a scope that climbs out is refused
    assert!(matches!(
        hits("zebracrossing", Some("Projects/../.writer/chats")),
        Err(IndexError::Invalid(_))
    ));
}

#[test]
fn with_the_agent_off_a_folder_scope_over_the_chats_folders_finds_nothing() {
    let v = vault();
    let index = v.index();
    let scoped = |folder: &str| {
        let opts = SearchOptions {
            kinds: vec!["chat".into()],
            folder: Some(folder.into()),
            ..SearchOptions::default()
        };
        index.search("zebracrossing", &opts).map(|p| p.hits.len())
    };
    assert_eq!(scoped("Projects/Demo/.chats").unwrap(), 1);
    let mut off = crate::code_files::Policy::default();
    off.features_off.insert("agent".into());
    *index.shared.policy_override.lock() = Some(off);
    index.refresh_blocking().unwrap();
    // the kind is gone with the feature, and so are the rows under both folders
    assert!(matches!(
        scoped("Projects/Demo/.chats"),
        Ok(0) | Err(IndexError::Invalid(_))
    ));
    assert!(matches!(
        scoped(".writer/chats"),
        Ok(0) | Err(IndexError::Invalid(_))
    ));
    *index.shared.policy_override.lock() = None;
}
