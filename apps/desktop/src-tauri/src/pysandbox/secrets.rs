//! The secrets of an online run (ADR 2026-12-02): which values may be injected, the env names they
//! get, and the scrubber that takes them out of the output before the agent reads it. Pure: the
//! values come from the app (`plugin_secrets`) over the CLI socket and are never written anywhere
//! by this module.

use crate::secret_consumers::{is_env_name, Consumer};

/// The consumer the Python feature contributes: the agent's online runs.
pub const CONSUMER: Consumer = Consumer {
    id: crate::secret_consumers::AGENT,
    label: "Agent",
    check: check_agent_secret,
    scoped_by_project: true,
};

/// The agent's rule for a secret (`shared/secret-rules.json`): an env-shaped name the sandbox does
/// not set itself, and a value long enough to be scrubbed. Applied when the secret is granted and
/// again each time a value is read for a run, so a value changed since is refused too. The message
/// never quotes the value.
pub fn check_agent_secret(id: &str, value: &str) -> Result<(), String> {
    if !is_env_name(id) {
        return Err(
            "EINVAL: a secret the agent may use is named like an environment variable (JIRA_TOKEN: capitals, digits and underscores, starting with a letter)"
                .into(),
        );
    }
    if crate::secret_consumers::is_reserved_name(id) {
        return Err(format!(
            "EINVAL: {id} is a variable the sandbox sets itself; use another name"
        ));
    }
    let min = crate::secret_consumers::rules().agent_min_value_bytes;
    if value.len() < min {
        return Err(format!(
            "EINVAL: a secret the agent may use has at least {min} bytes"
        ));
    }
    Ok(())
}

/// The `secrets` parameter: names, one per line (commas and spaces also separate), without
/// duplicates. An empty or malformed name is refused here, before anything is asked of the app.
pub fn parse_names(text: &str) -> Result<Vec<String>, String> {
    let names = crate::secret_consumers::split_names(text);
    if let Some(bad) = names.iter().find(|n| !is_env_name(n)) {
        return Err(format!(
            "secrets= takes names like JIRA_TOKEN, one per line ({} characters is not one)",
            bad.chars().count().min(64)
        ));
    }
    Ok(names)
}

/// The hash of one online call, computed by the app from what it observed: the script, the
/// requirements it will install, the secret set, the contents of the staged files (`staged`,
/// `stage::content_digest`) and the timeout. What a one-shot approval ticket is tied to, so a changed script,
/// dependency list, secret set or file needs a new approval. Fields are length-prefixed so two
/// different calls never hash alike by shifting text between fields. Names only, never a value.
pub fn call_digest(
    code: &str,
    requirements: &[String],
    names: &[String],
    staged: &str,
    timeout_secs: u64,
) -> String {
    let mut sorted: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut buf = String::new();
    let mut field = |s: &str| buf.push_str(&format!("{}:{s};", s.len()));
    field(code);
    field(&requirements.join("\n"));
    field(&sorted.join(","));
    field(staged);
    field(&timeout_secs.to_string());
    crate::hash::sha256_hex(buf.as_bytes())
}

/// What the app decides on, and what the approval card shows: the call as the app observed it
/// (never as a client said it) after staging.
#[derive(Debug)]
pub struct RunCall<'a> {
    pub names: &'a [String],
    pub digest: &'a str,
    pub code: &'a str,
    pub requirements: &'a [String],
    /// The files staged for the script (paths relative to the vault).
    pub files: &'a [String],
    pub timeout_secs: u64,
}

/// `(NAME, value)` pairs; a redacted `Debug`, so no log line or error can carry a value.
#[derive(Default)]
pub struct SecretPairs(pub Vec<(String, String)>);

impl std::fmt::Debug for SecretPairs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretPairs(<{} redacted>)", self.0.len())
    }
}

/// The message of a call that waits for the user's approval: no value was read.
pub const WAITING: &str = "Waiting for the user to approve the secrets for this run; call again with the same arguments after they answer";

/// Why a run that names secrets did not start. The text is what the agent reads: names and
/// counts, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    /// Writer asked the user (a card is open); nothing was read.
    Waiting,
    /// A name the agent may not use, or a value that fails the rules at read time.
    Refused(String),
    /// The store or the chat could not answer: nothing else is tried.
    Unavailable(String),
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Denied::Waiting => f.write_str(WAITING),
            Denied::Refused(m) | Denied::Unavailable(m) => f.write_str(m),
        }
    }
}

/// Decides whether a run may have its secrets, and gives their values: the app's own approval
/// (grants, the project's "Always allow" or a one-shot ticket) and the Keychain read. Called by
/// `run` after the files are staged and before anything executes.
pub trait Approver: Sync {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied>;
}

/// `[NAME]`, what a scrubbed value becomes.
pub fn placeholder(name: &str) -> String {
    format!("[{name}]")
}

fn replace_all(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        return hay.to_vec();
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// One stream with every value replaced by `[NAME]`, longest first so a value that holds another
/// is not left half-replaced. Works on the kept bytes, before they are decoded, at the true join:
/// when the stream was cut (`kept.cut > 0`), a value the cut split is left as a piece at the end
/// of the head and a piece at the start of the tail, and a piece of at least 2 bytes there is
/// replaced too (a piece of 1 byte is all that may remain). A stream that was not cut is not
/// seam-scrubbed: nothing was split. Catches exact values only: a script that encodes the value
/// first is not caught (the approval is the guard for that).
pub fn scrub_stream(kept: &crate::process_run::Kept, values: &[(String, String)]) -> String {
    let mut ordered: Vec<&(String, String)> =
        values.iter().filter(|(_, v)| !v.is_empty()).collect();
    ordered.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    let (mut head, mut tail) = (kept.head.clone(), kept.tail.clone());
    if kept.cut == 0 {
        // not cut: one contiguous buffer, whatever way it was held
        head.append(&mut tail);
    } else {
        for (name, value) in &ordered {
            let v = value.as_bytes();
            for k in (2..v.len()).rev() {
                if head.ends_with(&v[..k]) {
                    head.truncate(head.len() - k);
                    head.extend_from_slice(placeholder(name).as_bytes());
                    break;
                }
            }
            for k in (2..v.len()).rev() {
                if tail.starts_with(&v[v.len() - k..]) {
                    let mut next = placeholder(name).into_bytes();
                    next.extend_from_slice(&tail[k..]);
                    tail = next;
                    break;
                }
            }
        }
    }
    for (name, value) in &ordered {
        let with = placeholder(name).into_bytes();
        head = replace_all(&head, value.as_bytes(), &with);
        tail = replace_all(&tail, value.as_bytes(), &with);
    }
    head.extend_from_slice(&tail);
    String::from_utf8_lossy(&head).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_run::Kept;

    fn v(n: &str, s: &str) -> (String, String) {
        (n.into(), s.into())
    }

    fn whole(text: &str) -> Kept {
        Kept {
            head: text.as_bytes().to_vec(),
            ..Kept::default()
        }
    }

    fn cut(head: &[u8], tail: &[u8]) -> Kept {
        Kept {
            head: head.to_vec(),
            tail: tail.to_vec(),
            cut: 100,
        }
    }

    #[test]
    fn a_printed_value_comes_back_as_its_name() {
        let vals = [v("JIRA_TOKEN", "sentinel-12345678")];
        assert_eq!(
            scrub_stream(&whole("token=sentinel-12345678!"), &vals),
            "token=[JIRA_TOKEN]!"
        );
    }

    #[test]
    fn the_longer_value_goes_first() {
        let vals = [v("A_KEY", "abcdefgh"), v("B_KEY", "abcdefgh-and-more")];
        assert_eq!(scrub_stream(&whole("abcdefgh-and-more"), &vals), "[B_KEY]");
    }

    #[test]
    fn a_value_split_by_the_cut_leaves_no_piece_of_two_bytes_or_more() {
        let value = "sentinel-12345678";
        let vals = [v("K_TOKEN", value)];
        // the middle of the value was cut away: "sentinel-123" then "45678"
        let out = scrub_stream(&cut(b"head sentinel-123", b"45678 tail"), &vals);
        assert!(
            !out.contains("sentinel-") && !out.contains("45678"),
            "{out}"
        );
        assert_eq!(out, "head [K_TOKEN][K_TOKEN] tail");
        // after a byte that is not UTF-8 the decoded text shifts, the bytes do not
        let mut head = vec![0xff];
        head.extend_from_slice(b"sentinel-123");
        let out = scrub_stream(&cut(&head, b"45678"), &vals);
        for k in 2..=value.len() {
            for from in 0..=value.len() - k {
                assert!(
                    !out.contains(&value[from..from + k]),
                    "{} in {out}",
                    &value[from..from + k]
                );
            }
        }
        assert!(out.contains("[K_TOKEN]"), "{out}");
        // one byte of the value is all that may remain
        let out = scrub_stream(&cut(b"x sentinel-1234567", b"8 y"), &vals);
        assert!(!out.contains("sentinel") && !out.contains("34567"), "{out}");
    }

    /// Through the real reader and the real scrubber: whatever the size of the stream and wherever
    /// the value sits, no fragment of 2 bytes or more survives. This is what a stream of between
    /// cap/2 and cap bytes got wrong (a head and a tail that were never cut, scrubbed apart).
    #[test]
    fn no_fragment_survives_at_any_offset_around_the_halves_and_the_cap() {
        use crate::process_run::{read_kept, Keep};
        const VALUE: &str = "sentinel-Zq93-VALUE";
        let cap: u64 = 64;
        let vals = [v("K_TOKEN", VALUE)];
        let fragments: Vec<&str> = (2..=VALUE.len())
            .flat_map(|k| (0..=VALUE.len() - k).map(move |f| &VALUE[f..f + k]))
            .collect();
        for n in (VALUE.len()..=(cap as usize * 2 + 20)).rev() {
            for at in 0..=n - VALUE.len() {
                let mut stream = vec![b'x'; n];
                stream[at..at + VALUE.len()].copy_from_slice(VALUE.as_bytes());
                let kept = read_kept(&mut std::io::Cursor::new(&stream), Keep::Ends, cap);
                let out = scrub_stream(&kept, &vals);
                for f in &fragments {
                    assert!(!out.contains(f), "n={n} at={at}: {f} survived in {out}");
                }
            }
        }
    }

    /// The reproduced leak: a stream a little over cap/2, whole value across the half-way byte.
    #[test]
    fn a_value_straddling_the_half_of_a_stream_a_little_over_half_the_cap_is_scrubbed() {
        use crate::process_run::{read_kept, Keep};
        let cap: u64 = 64 * 1024;
        let half = (cap / 2) as usize;
        let value = "sentinel-Zq93-VALUE-and-more";
        let mut stream = vec![b'x'; half - 10];
        stream.extend_from_slice(value.as_bytes());
        stream.extend(std::iter::repeat_n(b'x', 100));
        assert!(stream.len() < cap as usize);
        let kept = read_kept(&mut std::io::Cursor::new(&stream), Keep::Ends, cap);
        assert_eq!(kept.cut, 0);
        let out = scrub_stream(&kept, &[v("K_TOKEN", value)]);
        assert!(!out.contains("sentinel") && !out.contains("more"), "leaked");
        assert!(out.contains("[K_TOKEN]"));
    }

    #[test]
    fn a_stream_that_was_not_cut_is_not_seam_scrubbed() {
        let vals = [v("K_TOKEN", "sentinel-12345678")];
        // a piece of the value at the very end is ordinary text when nothing was cut
        assert_eq!(
            scrub_stream(&whole("ends with sentinel-12"), &vals),
            "ends with sentinel-12"
        );
        // the cut of the OTHER stream does not matter: each stream carries its own
        let uncut = Kept {
            head: b"sentinel-12".to_vec(),
            ..Kept::default()
        };
        assert_eq!(scrub_stream(&uncut, &vals), "sentinel-12");
    }

    #[test]
    fn a_changed_script_argument_file_or_secret_set_is_a_different_call() {
        let names = ["A_KEY".to_string()];
        let reqs = ["requests".to_string()];
        let base = call_digest("print(1)", &reqs, &names, "files-1", 30);
        assert_eq!(base, call_digest("print(1)", &reqs, &names, "files-1", 30));
        for other in [
            call_digest("print(2)", &reqs, &names, "files-1", 30),
            call_digest("print(1)", &[], &names, "files-1", 30),
            call_digest("print(1)", &reqs, &["B_KEY".to_string()], "files-1", 30),
            // a staged file changed
            call_digest("print(1)", &reqs, &names, "files-2", 30),
            // a longer timeout is a different call
            call_digest("print(1)", &reqs, &names, "files-1", 31),
            // text moved between fields is not the same call
            call_digest("print(1)\n", &reqs, &names, "files-1", 30),
        ] {
            assert_ne!(base, other);
        }
        let two = ["B_KEY".to_string(), "A_KEY".to_string()];
        let rev = ["A_KEY".to_string(), "B_KEY".to_string()];
        assert_eq!(
            call_digest("x", &[], &two, "", 30),
            call_digest("x", &[], &rev, "", 30)
        );
    }

    #[test]
    fn names_are_env_shaped_and_one_per_line() {
        assert_eq!(parse_names("A_B\nC1, A_B").unwrap(), ["A_B", "C1"]);
        assert!(parse_names("jira").is_err());
        assert!(parse_names("1A").is_err());
        assert!(parse_names("").unwrap().is_empty());
    }

    /// The same cases the web side runs.
    #[test]
    fn the_shared_agent_cases_hold_and_a_refusal_never_quotes_the_value() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/secret-rules.json")).unwrap();
        for c in cases["cases"]["agent"].as_array().unwrap() {
            let (name, value) = (c["name"].as_str().unwrap(), c["value"].as_str().unwrap());
            let got = check_agent_secret(name, value);
            assert_eq!(got.is_ok(), c["ok"].as_bool().unwrap(), "{name}");
            if let Err(e) = got {
                assert!(!e.contains(value), "{e}");
            }
        }
    }

    #[test]
    fn secret_pairs_and_denials_carry_no_value_in_debug() {
        let p = SecretPairs(vec![v("A_KEY", "sentinel-12345678")]);
        assert!(!format!("{p:?}").contains("sentinel"));
    }
}
