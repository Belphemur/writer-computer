use super::*;
use crate::agent::tool_table::ToolTable;
use tempfile::TempDir;

/// A table with one tool that reads a file and one that does not (no real backend's names).
fn table() -> ToolTable {
    ToolTable::parse(
        r#"{"tools":[
          {"name":"open_file","kind":"read","role":"read","args":{"primary":["file","path"]}},
          {"name":"find_text","kind":"search","args":{"primary":["query"]}},
          {"name":"list_dir","kind":"read","args":{"primary":["path"]}}
        ]}"#,
    )
    .unwrap()
}

fn touch(root: &Path, rels: &[&str]) {
    for r in rels {
        let p = root.join(r);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }
}

fn idx(rels: &[&str]) -> PathIndex {
    PathIndex::from_paths(rels.iter().map(|s| s.to_string()))
}

const SRC: &str = ".writer/chats/2026-12-01-0912-plan-the-review-ab12cd34.md";

/// A chat note whose user message attaches `context` and whose assistant message made `tools`
/// calls and `changes`.
fn turns(context: &str, tools: &str, changes: &str) -> Vec<Turn> {
    let md = format!(
        "---\nwriter-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c\n---\n\n\
         ## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\nQuestion.\n\n> context: {context}\n\n\
         ## assistant · 2026-11-17 09:13\n<!-- writer:msg {{\"id\":\"m1-a\",\"at\":2,\"reason\":\"completed\"}} -->\n\nAnswer.\n\n\
         <!-- writer:tools {tools} -->\n<!-- writer:changes {changes} -->\n"
    );
    chat_store::turns_of(&md)
}

fn call(tool: &str, key: &str, path: &str) -> String {
    format!(r#"{{"id":"t","tool":"{tool}","input":{{"{key}":"{path}"}},"outcome":"ok"}}"#)
}

fn changes(files: &[(&str, &str)]) -> String {
    let f: Vec<String> = files
        .iter()
        .map(|(p, s)| format!(r#"{{"path":"{p}","status":"{s}","added":1,"removed":0}}"#))
        .collect();
    format!(r#"{{"turnId":"t1","files":[{}]}}"#, f.join(","))
}

fn md(root: &Path, i: Option<&PathIndex>, tools: Option<&ToolTable>, t: &[Turn]) -> String {
    derive(root, SRC, t, Links { paths: i, tools }).groups_markdown()
}

#[test]
fn the_groups_come_in_order_each_note_once_in_its_first_group() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["Plan.md", "Brief.md", "Other.md", "src/run.py"]);
    let all = ["Plan.md", "Brief.md", "Other.md", "src/run.py"];
    let t = turns(
        "[[Brief]], selection of [[Plan]] (lines 1-2), [[Other]], Folder/, #client",
        &format!(
            "[{},{},{},{}]",
            call("open_file", "file", "Plan.md"),
            call("open_file", "file", "Brief.md"),
            call("find_text", "query", "Other.md"),
            call(
                "open_file",
                "path",
                &root.join("src/run.py").display().to_string()
            )
        ),
        &changes(&[("Plan.md", "modified"), ("Old.md", "deleted")]),
    );
    let i = idx(&all);
    let out = md(&root, Some(&i), Some(&table()), &t);
    assert_eq!(
        out,
        "**Changed**\n- [[Plan]]\n- Old.md (deleted)\n\n\
         **Read**\n- [[Brief]]\n- [[run.py]]\n\n\
         **Attached**\n- [[Other]]\n\n\
         **Chat**\n- [[2026-12-01-0912-plan-the-review-ab12cd34]]\n"
    );
    // the search tool is not a read, Plan is not repeated under Read or Attached
    assert!(!out.contains("find_text"));
    assert_eq!(out.matches("[[Plan]]").count(), 1);
}

#[test]
fn files_outside_the_vault_or_hidden_are_code_and_gone_files_are_dropped_from_read_and_attached() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["Here.md", ".obsidian/app.json"]);
    let t = turns(
        "[[Here]], [[Missing]]",
        &format!(
            "[{},{},{},{}]",
            call("open_file", "file", "/etc/hosts"),
            call("open_file", "file", ".obsidian/app.json"),
            call("open_file", "file", "Gone.md"),
            call("open_file", "file", "Here.md")
        ),
        &changes(&[
            ("../elsewhere/x.md", "modified"),
            (".hidden/y.md", "created"),
        ]),
    );
    let i = idx(&["Here.md"]);
    let out = md(&root, Some(&i), Some(&table()), &t);
    assert_eq!(
        out,
        "**Changed**\n- `../elsewhere/x.md`\n- `.hidden/y.md`\n\n\
         **Read**\n- `/etc/hosts`\n- `.obsidian/app.json`\n- [[Here]]\n\n\
         **Chat**\n- [[2026-12-01-0912-plan-the-review-ab12cd34]]\n"
    );
    assert!(
        !out.contains("Gone") && !out.contains("Missing"),
        "gone files are dropped"
    );
}

#[test]
fn a_file_the_index_does_not_know_is_code_text() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["Known.md", "Unknown.md"]);
    let t = turns(
        "",
        "[]",
        &changes(&[("Known.md", "modified"), ("Unknown.md", "created")]),
    );
    let i = idx(&["Known.md"]);
    let out = md(&root, Some(&i), None, &t);
    assert!(out.contains("- [[Known]]\n- `Unknown.md`\n"), "{out}");
}

#[test]
fn link_text_is_the_file_name_and_the_folder_only_when_the_name_is_ambiguous() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    let all = ["a/Plan.md", "b/Plan.md", "c/Solo.md"];
    touch(&root, &all);
    let t = turns(
        "",
        "[]",
        &changes(&[
            ("a/Plan.md", "modified"),
            ("b/Plan.md", "modified"),
            ("c/Solo.md", "modified"),
        ]),
    );
    let i = idx(&all);
    let out = md(&root, Some(&i), None, &t);
    assert!(
        out.contains("- [[a/Plan]]\n- [[b/Plan]]\n- [[Solo]]\n"),
        "{out}"
    );
}

#[test]
fn without_an_index_the_link_text_is_the_plain_file_name() {
    // no index (not ready): never a folder, even for a name that is ambiguous, and a context
    // link is checked on disk
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["a/Plan.md", "b/Plan.md", "Brief.md"]);
    let t = turns(
        "[[Brief]], [[Nope]]",
        "[]",
        &changes(&[("a/Plan.md", "modified"), ("b/Plan.md", "modified")]),
    );
    let out = md(&root, None, None, &t);
    assert!(out.contains("- [[Plan]]\n- [[Plan]]\n"), "{out}");
    assert!(out.contains("**Attached**\n- [[Brief]]\n"), "{out}");
    assert!(!out.contains("Nope"));
}

#[test]
fn a_group_is_capped_and_says_how_many_more() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    let n = MAX_CHANGED + 3;
    let names: Vec<String> = (0..n).map(|i| format!("N{i:03}.md")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    touch(&root, &refs);
    let pairs: Vec<(&str, &str)> = refs.iter().map(|r| (*r, "modified")).collect();
    let calls: Vec<String> = refs
        .iter()
        .map(|r| call("open_file", "file", &format!("R{r}")))
        .collect();
    // read files: MAX_READ + 2 distinct existing ones
    for r in refs.iter().take(MAX_READ + 2) {
        touch(&root, &[&format!("R{r}")]);
    }
    let t = turns("", &format!("[{}]", calls.join(",")), &changes(&pairs));
    let i = idx(&refs);
    let out = md(&root, Some(&i), Some(&table()), &t);
    assert_eq!(out.matches("- [[N").count(), MAX_CHANGED);
    assert!(out.contains("- and 3 more\n"), "{out}");
    // the read files are not indexed (a code text), capped on their own
    let read = out.split("**Read**\n").nth(1).unwrap();
    let read = read.split("\n\n").next().unwrap();
    assert_eq!(
        read.lines().filter(|l| l.starts_with("- `R")).count(),
        MAX_READ
    );
    assert!(read.ends_with("- and 2 more"), "{read}");
}

#[test]
fn the_section_is_appended_and_empty_notes_add_nothing() {
    let none = Notes::default();
    assert_eq!(none.append_to("Summary.\n"), "Summary.\n".trim_end());
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    let n = derive(
        &root,
        SRC,
        &turns("", "[]", &changes(&[])),
        Links::default(),
    );
    assert!(n.section().starts_with("\n\n## Notes\n\n**Chat**\n"));
    assert_eq!(
        n.append_to("Text\n"),
        "Text\n\n## Notes\n\n**Chat**\n- [[2026-12-01-0912-plan-the-review-ab12cd34]]"
    );
}

#[test]
fn only_the_read_role_lists_a_file_and_a_folder_or_the_root_lists_nothing() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["Folder/Inner.md"]);
    let abs_root = root.display().to_string();
    let t = turns(
        "",
        &format!(
            "[{},{},{},{},{}]",
            // a read-kind tool without the role: a listing, never a note
            call("list_dir", "path", "Folder"),
            call("list_dir", "path", &abs_root),
            call("list_dir", "path", "Folder/Inner.md"),
            // the role tool on the root or a folder: nothing to link
            call("open_file", "file", &abs_root),
            call("open_file", "file", "Folder")
        ),
        &changes(&[]),
    );
    let i = idx(&["Folder/Inner.md"]);
    let out = md(&root, Some(&i), Some(&table()), &t);
    assert!(!out.contains("**Read**"), "{out}");
    assert!(
        !out.contains(&abs_root) && !out.contains("Folder\n"),
        "{out}"
    );
}

#[test]
fn the_latest_status_of_a_changed_file_wins() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    touch(&root, &["Plan.md"]);
    let i = idx(&["Plan.md"]);
    // deleted, then created again: a link; created, then deleted: plain text
    let t = turns(
        "",
        "[]",
        &changes(&[("Plan.md", "deleted"), ("Plan.md", "created")]),
    );
    assert!(md(&root, Some(&i), None, &t).contains("**Changed**\n- [[Plan]]\n"));
    let t = turns(
        "",
        "[]",
        &changes(&[("Plan.md", "created"), ("Plan.md", "deleted")]),
    );
    assert!(md(&root, Some(&i), None, &t).contains("**Changed**\n- Plan.md (deleted)\n"));
}

#[test]
fn only_a_trailing_notes_section_of_the_agent_is_dropped() {
    // trailing: dropped
    let t = strip_own_notes("Summary.\n\n## Notes\n\n- [[Invented]]\n");
    assert_eq!(t, "Summary.");
    // prose in the middle: content, kept
    let mid = "Summary.\n\n## Notes\n\nThe client wants it Friday.\n\n## Open items\n\nNone.\n";
    assert_eq!(strip_own_notes(mid), mid);
    // inside a code fence: kept
    let fenced = "Summary.\n\n```md\n## Notes\n- x\n```\n";
    assert_eq!(strip_own_notes(fenced), fenced);
    // followed by an H1: kept
    let h1 = "Summary.\n\n## Notes\n\nprose\n\n# Appendix\n\nmore\n";
    assert_eq!(strip_own_notes(h1), h1);
    // a fenced heading after a real trailing one does not save it
    let t = strip_own_notes("A.\n\n## Notes\n\n```\n# comment\n```\n");
    assert_eq!(t, "A.");
    // appending never removes anything
    let n = derive(Path::new("/nope"), SRC, &[], Links::default());
    let out = n.append_to(mid);
    assert!(out.starts_with(mid.trim_end()) && out.contains("\n\n## Notes\n\n**Chat**"));
}
