//! How a rename rewrites the links in a drawing: the `drawing` kind's entry in the file-kind
//! registry (`FileKind::links`, ADR 2026-12-21, spec `SPECs/link-rewrite-by-file-kind-spec.md`),
//! beside the codec it goes through.
//!
//! A drawing holds a link in more than one place. A plain `.excalidraw` holds it in the JSON: the
//! `link` of an element, and the text of a text element. A `.excalidraw.md` holds the same in its
//! `## Drawing` block and writes them again as Markdown (`## Element Links`, `## Text Elements`,
//! `## Embedded Files`), where the note's own rewriter finds them. Both are rewritten and by the
//! same rule, so the two places agree: the editor reads the block and writes the Markdown from it,
//! so a block left behind would put the old link back on the next save.
//!
//! Edits are byte-minimal. The data is patched as JSON text (the string literal of a changed
//! `link`, and the `version` of its element, nothing else), never parsed and written again; a
//! `compressed-json` block is decompressed, patched and compressed again, so only its bytes
//! change. An element whose link changed moves its `version` on (`reconcile` takes the higher
//! version), so a tab that has the drawing open takes the new link through the live reload and
//! never saves the old one back. A drawing that does not parse is refused (`Unparsable`) and left
//! as it is.

use super::excalidraw_md::{self as md, Format};
use crate::index::link_rewrite::{LinkRewrite, LinkSource, Referrers, Rewrite, Unparsable};
use crate::relocate::linkfix::rewrite_text_many;

/// The kind's entry: the index holds the links of a drawing (`Extracted::links`), so its referrers
/// are the backlinks; with the feature off the registry scans by name instead.
pub const LINKS: LinkRewrite = LinkRewrite {
    rewrite,
    referrers: Referrers::Backlinks,
    #[cfg(test)]
    fixture: Some(("Arch.excalidraw", FIXTURE)),
};

/// A plain drawing whose elements link `[[Old]]` and `[[Old#H|a]]`: the contract fixture.
#[cfg(test)]
pub const FIXTURE: &str = r#"{"type":"excalidraw","version":2,"elements":[{"id":"a","type":"rectangle","version":1,"link":"[[Old]]"},{"id":"b","type":"rectangle","version":1,"link":"[[Old#H|a]]"}],"appState":{},"files":{}}"#;

fn rewrite(s: &LinkSource<'_>) -> Result<Rewrite, Unparsable> {
    let format = md::format_of(s.src).ok_or(Unparsable)?;
    // a drawing note with no data block at all is a note like any other, whatever its name: the
    // Markdown is all there is to rewrite
    if format == Format::Md && !md::has_data_block(s.text) {
        return Ok(markdown_of(s.text, s));
    }
    // a drawing that does not read (a damaged block, bad JSON) is not rewritten in part
    md::parse(s.text, format).map_err(|_| Unparsable)?;
    // the Markdown of a drawing note: its sections and everything the user typed around the data
    // (the data block is a code fence: the note's rewriter leaves it alone)
    let markdown = match format {
        Format::Md => markdown_of(s.text, s),
        Format::Plain => Rewrite {
            text: s.text.to_string(),
            changed: 0,
            skipped: 0,
        },
    };
    let mut data = Counts::default();
    let text = md::edit_data(&markdown.text, format, |json| {
        let patched = patch_elements(json, &|t| markdown_of(t, s))?;
        Ok(patched.map(|p| {
            data = p.counts;
            p.json
        }))
    })
    .map_err(|_| Unparsable)?;
    // the same link is in the data and in its Markdown line: it counts once, and so does a link
    // that could not be located
    Ok(Rewrite {
        text,
        changed: markdown.changed.max(data.changed),
        skipped: markdown.skipped.max(data.skipped),
    })
}

fn markdown_of(t: &str, s: &LinkSource<'_>) -> Rewrite {
    rewrite_text_many(t, s.src, s.src_after, s.moves, s.before, s.after)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    changed: usize,
    skipped: usize,
}

struct Patched {
    json: String,
    counts: Counts,
}

/// The strings of an element that can hold a link: its `link`, and the text of a text element
/// (`text` as drawn, `originalText` as typed, `rawText` as the plugin keeps it: the same links
/// three times). The link counts for itself and the text for once, whichever of its copies
/// changed.
const LINK_KEY: &str = "link";
const TEXT_KEYS: [&str; 3] = ["text", "originalText", "rawText"];

/// The drawing data `json` with the links of its live elements rewritten by `rewrite_string`, or
/// `None` when no link changed. Errors on JSON this scanner cannot read.
fn patch_elements(
    json: &str,
    rewrite_string: &dyn Fn(&str) -> Rewrite,
) -> Result<Option<Patched>, String> {
    let bad = |_: ()| "the drawing data is not valid".to_string();
    let mut top = Cursor::at(json, 0);
    let members = top.object().map_err(bad)?;
    let Some((_, (start, end))) = members.into_iter().find(|(k, _)| k == "elements") else {
        return Ok(None);
    };
    let items = Cursor::at(json, start).array().map_err(bad)?;
    debug_assert!(end >= start);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut counts = Counts::default();
    for (s, e) in items {
        if !json[s..e].starts_with('{') {
            continue;
        }
        let members = Cursor::at(json, s).object().map_err(bad)?;
        let span = |name: &str| members.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
        if span("isDeleted").is_some_and(|(a, b)| &json[a..b] == "true") {
            continue;
        }
        let mut changed = false;
        let mut text_counts = Counts::default();
        for key in std::iter::once(LINK_KEY).chain(TEXT_KEYS) {
            let Some((a, b)) = span(key).filter(|(a, _)| json[*a..].starts_with('"')) else {
                continue;
            };
            let value: String = serde_json::from_str(&json[a..b]).map_err(|e| e.to_string())?;
            let r = rewrite_string(&value);
            let tally = if key == LINK_KEY {
                &mut counts
            } else {
                &mut text_counts
            };
            if key == LINK_KEY {
                tally.skipped += r.skipped;
                tally.changed += r.changed;
            } else {
                tally.skipped = tally.skipped.max(r.skipped);
                tally.changed = tally.changed.max(r.changed);
            }
            if r.changed == 0 {
                continue;
            }
            let literal = serde_json::to_string(&r.text).map_err(|e| e.to_string())?;
            edits.push((a, b, literal));
            changed = true;
        }
        counts.changed += text_counts.changed;
        counts.skipped += text_counts.skipped;
        if changed {
            if let Some((a, b)) = span("version") {
                // a version that cannot move on would let an open tab keep the old link: the
                // drawing is refused, not rewritten in part
                let next = next_version(&json[a..b])
                    .ok_or_else(|| "an element version cannot be advanced".to_string())?;
                edits.push((a, b, next));
            }
        }
    }
    if edits.is_empty() {
        return Ok(None);
    }
    edits.sort_by_key(|e| e.0);
    let mut out = json.to_string();
    for (a, b, text) in edits.into_iter().rev() {
        out.replace_range(a..b, &text);
    }
    Ok(Some(Patched { json: out, counts }))
}

/// The JSON number `literal` plus one, as the number: an integer in any spelling JSON allows
/// (`3`, `3.0`, `3e0`); `None` when it is not a whole number that can be advanced exactly.
fn next_version(literal: &str) -> Option<String> {
    if let Ok(v) = literal.parse::<u64>() {
        return v.checked_add(1).map(|n| n.to_string());
    }
    let v: f64 = literal.parse().ok()?;
    // below 2^53 every integer is exact in an f64
    (v.is_finite() && v >= 0.0 && v.fract() == 0.0 && v < 9_007_199_254_740_991.0)
        .then(|| format!("{}", v as u64 + 1))
}

/// A cursor over JSON text that finds the byte span of every value without building any: the
/// patch needs where a string or a number sits, which a parsed value does not say.
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

type Span = (usize, usize);

/// Deeper than any drawing: a guard against a stack overflow on hostile data.
const MAX_DEPTH: usize = 64;

impl<'a> Cursor<'a> {
    fn at(json: &'a str, i: usize) -> Self {
        Cursor {
            b: json.as_bytes(),
            i,
        }
    }

    fn ws(&mut self) {
        while self.b.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), ()> {
        self.ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            Ok(())
        } else {
            Err(())
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.b.get(self.i).copied()
    }

    /// The span of the string literal at the cursor, quotes included.
    fn string(&mut self) -> Result<Span, ()> {
        self.eat(b'"')?;
        let start = self.i - 1;
        while let Some(&c) = self.b.get(self.i) {
            self.i += 1;
            match c {
                b'\\' => self.i += 1,
                b'"' => return Ok((start, self.i)),
                _ => {}
            }
        }
        Err(())
    }

    /// The span of any value at the cursor.
    fn value(&mut self, depth: usize) -> Result<Span, ()> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let start = {
            self.ws();
            self.i
        };
        match self.peek().ok_or(())? {
            b'"' => {
                self.string()?;
            }
            b'{' => {
                self.members(depth + 1)?;
            }
            b'[' => {
                self.items(depth + 1)?;
            }
            _ => {
                while self
                    .b
                    .get(self.i)
                    .is_some_and(|c| !c.is_ascii_whitespace() && !b",]}".contains(c))
                {
                    self.i += 1;
                }
                if self.i == start {
                    return Err(());
                }
            }
        }
        Ok((start, self.i))
    }

    fn members(&mut self, depth: usize) -> Result<Vec<(String, Span)>, ()> {
        self.eat(b'{')?;
        let mut out = Vec::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(out);
        }
        loop {
            let (a, b) = self.string()?;
            // the decoded name (`"li\u006ek"` is `link`), the span stays the value's own
            let key: String = std::str::from_utf8(&self.b[a..b])
                .ok()
                .and_then(|k| serde_json::from_str(k).ok())
                .ok_or(())?;
            self.eat(b':')?;
            out.push((key, self.value(depth)?));
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(out);
                }
                _ => return Err(()),
            }
        }
    }

    fn items(&mut self, depth: usize) -> Result<Vec<Span>, ()> {
        self.eat(b'[')?;
        let mut out = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(out);
        }
        loop {
            out.push(self.value(depth)?);
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(out);
                }
                _ => return Err(()),
            }
        }
    }

    /// The members of the object at the cursor: each key (as written) and the span of its value.
    fn object(&mut self) -> Result<Vec<(String, Span)>, ()> {
        self.members(0)
    }

    /// The spans of the items of the array at the cursor.
    fn array(&mut self) -> Result<Vec<Span>, ()> {
        self.items(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_new(t: &str) -> Rewrite {
        let changed = t.matches("[[Old]]").count();
        Rewrite {
            text: t.replace("[[Old]]", "[[New]]"),
            changed,
            skipped: 0,
        }
    }

    #[test]
    fn the_cursor_finds_spans_through_nesting_escapes_and_literals() {
        let json = r#"{"a": [1, {"k": "x\"y]"}, null], "link" : "[[Old]]", "n":-1.5e3, "t":true}"#;
        let members = Cursor::at(json, 0).object().unwrap();
        let keys: Vec<&str> = members.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a", "link", "n", "t"]);
        let span = |k: &str| {
            let (a, b) = members.iter().find(|(n, _)| n == k).unwrap().1;
            &json[a..b]
        };
        assert_eq!(span("link"), r#""[[Old]]""#);
        assert_eq!(span("n"), "-1.5e3");
        assert_eq!(span("t"), "true");
        assert!(span("a").starts_with('[') && span("a").ends_with(']'));
        for bad in ["{", r#"{"a" 1}"#, r#"{"a":}"#, r#"{"a":[1,}"#, r#"{"a":"x"#] {
            assert!(Cursor::at(bad, 0).object().is_err(), "{bad}");
        }
    }

    #[test]
    fn only_the_link_literal_and_the_version_change_and_escapes_stay_right() {
        let json = r#"{"elements":[{"id":"a","version":9,"link":"[[Old]]","note":"[[Old]]"},{"id":"b","version":2,"isDeleted":true,"link":"[[Old]]"},{"id":"c","link":"[[Old]]"}],"files":{}}"#;
        let p = patch_elements(json, &to_new).unwrap().unwrap();
        assert_eq!(
            p.json,
            r#"{"elements":[{"id":"a","version":10,"link":"[[New]]","note":"[[Old]]"},{"id":"b","version":2,"isDeleted":true,"link":"[[Old]]"},{"id":"c","link":"[[New]]"}],"files":{}}"#,
            "an element with no version is not given one, a deleted one and other keys are left"
        );
        assert_eq!(
            p.counts,
            Counts {
                changed: 2,
                skipped: 0
            }
        );
        // a replacement that needs JSON escaping is escaped
        let quote = |t: &str| Rewrite {
            text: t.replace("[[Old]]", "[[Say \"hi\" \\ here]]"),
            changed: 1,
            skipped: 0,
        };
        let p = patch_elements(r#"{"elements":[{"link":"[[Old]]"}]}"#, &quote)
            .unwrap()
            .unwrap();
        assert_eq!(
            p.json,
            r#"{"elements":[{"link":"[[Say \"hi\" \\ here]]"}]}"#
        );
        let v: serde_json::Value = serde_json::from_str(&p.json).unwrap();
        assert_eq!(v["elements"][0]["link"], "[[Say \"hi\" \\ here]]");
        // nothing to change: no output
        assert!(
            patch_elements(r#"{"elements":[{"link":"[[Other]]"}]}"#, &to_new)
                .unwrap()
                .is_none()
        );
        assert!(patch_elements("{ nope", &to_new).is_err());
    }

    #[test]
    fn a_version_that_cannot_move_on_refuses_the_drawing_and_other_spellings_move_on() {
        let one = |v: &str| format!(r#"{{"elements":[{{"version":{v},"link":"[[Old]]"}}]}}"#);
        for (v, want) in [("3", "4"), ("3.0", "4"), ("3e0", "4"), ("0", "1")] {
            let p = patch_elements(&one(v), &to_new).unwrap().unwrap();
            assert!(
                p.json.contains(&format!(r#""version":{want},"#)),
                "{v}: {}",
                p.json
            );
        }
        for v in ["18446744073709551615", "2.5", "-1", "1e400"] {
            assert!(patch_elements(&one(v), &to_new).is_err(), "{v}");
        }
    }

    #[test]
    fn member_names_are_matched_decoded() {
        let json = r#"{"el\u0065ments":[{"id":"a","ver\u0073ion":2,"li\u006ek":"[[Old]]"}]}"#;
        let p = patch_elements(json, &to_new).unwrap().unwrap();
        assert_eq!(
            p.json,
            r#"{"el\u0065ments":[{"id":"a","ver\u0073ion":3,"li\u006ek":"[[New]]"}]}"#
        );
    }

    #[test]
    fn a_text_element_counts_once_whichever_of_its_copies_holds_the_link() {
        let only_original =
            r#"{"elements":[{"type":"text","version":1,"text":"x","originalText":"[[Old]]"}]}"#;
        let p = patch_elements(only_original, &to_new).unwrap().unwrap();
        assert_eq!(p.counts.changed, 1);
        assert!(
            p.json.contains(r#""originalText":"[[New]]""#) && p.json.contains(r#""version":2"#)
        );
        let all_three = r#"{"elements":[{"type":"text","version":1,"text":"[[Old]]","originalText":"[[Old]]","rawText":"[[Old]]"}]}"#;
        let p = patch_elements(all_three, &to_new).unwrap().unwrap();
        assert_eq!(p.counts.changed, 1);
        assert_eq!(p.json.matches("[[New]]").count(), 3);
    }
}
