//! Does a tool call name the vault's configuration? The one answer for a permission request: the
//! gateway refuses such a card, and no kept rule answers it before (`runner.rs`). Tauri-free.

use std::path::Path;

/// Does a permission request's tool input name a vault-config path?
/// Walks the file tools' path keys (`file_path`, `path`, `notebook_path`, `file`), a backend's
/// permission payload (`resources` strings, `metadata.files[].file`/`path` and their
/// `patch`/`patchText` headers), and nested objects under those keys. A file tool's path is split
/// on its separators only (`notes/How .git works.md` is a note); the names are
/// `vault_ops::is_unattended_protected`, shared with the shell-word rule.
///
/// `files` is the vault and the folder the tool's relative paths start from: a path is then also
/// followed through links (`vault_ops::writes_protected`, as the hook on Claude's edit tools does).
/// `None` for a shell request, whose `resources` are command text and not paths.
pub fn touches_vault_config(input: &serde_json::Value, files: Option<(&Path, &Path)>) -> bool {
    type Hit<'a> = &'a dyn Fn(&str) -> bool;

    let path_hit = |s: &str| {
        crate::vault_ops::is_unattended_protected(&s.replace('\\', "/"))
            || files.is_some_and(|(root, cwd)| crate::vault_ops::writes_protected(root, cwd, s))
    };

    /// A patch's file headers (`*** Update File:`, `*** Add File:`, `*** Delete File:`,
    /// `*** Move to:`, `Index:`, `+++ `, `--- `) naming a vault-config path. Kept to the header
    /// lines so patch content that merely mentions the word is not a target.
    fn patch_hits(patch: &str, path_hit: Hit) -> bool {
        const PREFIXES: [&str; 7] = [
            "*** Update File:",
            "*** Add File:",
            "*** Delete File:",
            "*** Move to:",
            "Index:",
            "+++ ",
            "--- ",
        ];
        patch.lines().any(|line| {
            let line = line.trim_start();
            PREFIXES.iter().any(|prefix| {
                line.strip_prefix(prefix)
                    .is_some_and(|rest| path_hit(rest.trim()))
            })
        })
    }

    fn any_string(v: &serde_json::Value, test: Hit) -> bool {
        match v {
            serde_json::Value::String(s) => test(s),
            serde_json::Value::Array(items) => items.iter().any(|i| any_string(i, test)),
            serde_json::Value::Object(map) => map.values().any(|i| any_string(i, test)),
            _ => false,
        }
    }

    /// `files` is either a list of path strings or file objects (`file`/`path` plus
    /// `patch`/`patchText`); patch strings are checked on their headers only.
    fn files_hit(v: &serde_json::Value, path_hit: Hit) -> bool {
        match v {
            serde_json::Value::String(s) => path_hit(s),
            serde_json::Value::Array(items) => items.iter().any(|i| files_hit(i, path_hit)),
            serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
                let lower = key.to_ascii_lowercase();
                if lower == "file" || lower.contains("path") {
                    any_string(value, path_hit)
                } else if lower == "patch" || lower == "patchtext" {
                    any_string(value, &|patch| patch_hits(patch, path_hit))
                } else {
                    files_hit(value, path_hit)
                }
            }),
            _ => false,
        }
    }

    fn walk(v: &serde_json::Value, path_hit: Hit) -> bool {
        match v {
            serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
                let lower = key.to_ascii_lowercase();
                if lower.contains("path") || lower == "file" {
                    any_string(value, path_hit)
                } else if lower == "files" {
                    files_hit(value, path_hit) || walk(value, path_hit)
                } else if lower == "resources" {
                    any_string(value, path_hit) || walk(value, path_hit)
                } else if lower == "patch" || lower == "patchtext" {
                    any_string(value, &|patch| patch_hits(patch, path_hit))
                } else {
                    walk(value, path_hit)
                }
            }),
            serde_json::Value::Array(items) => items.iter().any(|i| walk(i, path_hit)),
            _ => false,
        }
    }

    walk(input, &path_hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_config_guard_covers_path_keys_permission_payloads_and_patch_headers() {
        // the file tools' direct path keys
        assert!(touches_vault_config(
            &serde_json::json!({
                "file_path": ".obsidian/app.json"
            }),
            None
        ));
        assert!(touches_vault_config(
            &serde_json::json!({
                "path": "vault/.git/config"
            }),
            None
        ));
        // a permission payload with resources and file objects
        assert!(touches_vault_config(
            &serde_json::json!({
                "resources": [".obsidian/app.json"],
                "metadata": {"files": [{
                    "file": ".obsidian/app.json",
                    "patch": "Index: .obsidian/app.json\n--- a/.obsidian/app.json\n+++ b/.obsidian/app.json\n"
                }]}
            }),
            None
        ));
        assert!(touches_vault_config(
            &serde_json::json!({
                "resources": [".git/config"],
                "metadata": {"files": [{"file": ".git/config", "patch": "Index: .git/config"}]}
            }),
            None
        ));
        assert!(touches_vault_config(
            &serde_json::json!({
                "resources": [],
                "metadata": {"files": [{
                    "file": "other.txt",
                    "patch": "*** Begin Patch\n*** Update File: .obsidian/plugins/x/main.js\n@@\n*** End Patch"
                }]}
            }),
            None
        ));
        // patch header alone (no path-shaped field)
        assert!(touches_vault_config(
            &serde_json::json!({
                "patchText": "*** Add File: .git/hooks/pre-commit\n+#!/bin/sh"
            }),
            None
        ));
        // non-vacuity: a normal source file passes through the same shapes
        assert!(!touches_vault_config(
            &serde_json::json!({
                "resources": ["src/app.ts"],
                "metadata": {"files": [{
                    "file": "src/app.ts",
                    "patch": "Index: src/app.ts\n--- a/src/app.ts\n+++ b/src/app.ts\n+// .obsidian mention in content is not a target\n"
                }]}
            }),
            None
        ));
        assert!(!touches_vault_config(
            &serde_json::json!({
                "file_path": "src/app.ts"
            }),
            None
        ));
        // the agent's own settings, as a path and in a patch; not the skills beside them
        for input in [
            serde_json::json!({"file_path": "P/.claude/settings.local.json"}),
            serde_json::json!({"resources": [".claude/settings.json"]}),
            serde_json::json!({"patchText": "*** Add File: .claude/settings.json\n+{}"}),
        ] {
            assert!(touches_vault_config(&input, None), "{input}");
        }
        let skill = serde_json::json!({"file_path": ".claude/skills/tidy/SKILL.md"});
        assert!(!touches_vault_config(&skill, None));
        // every spelling a file system reads as the folder
        for spelled in [
            ".Obsidian/x",
            ".obsidian./x",
            ".obsidian\u{200c}/x",
            "git~1/x",
        ] {
            let input = serde_json::json!({"file_path": spelled});
            assert!(touches_vault_config(&input, None), "{spelled}");
        }
    }
}
