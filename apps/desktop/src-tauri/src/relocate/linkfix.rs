//! Link updates for `move` and `rename` (shared by the CLI and the app): rewrite wikilinks, embeds and
//! markdown links that point at the moved file, keeping each link's style
//! (bare name stays a bare name while that still resolves to the file, path
//! style stays path style, relative stays relative), its `#heading` and its
//! `|alias`. Links inside code spans and fenced blocks are never touched
//! (same scanner as the index). Pure text transforms; the commands do the I/O.

use crate::index::frontmatter::fm_span;
use crate::index::link_rewrite::{LinkRewrite, LinkSource, Moves, Referrers, Rewrite, Unparsable};
use crate::index::markdown::{
    fence_closes, fence_open, mask_code_spans, percent_decode, scan_links, LinkKind, ParsedLink,
};
use crate::index::resolve::PathIndex;

pub struct Move<'a> {
    pub old: &'a str,
    pub new: &'a str,
}

fn folder_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

fn is_md(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".md")
}

fn strip_md(s: &str) -> &str {
    if is_md(s) {
        &s[..s.len() - 3]
    } else {
        s
    }
}

pub fn relative_path(from_dir: &str, to: &str) -> String {
    let f: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let max = t.len().saturating_sub(1);
    let common = f
        .iter()
        .zip(t.iter())
        .take(max)
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<&str> = vec![".."; f.len() - common];
    parts.extend(&t[common..]);
    parts.join("/")
}

fn encode_md_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for c in p.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '%' => out.push_str("%25"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            c => out.push(c),
        }
    }
    out
}

/// Every link of `text` with absolute byte spans: frontmatter strings first,
/// then body lines outside code.
fn collect_links(text: &str) -> Vec<ParsedLink> {
    let mut out = Vec::new();
    let mut body_start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    if let Some(span) = fm_span(text) {
        for mut l in scan_links(&text[span.fm_start..span.fm_end]) {
            l.span = (l.span.0 + span.fm_start, l.span.1 + span.fm_start);
            out.push(l);
        }
        body_start = text[span.fm_end..]
            .find('\n')
            .map_or(text.len(), |i| span.fm_end + i + 1);
    }
    let mut offset = body_start;
    let mut fence: Option<(char, usize)> = None;
    for raw_line in text[body_start..].split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\n', '\r']);
        let start = offset;
        offset += raw_line.len();
        if let Some((ch, len)) = fence {
            if fence_closes(line, ch, len) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_open(line) {
            fence = Some(open);
            continue;
        }
        let masked = mask_code_spans(line);
        for mut l in scan_links(&masked) {
            l.span = (l.span.0 + start, l.span.1 + start);
            out.push(l);
        }
    }
    out
}

#[derive(PartialEq)]
enum Style {
    Bare,
    Path,
    Relative,
}

fn style_of(raw: &str) -> Style {
    if raw.starts_with("./") || raw.starts_with("../") {
        Style::Relative
    } else if raw.contains('/') {
        Style::Path
    } else {
        Style::Bare
    }
}

fn new_raw(
    link: &ParsedLink,
    retargeted: bool,
    src_after: &str,
    target_after: &str,
    after: &PathIndex,
) -> Option<String> {
    let markdown_kind = matches!(link.kind, LinkKind::Markdown | LinkKind::MarkdownEmbed);
    let style = style_of(&link.raw);
    if markdown_kind {
        if link.raw.starts_with('/') {
            return retargeted.then(|| format!("/{target_after}"));
        }
        return Some(relative_path(folder_of(src_after), target_after));
    }
    let keep_ext = link.raw.to_ascii_lowercase().ends_with(".md") || !is_md(target_after);
    let trim = |s: &str| {
        if keep_ext {
            s.to_string()
        } else {
            strip_md(s).to_string()
        }
    };
    match style {
        Style::Relative => {
            let rel = relative_path(folder_of(src_after), target_after);
            let rel = if rel.starts_with("../") || !link.raw.starts_with("./") {
                rel
            } else {
                format!("./{rel}")
            };
            Some(trim(&rel))
        }
        _ if !retargeted => None,
        Style::Path => Some(trim(target_after)),
        Style::Bare => {
            Some(after.shortest_text(src_after, target_after, link.kind, keep_ext, false))
        }
    }
}

/// Byte range of the target text inside the link's span in `text`.
fn target_range(text: &str, link: &ParsedLink) -> Option<(usize, usize)> {
    let (s, e) = link.span;
    let t = text.get(s..e)?;
    match link.kind {
        LinkKind::Wikilink | LinkKind::Embed => {
            let prefix = if t.starts_with("![[") { 3 } else { 2 };
            let inner = t.get(prefix..)?;
            let at = inner.find(&link.raw)?;
            Some((s + prefix + at, s + prefix + at + link.raw.len()))
        }
        LinkKind::Markdown | LinkKind::MarkdownEmbed => {
            let open = t.find("](")? + 2;
            let rest = &t[open..];
            let (skip, end) = if rest.starts_with('<') {
                (1, rest.find('>')?)
            } else {
                (
                    0,
                    rest.find([')', ' ', '\t', '#', '\n']).unwrap_or(rest.len()),
                )
            };
            let dest = rest.get(skip..end)?;
            // `<a b.md#H>`: the fragment sits inside the brackets
            let (dest, end) = match dest.find('#') {
                Some(h) if skip == 1 => (&dest[..h], skip + h),
                _ => (dest, end),
            };
            (percent_decode(dest) == link.raw).then_some((s + open + skip, s + open + end))
        }
    }
}

/// A link with the byte range of its target text (`None`: not locatable).
struct Found {
    link: ParsedLink,
    range: Option<(usize, usize)>,
}

/// Inner byte ranges of `link("x")` / `file("x")` string literals in a `.base`
/// file (the expression language's two ways to name a file).
fn base_call_literals(text: &str) -> Vec<Found> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for name in ["link(", "file("] {
        let mut from = 0;
        while let Some(at) = text[from..].find(name) {
            let start = from + at;
            from = start + name.len();
            // a call, not the tail of another identifier (`mylink(`)
            if start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_') {
                continue;
            }
            let mut i = from;
            while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
                i += 1;
            }
            let Some(&quote) = b.get(i) else { continue };
            // a quote inside YAML double quotes is written `\"`
            let (quote, open_len) = match (quote, b.get(i + 1)) {
                (b'\\', Some(&q @ (b'"' | b'\''))) => (q, 2),
                (q @ (b'"' | b'\''), _) => (q, 1),
                _ => continue,
            };
            let inner_start = i + open_len;
            let Some(len) =
                text[inner_start..].find(|c: char| c as u32 == quote as u32 || c == '\n')
            else {
                continue;
            };
            if text.as_bytes()[inner_start + len] != quote {
                continue;
            }
            let mut inner_end = inner_start + len;
            if open_len == 2 && b[inner_end - 1] == b'\\' {
                inner_end -= 1;
            }
            let raw = &text[inner_start..inner_end];
            if raw.is_empty() || raw.contains("\\") {
                continue;
            }
            out.push(Found {
                link: ParsedLink {
                    raw: raw.to_string(),
                    kind: LinkKind::Wikilink,
                    display: None,
                    subpath: None,
                    span: (inner_start, inner_end),
                },
                range: Some((inner_start, inner_end)),
            });
        }
    }
    out
}

fn apply_found(
    text: &str,
    found: Vec<Found>,
    src_before: &str,
    src_after: &str,
    moves: &Moves,
    before: &PathIndex,
    after: &PathIndex,
) -> Rewrite {
    let src_moved = src_before != src_after;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut skipped = 0;
    for Found { link, range } in found {
        if link.raw.is_empty() {
            continue;
        }
        let Some(resolved) = before.resolve(src_before, &link.raw, link.kind) else {
            continue;
        };
        let moved_to = moves.get(&resolved);
        let retargeted = moved_to.is_some();
        let relative = matches!(link.kind, LinkKind::Markdown | LinkKind::MarkdownEmbed)
            || style_of(&link.raw) == Style::Relative;
        if !retargeted && !(src_moved && relative) {
            continue;
        }
        let target_after = moved_to.map_or(resolved.as_str(), String::as_str);
        let Some(replacement) = new_raw(&link, retargeted, src_after, target_after, after) else {
            continue;
        };
        if replacement == link.raw {
            continue;
        }
        let replacement = if matches!(link.kind, LinkKind::Markdown | LinkKind::MarkdownEmbed) {
            encode_md_path(&replacement)
        } else {
            replacement
        };
        match range {
            Some((s, e)) => edits.push((s, e, replacement)),
            None => skipped += 1,
        }
    }
    edits.sort_by_key(|e| e.0);
    let changed = edits.len();
    let mut out = text.to_string();
    for (s, e, r) in edits.into_iter().rev() {
        out.replace_range(s..e, &r);
    }
    Rewrite {
        text: out,
        changed,
        skipped,
    }
}

/// Rewrite the links of one note. `src_before`/`src_after` differ when the
/// note itself is the file being moved (its relative links must follow).
pub fn rewrite_text(
    text: &str,
    src_before: &str,
    src_after: &str,
    mv: &Move,
    before: &PathIndex,
    after: &PathIndex,
) -> Rewrite {
    let found = collect_links(text)
        .into_iter()
        .map(|link| {
            let range = target_range(text, &link);
            Found { link, range }
        })
        .collect();
    apply_found(text, found, src_before, src_after, &one(mv), before, after)
}

/// The note kind's entry in the file-kind registry: the links of a note, found by the index.
pub const NOTE_LINKS: LinkRewrite = LinkRewrite {
    rewrite: rewrite_note_kind,
    referrers: Referrers::Backlinks,
    #[cfg(test)]
    fixture: None,
};

/// The base kind's entry: a `.base` is not link-indexed, so its referrers are found by name.
pub const BASE_LINKS: LinkRewrite = LinkRewrite {
    rewrite: rewrite_base_kind,
    referrers: Referrers::NameScan,
    #[cfg(test)]
    fixture: None,
};

fn rewrite_note_kind(s: &LinkSource<'_>) -> Result<Rewrite, Unparsable> {
    Ok(rewrite_text_many(
        s.text,
        s.src,
        s.src_after,
        s.moves,
        s.before,
        s.after,
    ))
}

fn rewrite_base_kind(s: &LinkSource<'_>) -> Result<Rewrite, Unparsable> {
    Ok(rewrite_base_text(s.text, s.src, s.moves, s.before, s.after))
}

/// [`rewrite_text`] for a move of several files at once (a folder).
pub fn rewrite_text_many(
    text: &str,
    src_before: &str,
    src_after: &str,
    moves: &Moves,
    before: &PathIndex,
    after: &PathIndex,
) -> Rewrite {
    let found = collect_links(text)
        .into_iter()
        .map(|link| {
            let range = target_range(text, &link);
            Found { link, range }
        })
        .collect();
    apply_found(text, found, src_before, src_after, moves, before, after)
}

fn one(mv: &Move) -> Moves {
    Moves::from([(mv.old.to_string(), mv.new.to_string())])
}

/// The links someone else rewrote in a note, carried to the text of a writer that holds the note
/// in memory. `baseline` is the note's text as the writer last sent it, `disk` as it is now,
/// `pane` the writer's own newer text. The links of `baseline` and `disk` are paired by position;
/// the pairing is trusted only when it is proven that the disk change was nothing but retargeted
/// links (the baseline with those edits applied is exactly `disk`, and one raw target maps to one
/// new target), and that the writer left what it had sent alone up to its last link (`pane` and
/// `baseline` agree up to the end of the baseline's last link, so the positions line up). Then
/// each changed target retargets the same-position link of `pane`: a link the writer added after
/// keeps its own target. Byte-minimal. `None`: nothing to carry, or any check failed (a hand edit
/// that shifted links, a retry that rewrote its last message): the writer's text stands.
pub fn retarget_links(pane: &str, baseline: &str, disk: &str) -> Option<String> {
    let proof = prove_retargeted(baseline, disk)?;
    let (b, d, edits_at) = (&proof.before, &proof.after, &proof.edits);
    let p = links_of(pane);
    if p.len() < b.len() {
        return None;
    }
    let same = |x: &ParsedLink, y: &ParsedLink| x.raw == y.raw && x.kind == y.kind;
    if b.iter().zip(&p).any(|(x, y)| !same(&x.link, &y.link)) {
        return None;
    }
    // (b) the writer's text agrees with what it sent up to the end of the last link it had
    if let (Some(last_b), Some(last_p)) = (b.last(), p.get(b.len().wrapping_sub(1))) {
        let (eb, ep) = (last_b.link.span.1, last_p.link.span.1);
        if baseline.get(..eb)? != pane.get(..ep)? {
            return None;
        }
    }
    let mut out = pane.to_string();
    let mut pane_edits: Vec<(usize, usize, String)> = Vec::new();
    for &(i, _, _) in edits_at {
        let (s, e) = p[i].range?;
        pane_edits.push((s, e, encode_target(&d[i])));
    }
    pane_edits.sort_by_key(|e| e.0);
    for (s, e, r) in pane_edits.into_iter().rev() {
        out.replace_range(s..e, &r);
    }
    Some(out)
}

/// Is everything that differs between `before` and `after` a link retargeted (a move's rewrite of
/// the notes that pointed at the moved file)? The one proof, shared by [`retarget_links`] and by
/// what dates a note from history (`git::note_history`): the links are paired by position, one raw
/// target maps to one new target, at least one changed, and `before` with those edits applied is
/// exactly `after`. Any other difference, a single added word included, is `false`.
pub fn only_links_retargeted(before: &str, after: &str) -> bool {
    prove_retargeted(before, after).is_some()
}

fn links_of(text: &str) -> Vec<Found> {
    collect_links(text)
        .into_iter()
        .map(|link| {
            let range = target_range(text, &link);
            Found { link, range }
        })
        .collect()
}

fn encode_target(f: &Found) -> String {
    if matches!(f.link.kind, LinkKind::Markdown | LinkKind::MarkdownEmbed) {
        encode_md_path(&f.link.raw)
    } else {
        f.link.raw.clone()
    }
}

/// The links of both texts and the pairs that changed (index, start, end in `baseline`), when the
/// change is proven to be nothing but retargeted links.
struct Retargeted {
    before: Vec<Found>,
    after: Vec<Found>,
    edits: Vec<(usize, usize, usize)>,
}

fn prove_retargeted(baseline: &str, disk: &str) -> Option<Retargeted> {
    let (b, d) = (links_of(baseline), links_of(disk));
    if b.len() != d.len() {
        return None;
    }
    // the pairs that changed, with one new target per old one
    let mut map: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut edits_at: Vec<(usize, usize, usize)> = Vec::new();
    for (i, (old, new)) in b.iter().zip(&d).enumerate() {
        if old.link.kind != new.link.kind {
            return None;
        }
        if old.link.raw == new.link.raw {
            continue;
        }
        if map
            .insert(&old.link.raw, &new.link.raw)
            .is_some_and(|prev| prev != new.link.raw)
        {
            return None;
        }
        let (s, e) = old.range?;
        edits_at.push((i, s, e));
    }
    if edits_at.is_empty() {
        return None;
    }
    // the baseline with the pair edits applied is the disk text, byte for byte
    let mut rebuilt = baseline.to_string();
    for &(i, s, e) in edits_at.iter().rev() {
        rebuilt.replace_range(s..e, &encode_target(&d[i]));
    }
    if rebuilt != disk {
        return None;
    }
    Some(Retargeted {
        before: b,
        after: d,
        edits: edits_at,
    })
}

/// Retitle: in a note's wikilinks and embeds that resolve to `target`, replace the alias text
/// `old` with `new` (`None` drops the alias: `[[File|Old]]` becomes `[[File]]`). Links without an
/// alias, with another alias, to other files or inside code are untouched; the target, heading
/// and brackets are never rewritten. Byte-minimal like the move rewrite.
pub fn rewrite_alias_text(
    text: &str,
    src: &str,
    target: &str,
    old: &str,
    new: Option<&str>,
    paths: &PathIndex,
) -> Rewrite {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for link in collect_links(text) {
        if !matches!(link.kind, LinkKind::Wikilink | LinkKind::Embed) || link.raw.is_empty() {
            continue;
        }
        if link.display.as_deref().map(str::trim) != Some(old.trim()) {
            continue;
        }
        if paths.resolve(src, &link.raw, link.kind).as_deref() != Some(target) {
            continue;
        }
        let (s, e) = link.span;
        let Some(t) = text.get(s..e) else { continue };
        let prefix = if t.starts_with("![[") { 3 } else { 2 };
        let Some(inner) = t.get(prefix..t.len().saturating_sub(2)) else {
            continue;
        };
        let Some(pipe) = inner.find('|') else {
            continue;
        };
        let alias_start = s + prefix + pipe + 1;
        let alias_end = e - 2;
        match new {
            Some(n) => edits.push((alias_start, alias_end, n.to_string())),
            None => {
                // `\|` inside a table cell: drop the escape with the pipe.
                let escaped = pipe > 0 && inner.as_bytes()[pipe - 1] == b'\\';
                edits.push((
                    alias_start - 1 - usize::from(escaped),
                    alias_end,
                    String::new(),
                ));
            }
        }
    }
    edits.sort_by_key(|e| e.0);
    let changed = edits.len();
    let mut out = text.to_string();
    for (s, e, r) in edits.into_iter().rev() {
        out.replace_range(s..e, &r);
    }
    Rewrite {
        text: out,
        changed,
        skipped: 0,
    }
}

/// Rewrite the references of a `.base` file: `[[wikilinks]]` anywhere in its
/// YAML and the string literal of `link("x")` / `file("x")` calls. Markdown
/// links are not a thing in bases and are left alone.
pub fn rewrite_base_text(
    text: &str,
    src: &str,
    moves: &Moves,
    before: &PathIndex,
    after: &PathIndex,
) -> Rewrite {
    let mut found: Vec<Found> = scan_links(text)
        .into_iter()
        .filter(|l| matches!(l.kind, LinkKind::Wikilink | LinkKind::Embed))
        .map(|link| {
            let range = target_range(text, &link);
            Found { link, range }
        })
        .collect();
    found.extend(base_call_literals(text));
    apply_found(text, found, src, src, moves, before, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(paths: &[&str]) -> PathIndex {
        PathIndex::from_paths(paths.iter().map(|s| s.to_string()))
    }

    fn after_of(before: &PathIndex, old: &str, new: &str) -> PathIndex {
        let mut a = before.clone();
        a.remove(old);
        a.insert(new.to_string());
        a
    }

    fn run(
        text: &str,
        src: &str,
        src_after: &str,
        paths: &[&str],
        old: &str,
        new: &str,
    ) -> Rewrite {
        let before = idx(paths);
        let after = after_of(&before, old, new);
        rewrite_text(text, src, src_after, &Move { old, new }, &before, &after)
    }

    #[test]
    fn only_links_retargeted_is_the_one_proof() {
        // a retargeted link, whatever its kind: yes
        assert!(only_links_retargeted(
            "see [[b]] and [x](b.md)\n",
            "see [[c]] and [x](c.md)\n"
        ));
        // anything else that differs, a word added included: no
        assert!(!only_links_retargeted("see [[b]]\n", "see [[c]] now\n"));
        // nothing differs: no link was retargeted
        assert!(!only_links_retargeted("see [[b]]\n", "see [[b]]\n"));
        // one raw target mapped to two new ones is not a move's rewrite
        assert!(!only_links_retargeted("[[b]] [[b]]\n", "[[c]] [[d]]\n"));
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative_path("a/b", "a/c.md"), "../c.md");
        assert_eq!(relative_path("", "a/c.md"), "a/c.md");
        assert_eq!(relative_path("a", "a/c.md"), "c.md");
        assert_eq!(relative_path("a/b", "x.md"), "../../x.md");
    }

    #[test]
    fn rename_keeps_bare_style_alias_heading_and_embed() {
        let r = run(
            "see [[Old]] and [[Old#Sec|shown]] and ![[Old]] and [[Other]]\n",
            "Home.md",
            "Home.md",
            &["Home.md", "Old.md", "Other.md"],
            "Old.md",
            "New Name.md",
        );
        assert_eq!(
            r.text,
            "see [[New Name]] and [[New Name#Sec|shown]] and ![[New Name]] and [[Other]]\n"
        );
        assert_eq!(r.changed, 3);
        assert_eq!(r.skipped, 0);
    }

    #[test]
    fn rename_keeps_a_block_id_on_wiki_and_markdown_links() {
        // `[[Note#^id]]` names a table (SPECs/charts-spec.md): the id survives the rewrite
        let r = run(
            "[[Old#^sales-q3]] [[Old#^t|alias]] ![[Old#^t]] [x](Old.md#^sales-q3)\n",
            "Home.md",
            "Home.md",
            &["Home.md", "Old.md"],
            "Old.md",
            "Budget.md",
        );
        assert_eq!(
            r.text,
            "[[Budget#^sales-q3]] [[Budget#^t|alias]] ![[Budget#^t]] [x](Budget.md#^sales-q3)\n"
        );
        assert_eq!(r.changed, 4);
    }

    #[test]
    fn move_keeps_bare_links_that_still_resolve_and_rewrites_path_links() {
        let r = run(
            "[[Note]] [[Folder/Note]] [[Folder/Note.md]]\n",
            "Home.md",
            "Home.md",
            &["Home.md", "Folder/Note.md"],
            "Folder/Note.md",
            "Archive/Note.md",
        );
        assert_eq!(r.text, "[[Note]] [[Archive/Note]] [[Archive/Note.md]]\n");
        assert_eq!(r.changed, 2);
    }

    #[test]
    fn ambiguous_bare_name_falls_back_to_the_full_path() {
        // after the move there are two Note.md files, nearest-folder wins for
        // a source in `B`, so a bare link from `Home` would be ambiguous.
        let r = run(
            "[[Note]]\n",
            "Home.md",
            "Home.md",
            &["Home.md", "A/Note.md", "B/Note.md", "C/Z.md"],
            "A/Note.md",
            "C/Note.md",
        );
        // bare name resolves (shortest path, then lexicographic) to B/Note.md
        // after the move, so the link needs the path form.
        assert_eq!(r.text, "[[C/Note]]\n");
    }

    #[test]
    fn markdown_links_are_relative_and_encoded() {
        let r = run(
            "[a](../docs/My%20Note.md#top) ![i](../docs/pic.png) [w](https://x.y/z.md)\n",
            "notes/Src.md",
            "notes/Src.md",
            &["notes/Src.md", "docs/My Note.md", "docs/pic.png"],
            "docs/My Note.md",
            "archive/My Note.md",
        );
        assert_eq!(
            r.text,
            "[a](../archive/My%20Note.md#top) ![i](../docs/pic.png) [w](https://x.y/z.md)\n"
        );
    }

    #[test]
    fn frontmatter_links_are_updated_and_code_is_not() {
        let text = "---\nrel: \"[[Old]]\"\nlist:\n  - \"[[Old|x]]\"\n---\nbody [[Old]] `[[Old]]`\n```\n[[Old]]\n```\n";
        let r = run(
            text,
            "Home.md",
            "Home.md",
            &["Home.md", "Old.md"],
            "Old.md",
            "New.md",
        );
        assert_eq!(
            r.text,
            "---\nrel: \"[[New]]\"\nlist:\n  - \"[[New|x]]\"\n---\nbody [[New]] `[[Old]]`\n```\n[[Old]]\n```\n"
        );
        assert_eq!(r.changed, 3);
    }

    #[test]
    fn unquoted_frontmatter_wikilinks_are_updated_too() {
        let text = "---\nrel: [[Old]]\nlist:\n  - [[Old#Top|x]]\n---\nbody\n";
        let r = run(
            text,
            "Home.md",
            "Home.md",
            &["Home.md", "Old.md"],
            "Old.md",
            "New.md",
        );
        assert_eq!(
            r.text,
            "---\nrel: [[New]]\nlist:\n  - [[New#Top|x]]\n---\nbody\n"
        );
    }

    #[test]
    fn relationships_properties_are_rewritten_in_every_shape() {
        // single, flow list, block list; alias, heading, heading+alias and folder forms; CRLF;
        // links to other notes stay as they are
        let text = "---\r\nmanager: \"[[Old]]\"\r\nteam: [\"[[Old|Boss]]\", \"[[Other]]\"]\r\nboard:\r\n  - \"[[Old#Goals]]\"\r\n  - \"[[people/Old#Goals|G]]\"\r\n  - \"[[Other|Old]]\"\r\n---\r\nbody\r\n";
        let r = run(
            text,
            "Home.md",
            "Home.md",
            &["Home.md", "people/Old.md", "Other.md"],
            "people/Old.md",
            "people/New.md",
        );
        assert_eq!(
            r.text,
            "---\r\nmanager: \"[[New]]\"\r\nteam: [\"[[New|Boss]]\", \"[[Other]]\"]\r\nboard:\r\n  - \"[[New#Goals]]\"\r\n  - \"[[people/New#Goals|G]]\"\r\n  - \"[[Other|Old]]\"\r\n---\r\nbody\r\n"
        );
        assert_eq!(r.changed, 4);
    }

    #[test]
    fn the_moved_note_keeps_its_own_relative_links_valid() {
        // Src moves from notes/ to deep/er/; it links to docs/spec.md with a
        // markdown link (relative) and to a sibling with ./
        let before = idx(&["notes/Src.md", "docs/spec.md", "notes/Side.md"]);
        let (old, new) = ("notes/Src.md", "deep/er/Src.md");
        let after = after_of(&before, old, new);
        let text = "[s](../docs/spec.md) [[./Side]] [[docs/spec]] [[Side]]\n";
        let r = rewrite_text(text, old, new, &Move { old, new }, &before, &after);
        assert_eq!(
            r.text,
            "[s](../../docs/spec.md) [[../../notes/Side]] [[docs/spec]] [[Side]]\n"
        );
    }

    #[test]
    fn unrelated_text_is_untouched_byte_for_byte() {
        let text = "\u{feff}---\r\ntitle: x\r\n---\r\nno links here [[Other]]\r\n";
        let r = run(
            text,
            "A.md",
            "A.md",
            &["A.md", "Old.md", "Other.md"],
            "Old.md",
            "New.md",
        );
        assert_eq!(r.text, text);
        assert_eq!(r.changed, 0);
    }

    #[test]
    fn table_pipe_alias_and_nonmarkdown_targets() {
        let r = run(
            "| [[Old\\|al]] | ![[pic.png]] |\n",
            "A.md",
            "A.md",
            &["A.md", "Old.md", "img/pic.png"],
            "img/pic.png",
            "img/photo.png",
        );
        assert_eq!(r.text, "| [[Old\\|al]] | ![[photo.png]] |\n");
    }

    #[test]
    fn retarget_links_carries_new_targets_by_position() {
        let base = "see [[A]] and [[B]].\n";
        let disk = "see [[X]] and [[B]].\n";
        let pane = "see [[A]] and [[B]].\nmore [[A]]\n";
        // only the paired link moves: the link the pane added keeps its target
        assert_eq!(
            retarget_links(pane, base, disk).as_deref(),
            Some("see [[X]] and [[B]].\nmore [[A]]\n")
        );
    }

    #[test]
    fn retarget_links_refuses_what_it_cannot_prove() {
        let base = "see [[A]] and [[B]].\n";
        // a hand edit beside the link: the disk is not the baseline with retargeted links
        assert_eq!(
            retarget_links(base, base, "see [[X]] and [[B]], ok.\n"),
            None
        );
        // the pane changed what precedes a baseline link: positions do not line up
        assert_eq!(
            retarget_links("look [[A]] and [[B]].\n", base, "see [[X]] and [[B]].\n"),
            None
        );
        // one raw target mapped to two new ones
        assert_eq!(
            retarget_links("[[A]] [[A]]\n", "[[A]] [[A]]\n", "[[X]] [[Y]]\n"),
            None
        );
        // nothing changed
        assert_eq!(retarget_links(base, base, base), None);
    }
}
