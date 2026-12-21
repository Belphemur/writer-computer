//! A rename or a move keeps the links inside drawings working (ADR 2026-12-21, spec
//! `SPECs/link-rewrite-by-file-kind-spec.md`): through `relocate::plan` / `apply` on a fixture
//! vault, for a plain `.excalidraw` and for a `.excalidraw.md` in each encoding, with every byte
//! the rename does not own kept.

use super::*;
use crate::code_files::{with_policy_for_test, Policy};
use crate::index::Index;
use crate::relocate::{apply, plan, Plan};
use lz::compress_to_base64;

/// The elements of every test drawing: a box linking `[[Old]]` (version 3), one with an alias and
/// a heading, a URL that names `Old`, a text element whose text links `[[Old]]`, a deleted box that
/// still links it, and a link to a note that never moves.
const ELEMENTS: &str = r#"[{"id":"linkAAAA","type":"rectangle","version":3,"versionNonce":7,"isDeleted":false,"link":"[[Old]]"},{"id":"linkBBBB","type":"rectangle","version":1,"versionNonce":8,"isDeleted":false,"link":"[[Old#Part|the part]]"},{"id":"urlCCCCC","type":"rectangle","version":1,"versionNonce":9,"isDeleted":false,"link":"https://example.com/Old"},{"id":"textDDDD","type":"text","version":2,"versionNonce":10,"isDeleted":false,"text":"see [[Old]]","originalText":"see [[Old]]","link":null},{"id":"goneEEEE","type":"rectangle","version":5,"versionNonce":11,"isDeleted":true,"link":"[[Old]]"},{"id":"keepFFFF","type":"rectangle","version":4,"versionNonce":12,"isDeleted":false,"link":"[[Other]]"}]"#;

fn scene_json() -> String {
    format!(
        r#"{{"type":"excalidraw","version":2,"source":"https://excalidraw.com","elements":{ELEMENTS},"appState":{{"gridSize":null}},"files":{{}}}}"#
    )
}

/// What the rename changes in the data, written out: the three live links of `Old` and their
/// versions; everything else is the same text.
fn renamed_scene_json() -> String {
    scene_json()
        .replace(
            r#""version":3,"versionNonce":7,"isDeleted":false,"link":"[[Old]]""#,
            r#""version":4,"versionNonce":7,"isDeleted":false,"link":"[[New]]""#,
        )
        .replace(
            r#""version":1,"versionNonce":8,"isDeleted":false,"link":"[[Old#Part|the part]]""#,
            r#""version":2,"versionNonce":8,"isDeleted":false,"link":"[[New#Part|the part]]""#,
        )
        .replace(
            r#""version":2,"versionNonce":10,"isDeleted":false,"text":"see [[Old]]","originalText":"see [[Old]]""#,
            r#""version":3,"versionNonce":10,"isDeleted":false,"text":"see [[New]]","originalText":"see [[New]]""#,
        )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Enc {
    Json,
    Compressed,
}

/// The sections around the data, with `{OLD}` where the file names the note.
fn drawing_note(data: &str, enc: Enc, eol: &str, old: &str) -> String {
    let body = match enc {
        Enc::Json => format!("```json\n{data}\n```"),
        Enc::Compressed => format!("```compressed-json\n{}\n```", compress_to_base64(data)),
    };
    let text = format!(
        "---\n\nexcalidraw-plugin: parsed\ntags: [excalidraw]\n\n---\nTyped above the data: [[{old}]]\n\n# Excalidraw Data\n\n## Text Elements\nsee [[{old}]] ^textDDDD\n\n## Element Links\nlinkAAAA: [[{old}]]\n\nlinkBBBB: [[{old}#Part|the part]]\n\nkeepFFFF: [[Other]]\n\n## Reviewer comments\nKeep this line as it is.   \n\n## Embedded Files\nf1e2d3c4b5a6978877665544: [[{old}]]\n\n%%\n## Drawing\n{body}\n%%\n"
    );
    text.replace('\n', eol)
}

struct Vault {
    _v: TempDir,
    _d: TempDir,
    root: PathBuf,
    index: Index,
}

fn vault(files: &[(&str, &str)]) -> Vault {
    let v = TempDir::new().unwrap();
    let d = TempDir::new().unwrap();
    let root = v.path().canonicalize().unwrap();
    for (p, c) in files {
        let abs = root.join(p);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, c).unwrap();
    }
    let index = Index::open_for_cli(&root, Some(d.path())).unwrap();
    Vault {
        _v: v,
        _d: d,
        root,
        index,
    }
}

impl Vault {
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn rename(&self, from: &str, to: &str) -> Plan {
        let p = plan(&self.root, &self.index, from, to, true).unwrap();
        apply(&p).unwrap();
        p
    }
}

/// The data of a drawing note as the codec reads it back: the `link` of each live element by id.
fn links_in(text: &str, path: &str) -> Vec<(String, String)> {
    let parsed = md::parse(text, md::format_of(path).unwrap()).unwrap();
    md::elements(&parsed.scene)
        .iter()
        .filter(|e| !md::is_deleted(e))
        .filter_map(|e| Some((e["id"].as_str()?.to_string(), md::link_of(e)?.to_string())))
        .collect()
}

#[test]
fn a_plain_drawing_follows_a_renamed_note_and_every_other_byte_stays() {
    let v = vault(&[("Old.md", "# Old\n"), ("Arch.excalidraw", &scene_json())]);
    let p = v.rename("Old.md", "New.md");
    assert_eq!(v.read("Arch.excalidraw"), renamed_scene_json());
    assert_eq!(p.links(), 3, "the plan counts the links it rewrote");
    assert_eq!(p.edits.len(), 1);
}

#[test]
fn a_drawing_note_in_json_agrees_with_itself_after_a_rename() {
    for eol in ["\n", "\r\n"] {
        let note = drawing_note(&scene_json(), Enc::Json, eol, "Old");
        let v = vault(&[("Old.md", "# Old\n"), ("Arch.excalidraw.md", &note)]);
        v.rename("Old.md", "New.md");
        let want = drawing_note(&renamed_scene_json(), Enc::Json, eol, "New");
        assert_eq!(v.read("Arch.excalidraw.md"), want, "eol {eol:?}");
    }
}

#[test]
fn a_drawing_note_in_compressed_json_agrees_with_itself_after_a_rename() {
    let note = drawing_note(&scene_json(), Enc::Compressed, "\n", "Old");
    let v = vault(&[("Old.md", "# Old\n"), ("Arch.excalidraw.md", &note)]);
    v.rename("Old.md", "New.md");
    let after = v.read("Arch.excalidraw.md");
    // everything outside the data block is the Markdown rewrite of it; the block holds the same
    // data as a drawing note written from the renamed scene
    let want = drawing_note(&renamed_scene_json(), Enc::Compressed, "\n", "New");
    let outside = |t: &str| {
        let (head, rest) = t.split_once("```compressed-json\n").unwrap();
        (
            head.to_string(),
            rest.split_once("\n```").unwrap().1.to_string(),
        )
    };
    assert_eq!(outside(&after), outside(&want));
    let data = |t: &str| md::parse(t, md::Format::Md).unwrap().scene;
    assert_eq!(data(&after), data(&want));
    // and the data, read back through the codec, holds the new links
    let links = links_in(&after, "Arch.excalidraw.md");
    assert!(
        links.contains(&("linkAAAA".into(), "[[New]]".into())),
        "{links:?}"
    );
    assert!(links.contains(&("linkBBBB".into(), "[[New#Part|the part]]".into())));
    assert!(links.contains(&("urlCCCCC".into(), "https://example.com/Old".into())));
    assert!(links.contains(&("keepFFFF".into(), "[[Other]]".into())));
}

#[test]
fn the_switched_off_feature_gives_the_same_edits() {
    let on = vault(&[
        ("Old.md", "# Old\n"),
        ("Arch.excalidraw", &scene_json()),
        (
            "Arch2.excalidraw.md",
            &drawing_note(&scene_json(), Enc::Compressed, "\n", "Old"),
        ),
    ]);
    let on_plan = plan(&on.root, &on.index, "Old.md", "New.md", true).unwrap();
    let off_policy = Policy {
        features_off: ["excalidraw".to_string()].into(),
        ..Policy::default()
    };
    let (off_edits, off_files) = with_policy_for_test(off_policy, || {
        let off = vault(&[
            ("Old.md", "# Old\n"),
            ("Arch.excalidraw", &scene_json()),
            (
                "Arch2.excalidraw.md",
                &drawing_note(&scene_json(), Enc::Compressed, "\n", "Old"),
            ),
        ]);
        let p = plan(&off.root, &off.index, "Old.md", "New.md", true).unwrap();
        apply(&p).unwrap();
        (
            p.edits
                .iter()
                .map(|e| (e.rel.clone(), e.after.clone(), e.links))
                .collect::<Vec<_>>(),
            (off.read("Arch.excalidraw"), off.read("Arch2.excalidraw.md")),
        )
    });
    let mut on_edits: Vec<_> = on_plan
        .edits
        .iter()
        .map(|e| (e.rel.clone(), e.after.clone(), e.links))
        .collect();
    on_edits.sort();
    let mut off_edits = off_edits;
    off_edits.sort();
    assert_eq!(on_edits, off_edits);
    assert_eq!(off_files.0, renamed_scene_json());
}

#[test]
fn a_moved_image_follows_in_the_embedded_files_of_a_drawing_note() {
    let note = drawing_note(&scene_json(), Enc::Json, "\n", "Old").replace(
        "f1e2d3c4b5a6978877665544: [[Old]]",
        "f1e2d3c4b5a6978877665544: [[assets/pic.png]]",
    );
    let v = vault(&[("assets/pic.png", "x"), ("Arch.excalidraw.md", &note)]);
    let p = v.rename("assets/pic.png", "media/pic.png");
    assert_eq!(
        v.read("Arch.excalidraw.md"),
        note.replace("[[assets/pic.png]]", "[[media/pic.png]]")
    );
    assert_eq!(p.links(), 1);
}

#[test]
fn an_unparsable_drawing_is_reported_and_left_exactly_as_it_is() {
    let v = vault(&[("Old.md", "# Old\n"), ("Arch.excalidraw", &scene_json())]);
    // the index saw a good drawing; by the time of the rename the file is broken
    let broken = "{ not json [[Old]]";
    std::fs::write(v.root.join("Arch.excalidraw"), broken).unwrap();
    let p = plan(&v.root, &v.index, "Old.md", "New.md", true).unwrap();
    assert_eq!(p.unreadable, ["Arch.excalidraw"]);
    assert!(p.edits.is_empty());
    apply(&p).unwrap();
    assert_eq!(v.read("Arch.excalidraw"), broken);
}

#[test]
fn a_folder_move_and_the_drawing_itself_moving_keep_the_links_working() {
    // a path-qualified link follows the note into the folder
    let data = scene_json().replace("[[Old", "[[docs/Old");
    let v = vault(&[("docs/Old.md", "# Old\n"), ("Arch.excalidraw", &data)]);
    v.rename("docs", "notes");
    // the deleted element is not rewritten
    let want = renamed_scene_json()
        .replace("[[New", "[[notes/Old")
        .replace(
            r#""isDeleted":true,"link":"[[Old]]""#,
            r#""isDeleted":true,"link":"[[docs/Old]]""#,
        );
    assert_eq!(v.read("Arch.excalidraw"), want);
    // the drawing itself moves: a relative link follows it
    let rel = scene_json().replace("[[Old]]", "[[./Old]]");
    let v = vault(&[("Old.md", "# Old\n"), ("Arch.excalidraw", &rel)]);
    v.rename("Arch.excalidraw", "sub/Arch.excalidraw");
    let after = v.read("sub/Arch.excalidraw");
    assert!(after.contains(r#""link":"[[../Old]]""#), "{after}");
}

#[test]
fn a_drawing_note_with_no_data_block_is_a_note_and_a_damaged_block_is_left_alone() {
    // nothing to disagree with: the Markdown is rewritten as in any note
    let bare = "---\ntags: [excalidraw]\n---\nSee [[Old]]\n";
    let v = vault(&[("Old.md", "# Old\n"), ("Bare.excalidraw.md", bare)]);
    let p = v.rename("Old.md", "New.md");
    assert_eq!(
        v.read("Bare.excalidraw.md"),
        "---\ntags: [excalidraw]\n---\nSee [[New]]\n"
    );
    assert!(p.unreadable.is_empty());
    // a data block that does not read is reported and kept exactly as it is
    let good = drawing_note(&scene_json(), Enc::Compressed, "\n", "Old");
    let damaged = good.replacen("N4Ig", "!!!!", 1);
    let v = vault(&[("Old.md", "# Old\n"), ("Dmg.excalidraw.md", &good)]);
    std::fs::write(v.root.join("Dmg.excalidraw.md"), &damaged).unwrap();
    let p = plan(&v.root, &v.index, "Old.md", "New.md", true).unwrap();
    assert_eq!(p.unreadable, ["Dmg.excalidraw.md"]);
    apply(&p).unwrap();
    assert_eq!(v.read("Dmg.excalidraw.md"), damaged);
}

#[test]
fn feature_off_discovery_reads_what_the_kinds_own_reader_finds() {
    // a link only inside a compressed block (no Markdown copy of it), and one spelled with a JSON
    // escape in a plain drawing: neither is in the raw text, both are found with the feature off
    let data = r#"{"type":"excalidraw","version":2,"elements":[{"id":"linkAAAA","type":"rectangle","version":3,"isDeleted":false,"link":"[[Old]]"}],"appState":{},"files":{}}"#;
    let only_in_block = format!(
        "---\n\n---\n# Excalidraw Data\n\n%%\n## Drawing\n```compressed-json\n{}\n```\n%%\n",
        compress_to_base64(data)
    );
    assert!(!only_in_block.to_lowercase().contains("old"));
    let escaped = scene_json().replace("[[Old]]", "[[\\u004fld]]");
    let off = Policy {
        features_off: ["excalidraw".to_string()].into(),
        ..Policy::default()
    };
    with_policy_for_test(off, || {
        let v = vault(&[
            ("Old.md", "# Old\n"),
            ("Block.excalidraw.md", &only_in_block),
            ("Esc.excalidraw", &escaped),
        ]);
        v.rename("Old.md", "New.md");
        let block = links_in(&v.read("Block.excalidraw.md"), "Block.excalidraw.md");
        assert!(
            block.contains(&("linkAAAA".into(), "[[New]]".into())),
            "{block:?}"
        );
        assert!(v.read("Esc.excalidraw").contains("[[New]]"));
    });
}

#[test]
fn a_mistyped_data_fence_is_a_damaged_block_not_an_absent_one() {
    let note = drawing_note(&scene_json(), Enc::Json, "\n", "Old").replace("```json", "```jsno");
    let v = vault(&[("Old.md", "# Old\n"), ("Odd.excalidraw.md", &note)]);
    let p = plan(&v.root, &v.index, "Old.md", "New.md", true).unwrap();
    assert_eq!(p.unreadable, ["Odd.excalidraw.md"]);
    apply(&p).unwrap();
    assert_eq!(v.read("Odd.excalidraw.md"), note);
}
