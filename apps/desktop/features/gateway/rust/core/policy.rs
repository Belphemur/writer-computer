//! Gateway policy: allowlist/pairing rules, sender and device attribution, thresholds
//! (SPECs/server-mode-spec.md §6.2–§6.3, §6.7). Pure data; the engine enforces it.

use crate::features::gateway::core::config::GatewayConfig;
use std::collections::HashMap;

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
    fn pairing_code_shape_is_eight_base32_chars() {
        assert!(is_pairing_code_shape("ABCD2345"));
        assert!(!is_pairing_code_shape("ABCD234"));
        assert!(!is_pairing_code_shape("ABCD0189"));
        assert!(!is_pairing_code_shape("abcd2345"));
        assert_eq!(normalize_pairing_code(" abcd2345 "), "ABCD2345");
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
