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
    check_agent_secret_name(id)?;
    check_agent_secret_value(value)
}

/// The name half of [`check_agent_secret`]: needs no value, so it applies before the user is asked.
pub fn check_agent_secret_name(id: &str) -> Result<(), String> {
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
    Ok(())
}

/// The value half of [`check_agent_secret`]: needs the value, so it applies after the approval.
pub fn check_agent_secret_value(value: &str) -> Result<(), String> {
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
/// requirements it will install, the secret set, the folder grants (`grants::keys`: the real
/// folders and their modes), the network, the contents of the staged files (`staged`,
/// `stage::content_digest`) and the timeout. What a one-shot approval ticket is tied to, so a changed script,
/// dependency list, secret set or file needs a new approval. Fields are length-prefixed so two
/// different calls never hash alike by shifting text between fields. Names only, never a value.
pub fn call_digest(
    code: &str,
    requirements: &[String],
    names: &[String],
    grants: &[String],
    online: bool,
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
    // the folders of the home folder the run reads (sorted lines with their modes) and the
    // network: part of what was approved, so another set asks again
    let mut folders: Vec<&str> = grants.iter().map(String::as_str).collect();
    folders.sort_unstable();
    folders.dedup();
    field(&folders.join("\n"));
    field(if online { "online" } else { "offline" });
    field(staged);
    field(&timeout_secs.to_string());
    crate::hash::sha256_hex(buf.as_bytes())
}

/// What the app decides on, and what the approval card shows: the call as the app observed it
/// (never as a client said it) after staging.
#[derive(Debug)]
pub struct RunCall<'a> {
    pub names: &'a [String],
    /// The folders of the home folder this run is granted, resolved: the real folder and its mode
    /// (`~/.aws`, `~/.aws/sso/cache` read and write), sorted. What the card shows and the digest
    /// binds; the sandbox gets exactly these.
    pub folders: &'a [super::grants::Folder],
    /// The run has the network.
    pub online: bool,
    pub digest: &'a str,
    pub code: &'a str,
    pub requirements: &'a [String],
    /// The files staged for the script (paths relative to the vault).
    pub files: &'a [String],
    pub timeout_secs: u64,
    /// What the run is also given that the card says in one row each, outside `digest` and
    /// `folders` (decided 2026-12-17): the chat's saved tool results (when it can send data out)
    /// and its temp folder.
    pub info: super::grants::InfoRows,
}

/// `(NAME, value)` pairs; a redacted `Debug`, so no log line or error can carry a value.
#[derive(Default)]
pub struct SecretPairs(pub Vec<(String, String)>);

impl std::fmt::Debug for SecretPairs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretPairs(<{} redacted>)", self.0.len())
    }
}

/// The message of a call that waits for the user's approval: no value was read, nothing ran.
pub const WAITING: &str = "Still waiting for the user to approve this run in Writer. Do not call again and do not end the task as done: when they approve, it runs and Writer tells you the output in a message";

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

    /// The real folders (`~/a/b`) the user made read-only on the card, stricter than the run asked:
    /// asked right after [`Approver::approve`] answered, and applied before the sandbox is built.
    /// The default: none.
    fn read_only(&self) -> Vec<String> {
        Vec::new()
    }

    /// The real folders that had unix sockets allowed when the user approved: asked with
    /// [`Approver::read_only`]. A folder with sockets allowed now that is not among them was
    /// allowed after the approval, and the run does not start. The default: none.
    fn sockets(&self) -> Vec<String> {
        Vec::new()
    }

    /// Hears what the copy-back (ADR 2026-12-10) changes in the vault, for the turn's Changes card.
    /// The default: nobody does.
    fn ledger(&self) -> Option<Box<dyn crate::vault_writes::Ledger>> {
        None
    }

    /// The vault-relative paths the run is about to create, change or delete (copy-back, ADR
    /// 2026-12-10), asked once before the first write. Returns those whose text could not be kept for
    /// Undo: they are refused, never written. The default: nothing refused.
    fn before_vault_writes(&self, _paths: &[String]) -> Vec<String> {
        Vec::new()
    }

    /// Is there a Changes record (a chat) that keeps what a run changes in the vault, with Undo?
    /// Where a script has a copy-on-write vault, a run applies its changes only when there is
    /// (ADR 2026-12-11, 6). The default: no.
    fn records_changes(&self) -> bool {
        false
    }

    /// An approved skill run changed its own `references/` and `assets/` (`changes`): are they
    /// kept? Asked once, in that same call, before the copy-back (ADR 2026-12-12 addendum, decided
    /// with the maintainer): the approver keeps them with no card when the run's approval holds
    /// that yes, else asks "Keep these changes?". The default, with no one to ask: not kept.
    fn keep_skill_data(&self, _changes: &[DataChange]) -> KeepData {
        KeepData::Discarded(NOBODY_TO_ASK.into())
    }
}

/// One change a skill run made in its own `references/` or `assets/`, as "Keep these changes?"
/// lists it: the vault path, what happened to it and its size after (0 for a deletion).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataChange {
    pub path: String,
    pub kind: super::writeback::Kind,
    pub size: u64,
}

/// The answer to "Keep these changes?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepData {
    /// Applied with the rest of the copy-back, in the Changes card with Undo.
    Kept,
    /// Not applied: why, said in the run's result (the user said no, no answer in time, the chat
    /// ended).
    Discarded(String),
}

/// Why a run's data changes were not kept when nobody could be asked.
pub const NOBODY_TO_ASK: &str = "there was nobody to ask whether to keep them; don't retry";

/// `[NAME]`, what a scrubbed value becomes.
pub fn placeholder(name: &str) -> String {
    format!("[{name}]")
}

/// A value shorter than this is scrubbed in its exact form only: its encodings are short and
/// common enough to erase ordinary output (the agent's own rule makes real secrets longer).
const DERIVED_MIN_BYTES: usize = 8;

/// Exact bytes of the value, or a shape derived from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Exact,
    Derived,
}

impl Kind {
    /// The shortest piece of a form a stream cut may leave at the seam before it is replaced:
    /// 2 bytes of the exact form (1 byte is all that may remain); 4 of a derived one, where a
    /// piece that short is as likely to be an ordinary hash or id as a secret.
    fn min_piece(self) -> usize {
        match self {
            Kind::Exact => 2,
            Kind::Derived => 4,
        }
    }
}

/// One printed shape of one value.
struct Form {
    /// Names the form in the test table.
    #[cfg_attr(not(test), allow(dead_code))]
    label: String,
    needle: Vec<u8>,
    kind: Kind,
    /// Base64 only: line breaks (MIME wraps at 76 characters) may sit between its characters.
    wrapped: bool,
    /// Base64 inner run only: the characters of the group that mixes the value with its
    /// neighbours, on each side, are part of the match (the value's bytes live in them too).
    mixed_before: usize,
    mixed_after: usize,
    /// `[NAME]`, filled in by [`Scrubber::new`].
    with: Vec<u8>,
    /// A secret's value: what files and cuts are looked for ([`Scrubber::contains`]). Not a
    /// redaction ([`Scrubber::redacting`]), which only rewrites the text a run returns.
    secret: bool,
}

impl Form {
    fn new(label: impl Into<String>, needle: Vec<u8>, kind: Kind) -> Self {
        Form {
            label: label.into(),
            needle,
            kind,
            wrapped: false,
            mixed_before: 0,
            mixed_after: 0,
            with: Vec::new(),
            secret: true,
        }
    }

    /// Where a match of this form that starts at `at` ends, or `None`.
    fn match_at(&self, hay: &[u8], at: usize) -> Option<usize> {
        if !self.wrapped {
            return hay[at..]
                .starts_with(&self.needle)
                .then(|| at + self.needle.len());
        }
        let mut j = at;
        for (k, &c) in self.needle.iter().enumerate() {
            if k > 0 {
                while matches!(hay.get(j), Some(b'\n' | b'\r')) {
                    j += 1;
                }
            }
            if hay.get(j) != Some(&c) {
                return None;
            }
            j += 1;
        }
        Some(j)
    }
}

/// `at` moved back over up to `n` base64 characters, line breaks between them skipped (a MIME
/// break may fall anywhere); a break before the first of them is not part of the move.
fn skip_back(hay: &[u8], at: usize, n: usize) -> usize {
    let (mut i, mut taken, mut to) = (at, 0, at);
    while taken < n && i > 0 {
        let b = hay[i - 1];
        i -= 1;
        if is_base64_char(b) {
            taken += 1;
            to = i;
        } else if !matches!(b, b'\n' | b'\r') {
            break;
        }
    }
    to
}

/// `at` moved forward over up to `n` base64 characters (`=` padding included), line breaks
/// between them skipped.
fn skip_forward(hay: &[u8], at: usize, n: usize) -> usize {
    let (mut i, mut taken, mut to) = (at, 0, at);
    while taken < n && i < hay.len() {
        let b = hay[i];
        i += 1;
        if is_base64_char(b) || b == b'=' {
            taken += 1;
            to = i;
        } else if !matches!(b, b'\n' | b'\r') {
            break;
        }
    }
    to
}

fn is_base64_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_')
}

/// Takes the values of a run out of every text the run returns (ADR 2026-12-02, addendum
/// 2026-12-03). Built once per run from its `(NAME, value)` pairs; every channel (stdout, stderr,
/// the error text) goes through the one value, so no channel has its own rule. It finds every
/// occurrence of every form a script prints by accident (see [`forms`]), overlaps included, and
/// each run of overlapping occurrences becomes one `[NAME]` (the names of the values it holds, in
/// order). A safety net, not a sandbox: a script that wants to leak a value can reverse it, split
/// it or send it away. The approval and the network setting are the guard.
pub struct Scrubber {
    forms: Vec<Form>,
    /// Indexes of `forms` by the first byte of the needle.
    by_first: Vec<Vec<usize>>,
}

impl std::fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Scrubber(<{} forms redacted>)", self.forms.len())
    }
}

/// The exact value, then the shapes a script is likely to print by accident. A value of fewer
/// than [`DERIVED_MIN_BYTES`] bytes has its exact form only. Encodings equal to one already
/// listed (the percent form of a plain token) are left out. Not caught: a base64 wrapped with
/// anything but `\n` or `\r\n`, a non-ASCII character that Python's repr writes as an escape
/// (`\x80`-`\xa0`, `\xad`), and every transformation of a script's own.
fn forms(value: &str) -> Vec<Form> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    let bytes = value.as_bytes();
    let mut out = vec![Form::new("exact", bytes.to_vec(), Kind::Exact)];
    if bytes.len() < DERIVED_MIN_BYTES {
        return out;
    }
    let mut add = |form: Form| {
        if !form.needle.is_empty() && !out.iter().any(|f| f.needle == form.needle) {
            out.push(form);
        }
    };
    let derived =
        |label: String, needle: String| Form::new(label, needle.into_bytes(), Kind::Derived);
    for upper in [false, true] {
        for keep_slash in [false, true] {
            for plus in [false, true] {
                add(derived(
                    format!(
                        "percent-{}{}{}",
                        if upper { "upper" } else { "lower" },
                        if keep_slash { "-slash" } else { "" },
                        if plus { "-plus" } else { "" }
                    ),
                    percent(bytes, keep_slash, plus, upper),
                ));
            }
        }
    }
    for slash in [false, true] {
        for ascii in [false, true] {
            add(derived(
                format!(
                    "json{}{}",
                    if slash { "-slash" } else { "" },
                    if ascii { "-ascii" } else { "" }
                ),
                json_escape(value, slash, ascii),
            ));
        }
    }
    add(derived("python-repr".into(), python_repr(value, true)));
    add(derived("python-repr-dq".into(), python_repr(value, false)));
    add(derived("hex-lower".into(), hex(bytes, false)));
    add(derived("hex-upper".into(), hex(bytes, true)));
    let base64 = |label: String, text: String, before: usize, after: usize| Form {
        wrapped: true,
        mixed_before: before,
        mixed_after: after,
        ..derived(label, text)
    };
    add(base64("base64-std".into(), STANDARD.encode(bytes), 0, 0));
    add(base64(
        "base64-std-nopad".into(),
        STANDARD_NO_PAD.encode(bytes),
        0,
        0,
    ));
    add(base64("base64-url".into(), URL_SAFE.encode(bytes), 0, 0));
    add(base64(
        "base64-url-nopad".into(),
        URL_SAFE_NO_PAD.encode(bytes),
        0,
        0,
    ));
    // Inside a longer base64 string the value starts at byte 0, 1 or 2 of a group: the run of
    // whole groups that lies inside the value is the same wherever the string starts. The group
    // on each side that mixes the value's bytes with a neighbour's is swallowed with it, or up to
    // 2 bytes of the value would be recoverable from those characters.
    for skip in [0usize, 2, 1] {
        let groups = (bytes.len() - skip) / 3;
        let run = &bytes[skip..skip + groups * 3];
        let before = if skip > 0 { 4 } else { 0 };
        let after = if !(bytes.len() - skip).is_multiple_of(3) {
            4
        } else {
            0
        };
        add(base64(
            format!("base64-std-inner-{skip}"),
            STANDARD.encode(run),
            before,
            after,
        ));
        add(base64(
            format!("base64-url-inner-{skip}"),
            URL_SAFE.encode(run),
            before,
            after,
        ));
    }
    out
}

/// `bytes` percent-encoded but for the unreserved characters (and `/` with `keep_slash`, a space as
/// `+` with `plus`): the one percent-encoder of core, for the secret's URL forms and the temp tools'
/// resource names.
pub fn percent(bytes: &[u8], keep_slash: bool, plus: bool, upper: bool) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(b as char);
        } else if plus && b == b' ' {
            out.push('+');
        } else if upper {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

fn hex(bytes: &[u8], upper: bool) -> String {
    bytes
        .iter()
        .map(|b| {
            if upper {
                format!("{b:02X}")
            } else {
                format!("{b:02x}")
            }
        })
        .collect()
}

/// A JSON string body (no quotes): `\"`, `\\` and control characters always; `/` as `\/` when
/// `slash`; every character above `~` (0x7f included, as CPython's `json.dumps` does) as `\uXXXX` (a
/// surrogate pair above the BMP) when `ascii` (its default).
fn json_escape(text: &str, slash: bool, ascii: bool) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if slash => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// The body of a Python `repr` of the string: `\\`, `\n`, `\r`, `\t`, `\xNN` for the other
/// control characters and 0x7f, and `\'` when `escape_single` (the repr in single quotes; the
/// double-quoted repr leaves `'` alone).
fn python_repr(text: &str, escape_single: bool) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' if escape_single => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// A piece of the text to replace: `[start, end)` and the names that hold it.
struct Hit {
    start: usize,
    end: usize,
    names: Vec<usize>,
}

impl Scrubber {
    /// An empty value is never scrubbed (it would match everywhere).
    pub fn new(values: &[(String, String)]) -> Self {
        let mut forms_all: Vec<Form> = Vec::new();
        let mut names: Vec<Vec<u8>> = Vec::new();
        for (name, value) in values.iter().filter(|(_, v)| !v.is_empty()) {
            names.push(placeholder(name).into_bytes());
            for mut f in forms(value) {
                f.with = names.last().cloned().unwrap_or_default();
                forms_all.push(f);
            }
        }
        let mut by_first = vec![Vec::new(); 256];
        for (i, f) in forms_all.iter().enumerate() {
            by_first[f.needle[0] as usize].push(i);
        }
        Scrubber {
            forms: forms_all,
            by_first,
        }
    }

    /// Holds no secret value (a redaction, [`Self::redacting`], is not one): nothing to look for
    /// in files, and no cut stream to seam-scrub.
    pub fn is_empty(&self) -> bool {
        !self.forms.iter().any(|f| f.secret)
    }

    /// Does nothing at all: no secret value and no redaction.
    pub fn is_idle(&self) -> bool {
        self.forms.is_empty()
    }

    /// Also replaces `spellings` (a path, every way a run may print it) by `with` in every text
    /// the run returns (ADR 2026-12-18: the chat's temp folder becomes `$TMPDIR`), through this
    /// same pass. Redaction only: not a secret, so [`Self::contains`], [`Self::scan_overlap`] and
    /// the seam of a cut stream never look for it (a file that holds the path is no leak). An
    /// empty spelling is ignored. The longest spelling is met first by the merge of overlapping
    /// hits, so a spelling that is the end of a longer one leaves no tail.
    pub fn redacting(mut self, with: &str, spellings: &[String]) -> Self {
        for text in spellings.iter().filter(|t| !t.is_empty()) {
            let mut form = Form::new("redaction", text.as_bytes().to_vec(), Kind::Exact);
            form.secret = false;
            form.with = with.as_bytes().to_vec();
            self.by_first[form.needle[0] as usize].push(self.forms.len());
            self.forms.push(form);
        }
        self
    }

    /// The length of the longest form of any value: how far a scan of a file in pieces must
    /// overlap (a base64 form wrapped at 76 characters adds a line break to each, so twice and a
    /// margin).
    pub fn scan_overlap(&self) -> usize {
        2 * self
            .forms
            .iter()
            .filter(|f| f.secret)
            .map(|f| f.needle.len())
            .max()
            .unwrap_or(0)
            + 64
    }

    /// Does `hay` hold any form of any value (the exact one or a shape of it)? The same forms as
    /// every other channel's scrubbing, so what stdout would hide a file is not allowed to carry.
    pub fn contains(&self, hay: &[u8]) -> bool {
        (0..hay.len()).any(|at| {
            self.by_first[hay[at] as usize]
                .iter()
                .any(|&i| self.forms[i].secret && self.forms[i].match_at(hay, at).is_some())
        })
    }

    /// `text` with every form replaced by `[NAME]`. For a channel that is not a cut stream (an
    /// error, a file's text, a rendered table).
    pub fn text(&self, text: &str) -> String {
        if self.forms.is_empty() {
            return text.to_string();
        }
        String::from_utf8_lossy(&self.replace(text.as_bytes())).into_owned()
    }

    /// Every occurrence of every form (overlaps allowed), merged into runs; one placeholder per
    /// run. A value that overlaps another, or sits inside a longer match, never half-survives.
    fn replace(&self, hay: &[u8]) -> Vec<u8> {
        let mut hits: Vec<Hit> = Vec::new();
        for at in 0..hay.len() {
            for &i in &self.by_first[hay[at] as usize] {
                let f = &self.forms[i];
                let Some(end) = f.match_at(hay, at) else {
                    continue;
                };
                let start = skip_back(hay, at, f.mixed_before);
                let end = skip_forward(hay, end, f.mixed_after);
                hits.push(Hit {
                    start,
                    end,
                    names: vec![i],
                });
            }
        }
        hits.sort_by_key(|h| h.start);
        let mut merged: Vec<Hit> = Vec::new();
        for h in hits {
            match merged.last_mut() {
                Some(last) if h.start < last.end => {
                    last.end = last.end.max(h.end);
                    last.names.extend(h.names);
                }
                _ => merged.push(h),
            }
        }
        let mut out = Vec::with_capacity(hay.len());
        let mut pos = 0;
        for h in merged {
            out.extend_from_slice(&hay[pos..h.start]);
            let mut said: Vec<&[u8]> = Vec::new();
            for &i in &h.names {
                let with = self.forms[i].with.as_slice();
                if !said.contains(&with) {
                    said.push(with);
                    out.extend_from_slice(with);
                }
            }
            pos = h.end;
        }
        out.extend_from_slice(&hay[pos..]);
        out
    }

    /// The form with the longest piece (at least its `min_piece`) satisfying `fits`, the exact
    /// form first on a tie: what the seam of a cut stream replaces.
    fn longest_piece(&self, fits: impl Fn(&[u8], usize) -> bool) -> Option<(usize, &Form)> {
        self.forms
            .iter()
            .filter(|f| f.secret)
            .filter_map(|f| {
                (f.kind.min_piece()..f.needle.len())
                    .rev()
                    .find(|&k| fits(&f.needle, k))
                    .map(|k| (k, f))
            })
            .max_by_key(|(k, f)| (*k, f.kind == Kind::Exact))
    }

    /// One stream as kept, with every form replaced. Works on the kept bytes, before they are
    /// decoded, at the true join: when the stream was cut (`kept.cut > 0`), a form the cut split
    /// is left as a piece at the end of the head and a piece at the start of the tail, and the
    /// longest piece of any form there (at least 2 bytes of the exact form, 4 of a derived one)
    /// is replaced too. A stream that was not cut is not seam-scrubbed: nothing was split.
    pub fn stream(&self, kept: &crate::process_run::Kept) -> String {
        let (mut head, mut tail) = (kept.head.clone(), kept.tail.clone());
        if kept.cut == 0 {
            // not cut: one contiguous buffer, whatever way it was held
            head.append(&mut tail);
        } else {
            if let Some((k, f)) = self.longest_piece(|needle, k| head.ends_with(&needle[..k])) {
                // the group before the piece mixes the value's bytes with a neighbour's
                let at = skip_back(&head, head.len() - k, f.mixed_before);
                head.truncate(at);
                head.extend_from_slice(&f.with);
            }
            if let Some((k, f)) =
                self.longest_piece(|needle, k| tail.starts_with(&needle[needle.len() - k..]))
            {
                let mut next = f.with.clone();
                next.extend_from_slice(&tail[skip_forward(&tail, k, f.mixed_after)..]);
                tail = next;
            }
        }
        let mut out = self.replace(&head);
        out.extend_from_slice(&self.replace(&tail));
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_run::Kept;

    fn scrub_stream(kept: &Kept, values: &[(String, String)]) -> String {
        Scrubber::new(values).stream(kept)
    }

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
    fn a_value_inside_another_is_not_left_half_replaced() {
        let vals = [v("A_KEY", "abcdefgh"), v("B_KEY", "abcdefgh-and-more")];
        // one merged run: both names, nothing of either
        assert_eq!(
            scrub_stream(&whole("abcdefgh-and-more"), &vals),
            "[A_KEY][B_KEY]"
        );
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
        let base = call_digest("print(1)", &reqs, &names, &[], false, "files-1", 30);
        assert_eq!(
            base,
            call_digest("print(1)", &reqs, &names, &[], false, "files-1", 30)
        );
        for other in [
            call_digest("print(2)", &reqs, &names, &[], false, "files-1", 30),
            call_digest("print(1)", &[], &names, &[], false, "files-1", 30),
            call_digest(
                "print(1)",
                &reqs,
                &["B_KEY".to_string()],
                &[],
                false,
                "files-1",
                30,
            ),
            // a staged file changed
            call_digest("print(1)", &reqs, &names, &[], false, "files-2", 30),
            // a longer timeout is a different call
            call_digest("print(1)", &reqs, &names, &[], false, "files-1", 31),
            // text moved between fields is not the same call
            call_digest("print(1)\n", &reqs, &names, &[], false, "files-1", 30),
            // a folder of the home folder, its mode, and the network are part of what was approved
            call_digest(
                "print(1)",
                &reqs,
                &names,
                &["~/.aws".to_string()],
                false,
                "files-1",
                30,
            ),
            call_digest("print(1)", &reqs, &names, &[], true, "files-1", 30),
        ] {
            assert_ne!(base, other);
        }
        let aws = ["~/.aws".to_string()];
        let aws_rw = ["~/.aws rw".to_string()];
        assert_ne!(
            call_digest("x", &[], &[], &aws, false, "", 30),
            call_digest("x", &[], &[], &aws_rw, false, "", 30)
        );
        // the order of the folders is not part of it
        let ab = ["~/.aws".to_string(), "~/.kube".to_string()];
        let ba = ["~/.kube".to_string(), "~/.aws".to_string()];
        assert_eq!(
            call_digest("x", &[], &[], &ab, false, "", 30),
            call_digest("x", &[], &[], &ba, false, "", 30)
        );
        let two = ["B_KEY".to_string(), "A_KEY".to_string()];
        let rev = ["A_KEY".to_string(), "B_KEY".to_string()];
        assert_eq!(
            call_digest("x", &[], &two, &[], false, "", 30),
            call_digest("x", &[], &rev, &[], false, "", 30)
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

    // ---- the forms (ADR 2026-12-02, addendum 2026-12-03) ----

    /// Fixed values and their forms as an independent tool (Python's `urllib`, `json`, `repr`,
    /// `hex`, `base64`) wrote them: the table the Scrubber must match, form by form, keyed by the
    /// form's label. `SPECIAL` has the characters that change under percent, JSON and repr; `B64`
    /// has the bytes that make standard and URL-safe base64 differ (`>>>???~~` is `Pj4+Pz8/fn4`).
    const SPECIAL: &str = "SENTINEL/p w+\"q\"\\'é-9";
    const B64: &str = "SENTINEL>>>???~~x";

    const SPECIAL_FORMS: &[(&str, &str)] = &[
        ("exact", "SENTINEL/p w+\"q\"\\'é-9"),
        ("percent-lower", "SENTINEL%2fp%20w%2b%22q%22%5c%27%c3%a9-9"),
        (
            "percent-lower-plus",
            "SENTINEL%2fp+w%2b%22q%22%5c%27%c3%a9-9",
        ),
        (
            "percent-lower-slash",
            "SENTINEL/p%20w%2b%22q%22%5c%27%c3%a9-9",
        ),
        (
            "percent-lower-slash-plus",
            "SENTINEL/p+w%2b%22q%22%5c%27%c3%a9-9",
        ),
        ("percent-upper", "SENTINEL%2Fp%20w%2B%22q%22%5C%27%C3%A9-9"),
        (
            "percent-upper-plus",
            "SENTINEL%2Fp+w%2B%22q%22%5C%27%C3%A9-9",
        ),
        (
            "percent-upper-slash",
            "SENTINEL/p%20w%2B%22q%22%5C%27%C3%A9-9",
        ),
        (
            "percent-upper-slash-plus",
            "SENTINEL/p+w%2B%22q%22%5C%27%C3%A9-9",
        ),
        ("json", "SENTINEL/p w+\\\"q\\\"\\\\'é-9"),
        ("json-ascii", "SENTINEL/p w+\\\"q\\\"\\\\'\\u00e9-9"),
        ("json-slash", "SENTINEL\\/p w+\\\"q\\\"\\\\'é-9"),
        ("json-slash-ascii", "SENTINEL\\/p w+\\\"q\\\"\\\\'\\u00e9-9"),
        ("python-repr", "SENTINEL/p w+\"q\"\\\\\\'é-9"),
        ("python-repr-dq", "SENTINEL/p w+\"q\"\\\\'é-9"),
        ("hex-lower", "53454e54494e454c2f7020772b2271225c27c3a92d39"),
        ("hex-upper", "53454E54494E454C2F7020772B2271225C27C3A92D39"),
        ("base64-std", "U0VOVElORUwvcCB3KyJxIlwnw6ktOQ=="),
        ("base64-std-nopad", "U0VOVElORUwvcCB3KyJxIlwnw6ktOQ"),
        ("base64-std-inner-0", "U0VOVElORUwvcCB3KyJxIlwnw6kt"),
        ("base64-std-inner-2", "TlRJTkVML3AgdysicSJcJ8Op"),
        ("base64-std-inner-1", "RU5USU5FTC9wIHcrInEiXCfDqS05"),
    ];

    /// Has 0x7f, which CPython's `json.dumps` escapes (`\u007f`) and `repr` writes as `\x7f`.
    const DEL: &str = "SENTINEL\x7fdel-key-9";

    const DEL_FORMS: &[(&str, &str)] = &[
        ("exact", "SENTINEL\x7fdel-key-9"),
        ("percent-lower", "SENTINEL%7fdel-key-9"),
        ("percent-upper", "SENTINEL%7Fdel-key-9"),
        ("json-ascii", "SENTINEL\\u007fdel-key-9"),
        ("python-repr", "SENTINEL\\x7fdel-key-9"),
        ("hex-lower", "53454e54494e454c7f64656c2d6b65792d39"),
        ("hex-upper", "53454E54494E454C7F64656C2D6B65792D39"),
        ("base64-std", "U0VOVElORUx/ZGVsLWtleS05"),
        ("base64-url", "U0VOVElORUx_ZGVsLWtleS05"),
        ("base64-std-inner-2", "TlRJTkVMf2RlbC1rZXkt"),
        ("base64-std-inner-1", "RU5USU5FTH9kZWwta2V5"),
    ];

    const B64_FORMS: &[(&str, &str)] = &[
        ("exact", "SENTINEL>>>???~~x"),
        ("percent-lower", "SENTINEL%3e%3e%3e%3f%3f%3f~~x"),
        ("percent-upper", "SENTINEL%3E%3E%3E%3F%3F%3F~~x"),
        ("hex-lower", "53454e54494e454c3e3e3e3f3f3f7e7e78"),
        ("hex-upper", "53454E54494E454C3E3E3E3F3F3F7E7E78"),
        ("base64-std", "U0VOVElORUw+Pj4/Pz9+fng="),
        ("base64-std-nopad", "U0VOVElORUw+Pj4/Pz9+fng"),
        ("base64-url", "U0VOVElORUw-Pj4_Pz9-fng="),
        ("base64-url-nopad", "U0VOVElORUw-Pj4_Pz9-fng"),
        ("base64-std-inner-0", "U0VOVElORUw+Pj4/Pz9+"),
        ("base64-url-inner-0", "U0VOVElORUw-Pj4_Pz9-"),
        ("base64-std-inner-2", "TlRJTkVMPj4+Pz8/fn54"),
        ("base64-url-inner-2", "TlRJTkVMPj4-Pz8_fn54"),
        ("base64-std-inner-1", "RU5USU5FTD4+Pj8/P35+"),
        ("base64-url-inner-1", "RU5USU5FTD4-Pj8_P35-"),
    ];

    #[test]
    fn every_form_in_the_table_is_replaced_by_the_name_and_the_table_is_the_whole_list() {
        for (value, table) in [(SPECIAL, SPECIAL_FORMS), (B64, B64_FORMS), (DEL, DEL_FORMS)] {
            let vals = [v("K_KEY", value)];
            for (label, printed) in table {
                let out = scrub_stream(&whole(&format!("a {printed} b")), &vals);
                assert_eq!(out, "a [K_KEY] b", "{label}");
            }
            // the same labels, the same bytes: a form added without a row, or a row without a
            // form, fails here
            let listed: std::collections::BTreeMap<String, Vec<u8>> = forms(value)
                .into_iter()
                .map(|f| (f.label, f.needle))
                .collect();
            let rows: std::collections::BTreeMap<String, Vec<u8>> = table
                .iter()
                .map(|(l, p)| (l.to_string(), p.as_bytes().to_vec()))
                .collect();
            assert_eq!(listed, rows);
        }
    }

    /// Standard and URL-safe, padded and not, in whole and inside a longer string at each of the
    /// three alignments (`base64("user:" + token)` is the common case: a Basic credential). What
    /// is left around the placeholder decodes to the neighbours' bytes only: not one byte of the
    /// value is recoverable.
    #[test]
    fn base64_inside_a_longer_string_leaves_no_byte_of_the_value_at_any_alignment() {
        use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
        use base64::Engine as _;
        // (prefix, suffix, standard padded, URL-safe unpadded), from Python's `base64`
        let cases: [(&str, &str, &str, &str); 12] = [
            (
                "",
                "",
                "U0VOVElORUw+Pj4/Pz9+fng=",
                "U0VOVElORUw-Pj4_Pz9-fng",
            ),
            (
                "",
                "!",
                "U0VOVElORUw+Pj4/Pz9+fngh",
                "U0VOVElORUw-Pj4_Pz9-fngh",
            ),
            (
                "",
                "!!",
                "U0VOVElORUw+Pj4/Pz9+fnghIQ==",
                "U0VOVElORUw-Pj4_Pz9-fnghIQ",
            ),
            (
                "a",
                "",
                "YVNFTlRJTkVMPj4+Pz8/fn54",
                "YVNFTlRJTkVMPj4-Pz8_fn54",
            ),
            (
                "a",
                "!",
                "YVNFTlRJTkVMPj4+Pz8/fn54IQ==",
                "YVNFTlRJTkVMPj4-Pz8_fn54IQ",
            ),
            (
                "a",
                "!!",
                "YVNFTlRJTkVMPj4+Pz8/fn54ISE=",
                "YVNFTlRJTkVMPj4-Pz8_fn54ISE",
            ),
            (
                "ab",
                "",
                "YWJTRU5USU5FTD4+Pj8/P35+eA==",
                "YWJTRU5USU5FTD4-Pj8_P35-eA",
            ),
            (
                "ab",
                "!",
                "YWJTRU5USU5FTD4+Pj8/P35+eCE=",
                "YWJTRU5USU5FTD4-Pj8_P35-eCE",
            ),
            (
                "ab",
                "!!",
                "YWJTRU5USU5FTD4+Pj8/P35+eCEh",
                "YWJTRU5USU5FTD4-Pj8_P35-eCEh",
            ),
            (
                "user:",
                "",
                "dXNlcjpTRU5USU5FTD4+Pj8/P35+eA==",
                "dXNlcjpTRU5USU5FTD4-Pj8_P35-eA",
            ),
            (
                "user:",
                "!",
                "dXNlcjpTRU5USU5FTD4+Pj8/P35+eCE=",
                "dXNlcjpTRU5USU5FTD4-Pj8_P35-eCE",
            ),
            (
                "user:",
                "!!",
                "dXNlcjpTRU5USU5FTD4+Pj8/P35+eCEh",
                "dXNlcjpTRU5USU5FTD4-Pj8_P35-eCEh",
            ),
        ];
        let vals = [v("K_KEY", B64)];
        for (prefix, suffix, std, url) in cases {
            for (printed, url_safe) in [(std, false), (url, true)] {
                let out = scrub_stream(&whole(printed), &vals);
                let (left, right) = out.split_once("[K_KEY]").expect(&out);
                let decode = |text: &str| {
                    let text = text.trim_end_matches('=');
                    if url_safe {
                        URL_SAFE_NO_PAD.decode(text)
                    } else {
                        STANDARD_NO_PAD.decode(text)
                    }
                    .unwrap_or_else(|e| panic!("{prefix:?}+{suffix:?} {text:?}: {e}"))
                };
                // what stays on the left is whole groups of the prefix; on the right, of the suffix
                let (left, right) = (decode(left), decode(right));
                assert!(
                    prefix.as_bytes().starts_with(&left),
                    "{prefix:?}+{suffix:?}: {out}"
                );
                assert!(
                    right.iter().all(|b| suffix.as_bytes().contains(b)),
                    "{prefix:?}+{suffix:?}: {out}"
                );
                assert!(!out.contains("[K_KEY][K_KEY]"), "{out}");
            }
        }
    }

    #[test]
    fn base64_wrapped_by_a_mime_encoder_is_caught_across_its_line_breaks() {
        let vals = [v("K_KEY", B64)];
        for text in [
            "U0VOVElO\nRUw+Pj4/\nPz9+fng=\n",
            "U0VOVElO\r\nRUw+Pj4/\r\nPz9+fng=\r\n",
            "dXNlcjpTRU5U\nSU5FTD4+Pj8/\nP35+eA==\n",
        ] {
            let out = scrub_stream(&whole(text), &vals);
            assert!(
                out.contains("[K_KEY]") && !out.contains("RUw") && !out.contains("Pj8"),
                "{out:?}"
            );
        }
        // a break is not skipped before or after a match
        assert_eq!(
            scrub_stream(&whole("\nU0VOVElORUw+Pj4/Pz9+fng=\n"), &vals),
            "\n[K_KEY]\n"
        );
    }

    /// Decodes the base64 characters of `text` (line breaks and `=` dropped).
    fn decode_b64(text: &str) -> Vec<u8> {
        use base64::engine::general_purpose::STANDARD_NO_PAD;
        use base64::Engine as _;
        let clean: String = text
            .chars()
            .filter(|c| !matches!(c, '\n' | '\r' | '='))
            .collect();
        STANDARD_NO_PAD
            .decode(&clean)
            .unwrap_or_else(|e| panic!("{clean:?}: {e}"))
    }

    /// A MIME break falls exactly between the group that mixes the prefix with the value and the
    /// run of whole groups: the group is still swallowed.
    #[test]
    fn a_line_break_between_the_mixed_group_and_the_run_does_not_save_the_group() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        // 56 prefix bytes: 18 whole groups (72 characters), then the group of 2 prefix bytes and
        // the value's first byte (characters 72..76); the run starts at character 76
        let prefix = "p".repeat(56);
        let suffix = "!!";
        let plain = STANDARD.encode(format!("{prefix}{B64}{suffix}"));
        let wrapped: String = plain
            .as_bytes()
            .chunks(76)
            .map(|c| format!("{}\n", std::str::from_utf8(c).unwrap()))
            .collect();
        assert_eq!(
            &wrapped[76..78],
            "\nR",
            "the break sits right before the run"
        );
        let out = scrub_stream(&whole(&wrapped), &[v("K_KEY", B64)]);
        let (left, right) = out.split_once("[K_KEY]").expect(&out);
        assert!(decode_b64(left).iter().all(|b| *b == b'p'), "{out}");
        assert!(decode_b64(right).iter().all(|b| *b == b'!'), "{out}");
    }

    /// The cut falls inside the run: what the seam leaves next to the piece decodes to the
    /// neighbours only. (A piece of under 4 characters is the derived form's allowance, so a cut
    /// leaving fewer on a side is not asked to be clean.)
    #[test]
    fn a_cut_inside_a_base64_run_leaves_no_byte_of_the_value_next_to_the_piece() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        let enc = STANDARD.encode(format!("user:{B64}"));
        let text = format!("Basic {enc}\n");
        let (from, to) = (6, 6 + enc.len());
        let vals = [v("K_KEY", B64)];
        // the repro: `Basic dXNlcjpT<piece>` must not keep `cjpT`, which decodes to `r:S`
        let mut checked = 0;
        for i in from..=to {
            for j in i..=to {
                let kept = cut(&text.as_bytes()[..i], &text.as_bytes()[j..]);
                let out = scrub_stream(&kept, &vals);
                if i - from >= 12 {
                    let left = out[6..].split('[').next().unwrap();
                    assert!(
                        b"user:".starts_with(&decode_b64(&left[..left.len() / 4 * 4])),
                        "{i}..{j}: {out:?}"
                    );
                    checked += 1;
                }
                if to - j >= 8 {
                    let right = out.rsplit(']').next().unwrap();
                    assert!(decode_b64(right).is_empty(), "{i}..{j}: {out:?}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 50);
        let repro = scrub_stream(
            &cut(format!("Basic {}", &enc[..12]).as_bytes(), b"x"),
            &vals,
        );
        assert_eq!(repro, "Basic dXNl[K_KEY]x");
    }

    #[test]
    fn overlapping_values_both_vanish_one_placeholder_each() {
        let vals = [v("A_KEY", "abcdefgh12"), v("B_KEY", "12QWERTYUIOP")];
        assert_eq!(
            scrub_stream(&whole("x abcdefgh12QWERTYUIOP y"), &vals),
            "x [A_KEY][B_KEY] y"
        );
        // one inside the other
        let vals = [v("A_KEY", "abcdefgh12"), v("B_KEY", "cdefgh12")];
        let out = scrub_stream(&whole("abcdefgh12"), &vals);
        assert!(!out.contains("cdef") && !out.contains("abcd"), "{out}");
        // the forms of two values overlap (hex of one, the exact of the other)
        let vals = [v("A_KEY", "abcdefgh"), v("B_KEY", "6768696a6b6c6d6e")];
        let out = scrub_stream(&whole("6162636465666768696a6b6c6d6e"), &vals);
        assert!(!out.contains("6768") && !out.contains("6162"), "{out}");
    }

    #[test]
    fn the_seam_takes_the_longest_piece_of_any_form_and_the_exact_one_on_a_tie() {
        // two values end the head: the longer piece (B's, 6 bytes) wins over A's (2 bytes)
        let vals = [v("A_KEY", "zzabcdefgh"), v("B_KEY", "wxyz-abcdefgh")];
        // "...abcd" ends the head: it is A's "abcd..."? no: A is "zz" + "abcdefgh"; B's piece is "wxyz-a"
        let out = scrub_stream(&cut(b"head wxyz-a", b"efgh tail"), &vals);
        assert!(out.starts_with("head [B_KEY]"), "{out}");
        // a derived form's longer piece beats the exact form's 2 bytes: hex "73656e74" and "se"
        let vals = [v("K_KEY", "sentinel-abc")];
        let out = scrub_stream(&cut(b"head 73656e74", b"x"), &vals);
        assert_eq!(out, "head [K_KEY]x");
        // a tie goes to the exact form: the same placeholder either way, and no piece survives
        let out = scrub_stream(&cut(b"head sentin", b"el-abc tail"), &vals);
        assert_eq!(out, "head [K_KEY][K_KEY] tail");
    }

    #[test]
    fn the_longest_form_wins_and_each_value_gets_its_own_placeholder() {
        let vals = [v("A_KEY", SPECIAL), v("B_KEY", B64)];
        let text = format!(
            "{SPECIAL}|53454e54494e454c2f7020772b2271225c27c3a92d39|U0VOVElORUw-Pj4_Pz9-fng"
        );
        assert_eq!(
            scrub_stream(&whole(&text), &vals),
            "[A_KEY]|[A_KEY]|[B_KEY]"
        );
        assert_eq!(
            scrub_stream(&whole("U0VOVElORUw+Pj4/Pz9+fng="), &[v("B_KEY", B64)]),
            "[B_KEY]"
        );
    }

    #[test]
    fn a_value_shorter_than_8_bytes_is_scrubbed_in_its_exact_form_only() {
        let vals = [v("S_KEY", "abc123")];
        assert_eq!(forms("abc123").len(), 1);
        assert_eq!(scrub_stream(&whole("pw=abc123"), &vals), "pw=[S_KEY]");
        // its hex, its base64 and its percent form are ordinary output
        for other in ["616263313233", "YWJjMTIz", "abc%31%32%33"] {
            assert_eq!(scrub_stream(&whole(other), &vals), other);
        }
        assert!(forms("abc12345").len() > 1);
        assert_eq!(forms("").len(), 1);
    }

    #[test]
    fn a_form_split_by_the_cut_leaves_at_most_a_small_piece_for_every_form() {
        let vals = [v("K_KEY", B64)];
        for f in forms(B64) {
            let piece = f.kind.min_piece();
            // the middle of the form was cut away: `piece` bytes stay at each side
            let kept = cut(
                &[b"head ".as_slice(), &f.needle[..piece]].concat(),
                &[&f.needle[f.needle.len() - piece..], b" tail"].concat(),
            );
            let out = scrub_stream(&kept, &vals);
            assert!(
                out.starts_with("head [K_KEY]") && out.ends_with("[K_KEY] tail"),
                "{}: {out}",
                f.label
            );
            // the whole of it on one side of the cut is caught too
            let out = scrub_stream(&cut(&[b"h ".as_slice(), &f.needle].concat(), b"t"), &vals);
            assert!(
                out.starts_with("h [K_KEY]") && out.ends_with("t") && !out.contains("SENT"),
                "{}: {out}",
                f.label
            );
        }
    }

    #[test]
    fn a_stream_of_hex_that_ends_like_a_form_but_is_not_one_keeps_its_text_when_the_piece_is_short()
    {
        // 3 characters of a hex form (under 4) at the end of a cut head: a hash, not a secret
        let vals = [v("K_KEY", B64)];
        assert_eq!(scrub_stream(&cut(b"sha 534", b"x"), &vals), "sha 534x");
    }

    #[test]
    fn the_scrubber_and_the_pairs_carry_no_value_in_debug() {
        let s = Scrubber::new(&[v("K_KEY", SPECIAL)]);
        let d = format!("{s:?}");
        assert!(!d.contains("SENTINEL") && !d.contains("53454e"), "{d}");
        assert!(Scrubber::new(&[v("E_KEY", "")]).is_empty());
        assert_eq!(Scrubber::new(&[]).text("x"), "x");
    }
}
