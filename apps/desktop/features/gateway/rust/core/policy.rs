//! Gateway policy: allowlist/pairing rules, sender and device attribution, thresholds
//! (SPECs/server-mode-spec.md §6.2–§6.3, §6.7). Pure data; the engine enforces it.

use crate::agent::events::PermissionDecision;
use crate::features::gateway::core::config::GatewayConfig;
use std::collections::HashMap;
use std::path::Path;

/// The one-time pairing code's lifetime (10 minutes).
pub const PAIRING_TTL_MS: u64 = 10 * 60 * 1000;
/// A pairing room is closed after at most this long after joining.
pub const PAIRING_ROOM_MAX_MS: u64 = 2 * 60 * 1000;
/// Pair `/pair` attempts per Matrix sender within [`PAIR_ATTEMPT_WINDOW_MS`].
pub const PAIR_ATTEMPTS_MAX: usize = 5;
pub const PAIR_ATTEMPT_WINDOW_MS: u64 = 60 * 1000;
/// Pairing-room joins per sender within [`PAIR_JOIN_WINDOW_MS`], and the window.
pub const PAIR_JOINS_PER_SENDER: usize = 3;
pub const PAIR_JOIN_WINDOW_MS: u64 = 10 * 60 * 1000;
/// User turns per allowlisted user per minute (refused with one line over this).
pub const USER_TURNS_PER_MINUTE: usize = 5;
pub const USER_TURN_WINDOW_MS: u64 = 60 * 1000;

/// Is a message from this sender eligible for chat commands / messages / approvals? The one
/// fail-closed rule: allowlisted, a device id is present, and that device is verified.
pub fn sender_allowed(
    config: &GatewayConfig,
    sender: &str,
    device: Option<&str>,
    verified: bool,
) -> bool {
    config.allowed(sender) && device.is_some_and(|d| !d.trim().is_empty()) && verified
}

/// What a verified reaction means on an approval card.
pub fn approval_reaction(key: &str) -> Option<PermissionDecision> {
    // an emoji may carry the presentation selector: it looks the same to the user
    match key.strip_suffix('\u{fe0f}').unwrap_or(key) {
        "✅" => Some(PermissionDecision::Allow),
        "❌" => Some(PermissionDecision::Deny),
        _ => None,
    }
}

/// Is `code` the shape of a pairing code: 8 characters of base32 (A-Z, 2-7)?
pub fn is_pairing_code_shape(code: &str) -> bool {
    code.len() == 8 && code.chars().all(|c| matches!(c, 'A'..='Z' | '2'..='7'))
}

/// Normalise a submitted code (uppercase, trimmed) before hashing.
pub fn normalize_pairing_code(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

/// Sliding-window counters keyed by sender/user id: counts only, bounded by pruning.
#[derive(Debug, Default, Clone)]
pub struct WindowCounter {
    seen: HashMap<String, Vec<u64>>,
}

impl WindowCounter {
    /// Record an event at `now` and return whether it is within `max` events of the last
    /// `window_ms`. Over the limit returns `false` and does not record the extra event.
    pub fn allow(&mut self, key: &str, now: u64, max: usize, window_ms: u64) -> bool {
        let cutoff = now.saturating_sub(window_ms);
        let entry = self.seen.entry(key.to_string()).or_default();
        entry.retain(|t| *t > cutoff && *t <= now);
        if entry.len() >= max {
            return false;
        }
        entry.push(now);
        true
    }

    /// [`Self::allow`] for an event that happened at `at` and is handled at `now`: a backlog
    /// counts in the minutes it was written, not as one burst. A time ahead of `now` is `now`
    /// (a wrong clock never opens the window), and times never run backwards, because the
    /// window keeps only what is not newer than the time it is given.
    pub fn allow_at(&mut self, key: &str, at: u64, now: u64, max: usize, window_ms: u64) -> bool {
        let newest = self
            .seen
            .get(key)
            .and_then(|seen| seen.iter().copied().filter(|t| *t <= now).max());
        let at = at.min(now).max(newest.unwrap_or(0));
        self.allow(key, at, max, window_ms)
    }

    /// Count events for `key` inside the window at `now` (tests / status).
    #[allow(dead_code)]
    pub fn count(&mut self, key: &str, now: u64, window_ms: u64) -> usize {
        let cutoff = now.saturating_sub(window_ms);
        let entry = self.seen.entry(key.to_string()).or_default();
        entry.retain(|t| *t > cutoff && *t <= now);
        entry.len()
    }
}

/// Does a permission request's tool input name a vault-config path (`.obsidian` or `.git`)?
/// Walks the file tools' path keys (`file_path`, `path`, `notebook_path`, `file`), OpenCode's
/// permission payload (`resources` strings, `metadata.files[].file`/`path` and their
/// `patch`/`patchText` headers), and nested objects under those keys. A file tool's path is split
/// on its separators only (`notes/How .git works.md` is a note); the folder names are
/// `vault_ops::is_protected_name`, shared with the shell-word rule.
///
/// `files` is the vault and the folder the tool's relative paths start from: a path is then also
/// followed through links (`vault_ops::writes_protected`, as the hook on Claude's edit tools does).
/// `None` for a shell request, whose `resources` are command text and not paths.
pub fn touches_vault_config(input: &serde_json::Value, files: Option<(&Path, &Path)>) -> bool {
    type Hit<'a> = &'a dyn Fn(&str) -> bool;

    let path_hit = |s: &str| {
        s.split(['/', '\\'])
            .any(crate::vault_ops::is_protected_name)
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

    /// `files` is either a list of path strings or OpenCode's file objects (`file`/`path` plus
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
    fn sender_must_be_allowlisted_with_a_verified_device() {
        let mut c = GatewayConfig::default();
        c.allow_once("@a:m");
        assert!(sender_allowed(&c, "@a:m", Some("DEV"), true));
        assert!(!sender_allowed(&c, "@b:m", Some("DEV"), true));
        assert!(!sender_allowed(&c, "@a:m", None, true));
        assert!(!sender_allowed(&c, "@a:m", Some(""), true));
        assert!(!sender_allowed(&c, "@a:m", Some("DEV"), false));
    }

    #[test]
    fn reactions_map_to_allow_deny_and_ignore_the_rest() {
        assert_eq!(approval_reaction("✅"), Some(PermissionDecision::Allow));
        assert_eq!(approval_reaction("❌"), Some(PermissionDecision::Deny));
        assert_eq!(approval_reaction("👍"), None);
        // the emoji presentation selector is stripped once, and nothing else is accepted
        assert_eq!(
            approval_reaction("\u{2705}\u{fe0f}"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            approval_reaction("\u{274c}\u{fe0f}"),
            Some(PermissionDecision::Deny)
        );
        assert_eq!(approval_reaction("\u{2705}\u{fe0f}\u{fe0f}"), None);
        assert_eq!(approval_reaction("\u{fe0f}"), None);
    }

    #[test]
    fn pairing_code_shape_is_eight_base32_chars() {
        assert!(is_pairing_code_shape("ABCD2345"));
        assert!(!is_pairing_code_shape("ABCD234"));
        assert!(!is_pairing_code_shape("ABCD0189"));
        assert!(!is_pairing_code_shape("abcd2345"));
        assert_eq!(normalize_pairing_code(" abcd2345 "), "ABCD2345");
    }

    #[test]
    fn vault_config_guard_covers_path_keys_opencode_payloads_and_patch_headers() {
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
        // OpenCode's edit/write/apply_patch permission payload shape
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

    #[test]
    fn a_backlog_is_counted_when_it_was_written() {
        let mut c = WindowCounter::default();
        let now = 10_000_000;
        for i in 0..10 {
            assert!(c.allow_at("@a", 1_000_000 + i * 30_000, now, 5, 60_000));
        }
        // the same instant keeps the limit
        for i in 0..10 {
            assert_eq!(c.allow_at("@b", 1_000_000, now, 5, 60_000), i < 5);
        }
        // a future time is now, and an older time than the newest counted is the newest
        for i in 0..10 {
            assert_eq!(c.allow_at("@c", now + i * 60_000, now, 5, 60_000), i < 5);
            assert!(!c.allow_at("@b", i, now, 5, 60_000));
        }
    }

    #[test]
    fn window_counter_limits_and_expires() {
        let mut c = WindowCounter::default();
        for i in 0..5 {
            assert!(c.allow("@a", 1000 + i, 5, 60_000));
        }
        assert!(!c.allow("@a", 1006, 5, 60_000));
        assert!(c.allow("@b", 1006, 5, 60_000));
        assert!(c.allow("@a", 62_000, 5, 60_000));
        assert_eq!(c.count("@a", 62_001, 60_000), 1);
    }
}
