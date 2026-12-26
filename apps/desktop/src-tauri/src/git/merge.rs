//! The 3-way merge of one file (ADR 2026-11-18 point 8, spec `SPECs/git-sync-spec.md` "Merge"):
//! base, mine and theirs in, the merged bytes or a conflict out. Pure and Tauri-free: no
//! repository, no IO, so the replay, the worktree update and the open-note apply all go through
//! the one function, [`merge_file`].
//!
//! - **Markdown**: the front matter is merged per property (a property one side changed takes
//!   that side, both changed differently is a conflict on that property only, untouched
//!   properties stay byte for byte through [`patch::entry_spans`]); the body is a diff3 line
//!   merge over the shared line diff `text_diff::lines`, where edits to adjacent but separate
//!   lines merge cleanly.
//! - **Other text**: the same line merge. JSON files whose three versions parse as objects fall
//!   back to a per-top-level-key merge when the line merge conflicts (two sides editing different
//!   keys of a one-line file).
//! - **Binary**: no merge, [`Merged::BinaryCopy`]: theirs stays at the path, mine is kept beside it.
//! - **Delete against edit**: the edit wins.
//!
//! - **The two stamp keys** (`created_at`, `updated_at`, ADR 2026-12-18): in a note that
//!   [`note_stamp::eligible`] names, a change of either key on both sides is never a conflict and
//!   never offered: [`Stamping`] settles it (the later `updated_at`, the earlier `created_at`).
//! - **A chat note's owner keys and updated time** are settled by [`merge_chat`]: the owner keys as
//!   one choice, asked at most once.
//!
//! A conflict never produces text with markers: [`Conflict`] names the overlapping hunks and the
//! conflicting properties, for the status and (phase 4) the merge view.

use super::merge_chat::{self, Owner};
use crate::agent::api::CHAT_UPDATED;
use crate::index::{frontmatter, patch};
use crate::note_stamp::{self, Stamping};
use crate::text_diff::lines::{diff_lines, Edit};
use std::collections::BTreeMap;

/// One side's change to a run of base lines.
#[derive(Debug, Clone, Copy)]
struct Hunk {
    b0: usize,
    b1: usize,
    s0: usize,
    s1: usize,
}

impl Hunk {
    fn empty(&self) -> bool {
        self.b0 == self.b1
    }
}

fn hunks(edits: &[Edit]) -> Vec<Hunk> {
    let (mut bi, mut si) = (0, 0);
    let mut out = Vec::new();
    let mut cur: Option<Hunk> = None;
    for e in edits {
        match *e {
            Edit::Equal(i, j) => {
                out.extend(cur.take());
                bi = i + 1;
                si = j + 1;
            }
            Edit::Del(i) => {
                let h = cur.get_or_insert(Hunk {
                    b0: i,
                    b1: i,
                    s0: si,
                    s1: si,
                });
                h.b1 = i + 1;
                bi = i + 1;
            }
            Edit::Add(j) => {
                let h = cur.get_or_insert(Hunk {
                    b0: bi,
                    b1: bi,
                    s0: j,
                    s1: j,
                });
                h.s1 = j + 1;
                si = j + 1;
            }
        }
    }
    out.extend(cur);
    out
}

/// Does `h` overlap the base range `[g0, g1)`? Touching is not overlapping (the adjacent-lines
/// rule); an insertion overlaps another insertion at the same place or a range it falls strictly
/// inside.
fn overlaps(h: &Hunk, g0: usize, g1: usize) -> bool {
    match (h.empty(), g0 == g1) {
        (true, true) => h.b0 == g0,
        (true, false) => g0 < h.b0 && h.b0 < g1,
        (false, true) => h.b0 < g0 && g0 < h.b1,
        (false, false) => h.b0 < g1 && g0 < h.b1,
    }
}

/// An overlap neither side's version can be preferred in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkConflict {
    /// 0-based line of the first base line of the overlap.
    pub line: usize,
    pub base: String,
    pub mine: String,
    pub theirs: String,
}

/// A piece of a merged text: settled text, or an overlap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Conflict(HunkConflict),
}

/// The result of a line merge: the pieces in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMerge {
    pub parts: Vec<Part>,
}

impl TextMerge {
    /// The merged text when nothing overlaps.
    pub fn clean(&self) -> Option<String> {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Conflict(_) => return None,
            }
        }
        Some(out)
    }

    pub fn conflicts(&self) -> Vec<HunkConflict> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::Conflict(c) => Some(c.clone()),
                Part::Text(_) => None,
            })
            .collect()
    }
}

/// Lines with their terminators, so a missing final newline is a difference like any other.
fn lines_of(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// diff3 over lines.
pub fn merge_text(base: &str, mine: &str, theirs: &str) -> TextMerge {
    if mine == theirs || base == theirs {
        return TextMerge {
            parts: vec![Part::Text(mine.to_string())],
        };
    }
    if base == mine {
        return TextMerge {
            parts: vec![Part::Text(theirs.to_string())],
        };
    }
    let (b, m, t) = (lines_of(base), lines_of(mine), lines_of(theirs));
    // sides: false = mine, true = theirs
    let mut all: Vec<(bool, Hunk)> = hunks(&diff_lines(&b, &m))
        .into_iter()
        .map(|h| (false, h))
        .chain(hunks(&diff_lines(&b, &t)).into_iter().map(|h| (true, h)))
        .collect();
    all.sort_by_key(|(side, h)| (h.b0, h.b1, *side));
    let mut parts: Vec<Part> = Vec::new();
    let mut text = String::new();
    let (mut pos, mut i) = (0usize, 0usize);
    while i < all.len() {
        let (g_side, first) = all[i];
        let (mut g0, mut g1) = (first.b0, first.b1);
        let mut group = vec![(g_side, first)];
        let mut j = i + 1;
        while j < all.len() && overlaps(&all[j].1, g0, g1) {
            g0 = g0.min(all[j].1.b0);
            g1 = g1.max(all[j].1.b1);
            group.push(all[j]);
            j += 1;
        }
        i = j;
        text.push_str(&b[pos..g0].concat());
        pos = g1;
        let side_of = |want: bool| -> Vec<Hunk> {
            group
                .iter()
                .filter(|(s, _)| *s == want)
                .map(|(_, h)| *h)
                .collect()
        };
        let (mh, th) = (side_of(false), side_of(true));
        // a side's text for the whole group range: its hunks with the base between them
        let range_of = |hs: &[Hunk], side: &[&str]| -> Option<String> {
            let (f, l) = (hs.first()?, hs.last()?);
            let start = f.s0 - (f.b0 - g0);
            let end = l.s1 + (g1 - l.b1);
            Some(side[start..end].concat())
        };
        let mine_text = range_of(&mh, &m).unwrap_or_else(|| b[g0..g1].concat());
        let theirs_text = range_of(&th, &t).unwrap_or_else(|| b[g0..g1].concat());
        if mh.is_empty() || mine_text == theirs_text {
            text.push_str(&theirs_text);
        } else if th.is_empty() {
            text.push_str(&mine_text);
        } else {
            if !text.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut text)));
            }
            parts.push(Part::Conflict(HunkConflict {
                line: g0,
                base: b[g0..g1].concat(),
                mine: mine_text,
                theirs: theirs_text,
            }));
        }
    }
    text.push_str(&b[pos..].concat());
    if !text.is_empty() || parts.is_empty() {
        parts.push(Part::Text(text));
    }
    TextMerge { parts }
}

// ---- front matter -------------------------------------------------------------------------------

/// A property both sides changed differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyConflict {
    pub name: String,
    pub base: Option<String>,
    pub mine: Option<String>,
    pub theirs: Option<String>,
}

enum Pick {
    Mine,
    Theirs,
    Conflict,
}

/// A side of a merge: the user's version or the other device's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Mine,
    Theirs,
}

/// How the conflicting properties were decided (by name): none, until the user picks.
pub type Picks<'a> = &'a dyn Fn(&str) -> Option<Side>;

fn undecided(_: &str) -> Option<Side> {
    None
}

impl Stamping {
    /// The instant a side's entry (`key: value` as written) stands for. `None` when the side has
    /// no such entry, holds the key twice, the value is not a stored time
    /// ([`note_stamp::instant_of`], the one reader) or is [`note_stamp::plausible`] no more
    /// (a broken clock's value, ADR section 2: it loses to the other side).
    fn instant(&self, key: &str, entry: Option<&str>) -> Option<i64> {
        let entry = with_newline(entry?.to_string());
        let props = patch::read_properties(&format!("---\n{entry}---\n")).ok()?;
        note_stamp::instant_of(&props, key, self.zone)
            .filter(|&at| note_stamp::plausible(at, self.now_ms))
    }

    /// The side that holds the value of `key` after a merge in which both sides changed it (or one
    /// removed what the other changed): both read, the later `updated_at` and the earlier
    /// `created_at`; one read, that side; none, mine; equal, mine. `None` when `key` is not a stamp
    /// key. Never moves `updated_at` backwards and never drops a value that reads.
    fn side(&self, key: &str, mine: Option<&str>, theirs: Option<&str>) -> Option<Side> {
        if !note_stamp::is_stamp_key(key) {
            return None;
        }
        Some(match (self.instant(key, mine), self.instant(key, theirs)) {
            (Some(m), Some(t)) => {
                let theirs_wins = if key == note_stamp::UPDATED_AT {
                    t > m
                } else {
                    t < m
                };
                if theirs_wins {
                    Side::Theirs
                } else {
                    Side::Mine
                }
            }
            (None, Some(_)) => Side::Theirs,
            _ => Side::Mine,
        })
    }
}

/// Three-way choice of one entry: same on both sides or changed on one side settles it.
fn pick<T: PartialEq>(base: Option<&T>, mine: Option<&T>, theirs: Option<&T>) -> Pick {
    if mine == theirs || theirs == base {
        Pick::Mine
    } else if mine == base {
        Pick::Theirs
    } else {
        Pick::Conflict
    }
}

fn entries<'a>(
    fm: &'a str,
    spans: &'a [(String, std::ops::Range<usize>)],
) -> BTreeMap<&'a str, &'a str> {
    // a key twice keeps its last entry; the splice below is by span, not by this map
    spans
        .iter()
        .map(|(k, r)| (k.as_str(), &fm[r.clone()]))
        .collect()
}

fn with_newline(mut s: String) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// A side's entry of `key` as far as it can be read: `None` when the side holds the key twice (it
/// has no one value).
fn readable<'a>(
    spans: &[(String, std::ops::Range<usize>)],
    key: &str,
    entry: Option<&'a str>,
) -> Option<&'a str> {
    entry.filter(|_| spans.iter().filter(|(k, _)| k == key).count() <= 1)
}

/// The merged front matter text (between the fences), or the properties that conflict.
/// `text_merges`: the bodies merge without a conflict.
fn merge_properties(
    base: &str,
    mine: &str,
    theirs: &str,
    picks: Picks<'_>,
    stamping: Option<&Stamping>,
    text_merges: bool,
) -> Result<String, Vec<PropertyConflict>> {
    let spans = |t: &str| patch::entry_spans(t).ok();
    let (Some(sb), Some(sm), Some(st)) = (spans(base), spans(mine), spans(theirs)) else {
        // not a mapping we can split: the whole block is one line-merged text
        let merged = merge_text(base, mine, theirs);
        if let Some(clean) = merged.clean() {
            return Ok(clean);
        }
        return match picks("frontmatter") {
            Some(Side::Mine) => Ok(mine.to_string()),
            Some(Side::Theirs) => Ok(theirs.to_string()),
            None => Err(vec![PropertyConflict {
                name: "frontmatter".into(),
                base: Some(base.into()),
                mine: Some(mine.into()),
                theirs: Some(theirs.into()),
            }]),
        };
    };
    let (eb, em, et) = (entries(base, &sb), entries(mine, &sm), entries(theirs, &st));
    let mut conflicts = Vec::new();
    // a chat's owner keys take one side together, whatever each of them would do alone
    let owner = merge_chat::owner_side(
        Owner::of(|k| eb.get(k).copied()),
        Owner::of(|k| em.get(k).copied()),
        Owner::of(|k| et.get(k).copied()),
        picks,
        text_merges,
    )
    .map(|side| {
        side.unwrap_or_else(|ask| {
            conflicts.push(ask);
            Side::Mine
        })
    });
    let owner_of = |key: &str| owner.filter(|_| merge_chat::OWNER_KEYS.contains(&key));
    // who settles a property both sides changed differently: the owner's side, the stamp rule for
    // the two stamp keys (a side that holds the key twice has no value to read), the later updated
    // time of a chat, else the user's pick
    let settled = |key: &str, m: Option<&&str>, t: Option<&&str>| {
        let (m, t) = (
            readable(&sm, key, m.copied()),
            readable(&st, key, t.copied()),
        );
        owner_of(key)
            .or_else(|| stamping.and_then(|s| s.side(key, m, t)))
            .or_else(|| merge_chat::updated_side(key, m, t))
            .or_else(|| picks(key))
    };
    let choose = |key: &str, b: Option<&&str>, m: Option<&&str>, t: Option<&&str>| {
        if owner_of(key).is_some() {
            Pick::Conflict
        } else {
            pick(b, m, t)
        }
    };
    let mut emitted = std::collections::BTreeSet::new();
    let mut out = String::new();
    let mut cursor = 0;
    // mine's skeleton: its own gaps and comments stay; each entry takes its decision
    for (key, range) in &sm {
        out.push_str(&mine[cursor..range.start]);
        cursor = range.end;
        let (b, m, t) = (
            eb.get(key.as_str()),
            em.get(key.as_str()),
            et.get(key.as_str()),
        );
        match choose(key, b, m, t) {
            Pick::Mine => out.push_str(&mine[range.clone()]),
            Pick::Theirs => {
                if let Some(t) = t {
                    out.push_str(&with_newline((*t).to_string()));
                }
            }
            Pick::Conflict => match settled(key, m, t) {
                Some(Side::Theirs) => {
                    // a key mine holds twice gets theirs' entry once
                    if let Some(t) = t.filter(|_| emitted.insert(key.as_str())) {
                        out.push_str(&with_newline((*t).to_string()));
                    }
                }
                Some(Side::Mine) => out.push_str(&mine[range.clone()]),
                None => {
                    out.push_str(&mine[range.clone()]);
                    conflicts.push(PropertyConflict {
                        name: key.clone(),
                        base: b.map(|s| s.to_string()),
                        mine: m.map(|s| s.to_string()),
                        theirs: t.map(|s| s.to_string()),
                    });
                }
            },
        }
    }
    out.push_str(&mine[cursor..]);
    // keys only theirs has: new from theirs (unless mine deleted what base had and theirs changed:
    // that is a conflict), in theirs' order, after mine's entries
    let mut added = String::new();
    for (key, _) in &st {
        if em.contains_key(key.as_str()) {
            continue;
        }
        let (b, t) = (eb.get(key.as_str()), et.get(key.as_str()));
        match choose(key, b, None, t) {
            Pick::Mine => {}
            Pick::Theirs => added.push_str(&with_newline((*t.expect("changed")).to_string())),
            Pick::Conflict => match settled(key, None, t) {
                Some(Side::Theirs) => {
                    if let Some(t) = t {
                        added.push_str(&with_newline((*t).to_string()));
                    }
                }
                Some(Side::Mine) => {}
                None => conflicts.push(PropertyConflict {
                    name: key.clone(),
                    base: b.map(|s| s.to_string()),
                    mine: None,
                    theirs: t.map(|s| s.to_string()),
                }),
            },
        }
    }
    if !conflicts.is_empty() {
        return Err(conflicts);
    }
    if !added.is_empty() {
        out = with_newline(out);
        out.push_str(&added);
    }
    Ok(out)
}

/// What the front matter of a note is made of: the text before the block's content (BOM, opening
/// fence), the content, and the closing fence line.
struct Fm<'a> {
    open: &'a str,
    inner: &'a str,
    close: &'a str,
    body: &'a str,
}

fn split_note(text: &str) -> Option<Fm<'_>> {
    let s = frontmatter::split(text);
    let inner = s.fm?;
    let inner_start = inner.as_ptr() as usize - text.as_ptr() as usize;
    let inner_end = inner_start + inner.len();
    Some(Fm {
        open: &text[..inner_start],
        inner,
        close: &text[inner_end..s.body_start],
        body: &text[s.body_start..],
    })
}

/// The front matter of a merged note (fences included, `""` when neither side has any): the
/// properties both sides changed differently are decided by `picks`, else returned undecided.
/// `text_merges`: the bodies merge without a conflict (it decides who owns a chat).
fn merge_front(
    fb: &Option<Fm<'_>>,
    fm: &Option<Fm<'_>>,
    ft: &Option<Fm<'_>>,
    picks: Picks<'_>,
    stamping: Option<&Stamping>,
    text_merges: bool,
) -> Result<String, Vec<PropertyConflict>> {
    // the skeleton (fences) comes from mine, else from theirs
    let (skeleton, m_in, t_in) = match (fm, ft) {
        (None, None) => return Ok(String::new()),
        (Some(m), Some(t)) => (m, m.inner, t.inner),
        (Some(m), None) => (m, m.inner, ""),
        (None, Some(t)) => (t, "", t.inner),
    };
    let b_in = fb.as_ref().map_or("", |f| f.inner);
    let inner = merge_properties(b_in, m_in, t_in, picks, stamping, text_merges)?;
    Ok(format!("{}{}{}", skeleton.open, inner, skeleton.close))
}

fn body_of(text: &str, f: &Option<Fm<'_>>) -> String {
    f.as_ref().map_or(text.to_string(), |f| f.body.to_string())
}

/// The merge of one Markdown note.
fn merge_markdown(
    base: &str,
    mine: &str,
    theirs: &str,
    stamping: Option<&Stamping>,
) -> Result<String, Conflict> {
    let (fb, fm, ft) = (split_note(base), split_note(mine), split_note(theirs));
    let body = merge_text(
        &body_of(base, &fb),
        &body_of(mine, &fm),
        &body_of(theirs, &ft),
    );
    let merged_body = body.clean();
    let front = merge_front(&fb, &fm, &ft, &undecided, stamping, merged_body.is_some());
    match (front, merged_body) {
        (Ok(front), Some(merged_body)) => Ok(format!("{front}{merged_body}")),
        (front, _) => Err(Conflict {
            hunks: body.conflicts(),
            properties: front.err().unwrap_or_default(),
        }),
    }
}

// ---- the merge view -------------------------------------------------------------------------

/// What the merge view lays out for one text file: the properties to choose and the body as a run
/// of settled text and overlaps. The three versions are the ones the caller holds (mine is the
/// buffer the user has now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewParts {
    pub markdown: bool,
    pub properties: Vec<PropertyConflict>,
    pub body: TextMerge,
}

pub fn is_markdown(path: &str) -> bool {
    matches!(extension(path).as_str(), "md" | "markdown")
}

/// The pieces of the merge of `mine` and `theirs` over `base`, conflicts included.
pub fn view_parts(
    path: &str,
    base: &str,
    mine: &str,
    theirs: &str,
    stamping: &Stamping,
) -> ViewParts {
    if is_markdown(path) {
        let (fb, fm, ft) = (split_note(base), split_note(mine), split_note(theirs));
        let body = merge_text(
            &body_of(base, &fb),
            &body_of(mine, &fm),
            &body_of(theirs, &ft),
        );
        let properties = merge_front(
            &fb,
            &fm,
            &ft,
            &undecided,
            stamping.for_path(path),
            body.clean().is_some(),
        )
        .err()
        .unwrap_or_default();
        return ViewParts {
            markdown: true,
            properties,
            body,
        };
    }
    let mut body = merge_text(base, mine, theirs);
    if body.clean().is_none()
        && matches!(extension(path).as_str(), "json" | "canvas" | "excalidraw")
    {
        if let Some(text) = merge_json_keys(base, mine, theirs) {
            body = TextMerge {
                parts: vec![Part::Text(text)],
            };
        }
    }
    ViewParts {
        markdown: false,
        properties: Vec::new(),
        body,
    }
}

/// The file the user's choices make: for a note the front matter (the conflicting properties
/// decided by `picks`) followed by `body`; any other file is `body`. `Err` lists the properties
/// still undecided. `path` (mine's) says how the file reads; `stamping` is `Stamping::for_path` of where the
/// result is written: `Some` when the two stamp keys are settled there ([`note_stamp::eligible`]).
pub fn compose(
    path: &str,
    base: &str,
    mine: &str,
    theirs: &str,
    picks: Picks<'_>,
    body: &str,
    stamping: Option<&Stamping>,
) -> Result<String, Vec<PropertyConflict>> {
    if !is_markdown(path) {
        return Ok(body.to_string());
    }
    let (fb, fm, ft) = (split_note(base), split_note(mine), split_note(theirs));
    // as the view found it: `body` is the user's result, not one of the three texts
    let text_merges = merge_text(
        &body_of(base, &fb),
        &body_of(mine, &fm),
        &body_of(theirs, &ft),
    )
    .clean()
    .is_some();
    Ok(format!(
        "{}{body}",
        merge_front(&fb, &fm, &ft, picks, stamping, text_merges)?
    ))
}

/// A whole side taken (the merge view's "Take mine" and "Take theirs", `writer git:resolve`):
/// `taken` as it is, except the two stamp keys, which `stamping` settles over both sides as in
/// every merge (the earlier `created_at`, the later `updated_at`; a value that does not read loses,
/// a tie or no value that reads keeps `taken`'s), only for a note `path` names, the path the
/// result is written to ([`note_stamp::eligible`]). A chat's owner keys come from the other side
/// when its epoch is higher (the chat was handed over; taking the text does not take it back), and
/// its updated time is the later one ([`merge_chat`]). Any other file is `taken` byte for byte, and
/// so is a `taken` whose front matter cannot be read safely (an opening fence never closed).
pub fn take_stamped(path: &str, taken: &str, other: &str, stamping: &Stamping) -> String {
    let stamping = stamping.for_path(path);
    let Some(fo) = split_note(other).filter(|_| is_markdown(path)) else {
        return taken.to_string();
    };
    if frontmatter::is_unterminated(taken) {
        return taken.to_string();
    }
    let ft = split_note(taken);
    let t_in = ft.as_ref().map_or("", |f| f.inner);
    let (Ok(st), Ok(so)) = (patch::entry_spans(t_in), patch::entry_spans(fo.inner)) else {
        return taken.to_string();
    };
    let (et, eo) = (entries(t_in, &st), entries(fo.inner, &so));
    // the keys the other side's entry settles: `taken` stands for mine, so a tie keeps it
    let sides = |key: &str| {
        let (t, o) = (et.get(key).copied(), eo.get(key).copied());
        (readable(&st, key, t), readable(&so, key, o))
    };
    let mut wins: Vec<&str> = Vec::new();
    if let Some(stamping) = stamping {
        wins.extend(note_stamp::KEYS.into_iter().filter(|key| {
            let (t, o) = sides(key);
            stamping.side(key, t, o) == Some(Side::Theirs)
        }));
    }
    // a taken side without front matter is no chat note
    if ft.is_some() {
        let (t, o) = (Owner::of(|k| sides(k).0), Owner::of(|k| sides(k).1));
        if t.yields_to(&o) {
            wins.extend(merge_chat::OWNER_KEYS);
        }
        let (t, o) = sides(CHAT_UPDATED);
        if merge_chat::updated_side(CHAT_UPDATED, t, o) == Some(Side::Theirs) {
            wins.push(CHAT_UPDATED);
        }
    }
    if wins.is_empty() {
        return taken.to_string();
    }
    let mut inner = String::new();
    let (mut cursor, mut emitted) = (0, std::collections::BTreeSet::new());
    for (key, range) in &st {
        inner.push_str(&t_in[cursor..range.start]);
        cursor = range.end;
        if !wins.contains(&key.as_str()) {
            inner.push_str(&t_in[range.clone()]);
        } else if emitted.insert(key.as_str()) {
            // a key `taken` holds twice gets the other's entry once
            if let Some(o) = eo.get(key.as_str()) {
                inner.push_str(&with_newline(o.to_string()));
            }
        }
    }
    inner.push_str(&t_in[cursor..]);
    for key in wins.iter().filter(|k| !et.contains_key(*k)) {
        if let Some(o) = eo.get(key) {
            inner = with_newline(inner);
            inner.push_str(&with_newline(o.to_string()));
        }
    }
    // the fences come from `taken`, else from the other side (as in a merge)
    match ft {
        Some(f) => format!("{}{inner}{}{}", f.open, f.close, f.body),
        None => {
            // a byte-order mark stays first: the block goes after it
            let (bom, rest) =
                taken.split_at(taken.len() - taken.trim_start_matches('\u{feff}').len());
            let open = fo.open.trim_start_matches('\u{feff}');
            format!("{bom}{open}{inner}{}{rest}", fo.close)
        }
    }
}

// ---- JSON ---------------------------------------------------------------------------------------

/// Per top-level key merge of three JSON objects, `None` when one is not an object or a key
/// conflicts. Serialised like mine (compact when mine is one line, else 2-space pretty).
fn merge_json_keys(base: &str, mine: &str, theirs: &str) -> Option<String> {
    use serde_json::Value;
    let parse = |t: &str| match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    };
    let (b, m, t) = (parse(base)?, parse(mine)?, parse(theirs)?);
    let mut out = serde_json::Map::new();
    let keys: std::collections::BTreeSet<&String> =
        b.keys().chain(m.keys()).chain(t.keys()).collect();
    for k in keys {
        let chosen = match pick(b.get(k), m.get(k), t.get(k)) {
            Pick::Mine => m.get(k),
            Pick::Theirs => t.get(k),
            Pick::Conflict => return None,
        };
        if let Some(v) = chosen {
            out.insert(k.clone(), v.clone());
        }
    }
    let value = Value::Object(out);
    let mut text = if mine.trim().contains('\n') {
        serde_json::to_string_pretty(&value).ok()?
    } else {
        serde_json::to_string(&value).ok()?
    };
    if mine.ends_with('\n') {
        text.push('\n');
    }
    Some(text)
}

// ---- one file -----------------------------------------------------------------------------------

/// What kept a merge from being clean.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conflict {
    pub hunks: Vec<HunkConflict>,
    pub properties: Vec<PropertyConflict>,
}

/// Why a clean result is worth telling the user about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// One side deleted the file, the other edited it: the edit won and the file is back.
    DeleteEdit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merged {
    /// The file's content (`None`: it does not exist).
    Clean {
        bytes: Option<Vec<u8>>,
        note: Option<Note>,
    },
    /// A binary changed on both sides: theirs stays at the path, mine is kept beside it.
    BinaryCopy,
    Conflict(Conflict),
}

/// Binary for the merge: not text, or an LFS pointer (two pointers are two versions of a large
/// file; their lines are never merged).
fn is_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err() || super::lfs::is_pointer(bytes)
}

fn extension(path: &str) -> String {
    path.rsplit('.')
        .next()
        .filter(|e| !e.contains('/'))
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Merges one file: `base` is the version both sides started from (`None`: added on both), `mine`
/// and `theirs` the two results (`None`: deleted). The stamp keys of a note `path` names
/// ([`note_stamp::eligible`]) are settled by `stamping`; in any other file they are ordinary
/// properties. `path` is `mine`'s, vault-relative: after a rename it decides.
pub fn merge_file(
    path: &str,
    base: Option<&[u8]>,
    mine: Option<&[u8]>,
    theirs: Option<&[u8]>,
    stamping: &Stamping,
) -> Merged {
    let clean = |bytes: Option<&[u8]>, note| Merged::Clean {
        bytes: bytes.map(<[u8]>::to_vec),
        note,
    };
    if mine == theirs || theirs == base {
        return clean(mine, None);
    }
    if mine == base {
        return clean(theirs, None);
    }
    match (mine, theirs) {
        // a delete on one side against an edit on the other: the edit wins
        (None, Some(t)) => return clean(Some(t), Some(Note::DeleteEdit)),
        (Some(m), None) => return clean(Some(m), Some(Note::DeleteEdit)),
        (None, None) => return clean(None, None),
        _ => {}
    }
    let (m, t) = (mine.unwrap_or_default(), theirs.unwrap_or_default());
    let b = base.unwrap_or_default();
    if is_binary(m) || is_binary(t) || is_binary(b) {
        return Merged::BinaryCopy;
    }
    let (b, m, t) = (
        std::str::from_utf8(b).unwrap_or_default(),
        std::str::from_utf8(m).unwrap_or_default(),
        std::str::from_utf8(t).unwrap_or_default(),
    );
    let ext = extension(path);
    let attributes = path.rsplit('/').next() == Some(".gitattributes")
        && super::ignore::has_block(m)
        && super::ignore::has_block(t);
    let text = if matches!(ext.as_str(), "md" | "markdown") {
        merge_markdown(b, m, t, stamping.for_path(path))
    } else if attributes {
        merge_attributes(b, m, t)
    } else {
        let merged = merge_text(b, m, t);
        match merged.clean() {
            Some(text) => Ok(text),
            None => {
                let json = matches!(ext.as_str(), "json" | "canvas" | "excalidraw")
                    .then(|| merge_json_keys(b, m, t))
                    .flatten();
                json.ok_or_else(|| Conflict {
                    hunks: merged.conflicts(),
                    properties: Vec::new(),
                })
            }
        }
    };
    match text {
        Ok(text) => Merged::Clean {
            bytes: Some(text.into_bytes()),
            note: None,
        },
        Err(c) => Merged::Conflict(c),
    }
}

/// A `.gitattributes` both devices changed: Writer's managed LFS block is merged as the union of
/// the two sides' lines (each device added a large file), everything outside it as plain text
/// (the block stands for itself as one line meanwhile), so a line either side added outside the
/// block is kept and a true overlap outside it is a normal conflict.
fn merge_attributes(base: &str, mine: &str, theirs: &str) -> Result<String, Conflict> {
    use super::lfs::{block, union_block, BLOCK_PLACEHOLDER};
    let held = |s: &str| super::ignore::replace_block(s, BLOCK_PLACEHOLDER);
    let merged = merge_text(&held(base), &held(mine), &held(theirs));
    match merged.clean() {
        Some(text) => Ok(text.replace(BLOCK_PLACEHOLDER, &block(&union_block(base, mine, theirs)))),
        None => Err(Conflict {
            hunks: merged.conflicts(),
            properties: Vec::new(),
        }),
    }
}

/// `Plan.png` to `Plan (conflict Studio 2026-11-20 1403).png`, beside the original.
pub fn conflict_copy_name(
    path: &str,
    device: &str,
    stamp: &str,
    taken: &dyn Fn(&str) -> bool,
) -> String {
    let (dir, file) = path.rsplit_once('/').map_or(("", path), |(d, f)| (d, f));
    let (stem, ext) = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (file, String::new()),
    };
    let device: String = device
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '(' | ')'))
        .collect();
    let at = |n: usize| {
        let count = if n > 1 {
            format!(" {n}")
        } else {
            String::new()
        };
        let name = format!("{stem} (conflict {} {stamp}{count}){ext}", device.trim());
        if dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        }
    };
    // two conflicts of one file in one minute keep both copies
    (1..)
        .map(at)
        .find(|name| !taken(name))
        .expect("an unbounded counter finds a free name")
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
