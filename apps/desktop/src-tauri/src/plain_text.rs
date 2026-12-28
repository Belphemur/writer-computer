//! The plain text of what a program writes for a terminal: the one reader of escape sequences
//! (the server feature's sign-in terminal, and the last line of a failed agent installer).
//! Tauri-free.

/// Where [`PlainText`] is in an escape sequence.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum At {
    #[default]
    Text,
    /// After ESC.
    Escape,
    /// After ESC and an intermediate byte (`ESC ( B`): one more character.
    Charset,
    /// After `ESC [`, up to its final letter.
    Control,
    /// In a title, link or other string, up to BEL or `ESC \`. A line end closes it too, so one
    /// that is never closed hides no more than its line.
    String,
}

/// Marks for a move of the cursor in the text of [`PlainText`]: what follows one may not follow
/// what is before it. The output's own control characters never pass, so a mark is always ours.
/// To the right: a space on the screen.
pub(crate) const RIGHT: char = '\u{1}';
/// One back: nothing on the screen.
pub(crate) const BACK: char = '\u{2}';
/// Anywhere else: a new line on the screen.
pub(crate) const MOVED: char = '\u{3}';

/// The character a mark is shown as, or `c` itself.
pub(crate) fn shown(c: char) -> Option<char> {
    match c {
        RIGHT => Some(' '),
        MOVED => Some('\n'),
        BACK => None,
        c => Some(c),
    }
}

/// The whole of `text` as it is shown.
pub(crate) fn plain(text: &str) -> String {
    let marked = PlainText::default().push(text);
    marked.chars().filter_map(shown).collect()
}

/// Characters that change how text reads without showing: zero-width spaces and joiners, the
/// left-to-right and right-to-left marks, the embeddings and overrides, the isolates and the byte
/// order mark. Text a person decides on must read as it is written (a bidi override can make one
/// address look like another): a program's output here, an agent's words on a card.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Turns terminal output into plain text, in pieces of any size: escape sequences, control and
/// invisible characters ([`is_invisible`]) go, a move of the cursor and a lone carriage return
/// leave a mark ([`shown`]).
#[derive(Default)]
pub(crate) struct PlainText {
    at: At,
    /// A `\r` waits for what follows: `\r\n` is one line end.
    returned: bool,
}

impl PlainText {
    pub(crate) fn push(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            self.step(c, &mut out);
        }
        out
    }

    fn step(&mut self, c: char, out: &mut String) {
        match (self.at, c) {
            (_, '\u{1b}') => self.at = At::Escape,
            (At::Escape, '[') => self.at = At::Control,
            (At::Escape, ']' | 'P' | 'X' | '^' | '_') => self.at = At::String,
            (At::Escape, ' '..='/') => self.at = At::Charset,
            (At::Escape, '8' | 'D' | 'E' | 'M') => {
                self.at = At::Text;
                self.mark(MOVED, out);
            }
            (At::Escape | At::Charset, '\u{20}'..='\u{7e}') => self.at = At::Text,
            (At::Control, '\u{20}'..='\u{3f}') => {}
            (At::Control, '\u{40}'..='\u{7e}') => {
                self.at = At::Text;
                match c {
                    'C' | 'I' | 'a' => self.mark(RIGHT, out),
                    'A' | 'B' | 'D' | 'E' | 'F' | 'G' | 'H' | 'Z' | '`' | 'd' | 'e' | 'f' | 'u' => {
                        self.mark(MOVED, out)
                    }
                    _ => {}
                }
            }
            (At::String, '\u{7}') => self.at = At::Text,
            (At::String, c) if c != '\n' && c != '\r' => {}
            // text, or a sequence cut short by a character that cannot be in it
            (_, c) => {
                self.at = At::Text;
                self.put(c, out);
            }
        }
    }

    fn put(&mut self, c: char, out: &mut String) {
        if c == '\r' {
            self.returned = true;
            return;
        }
        if std::mem::take(&mut self.returned) && c != '\n' {
            out.push(MOVED);
        }
        match c {
            '\u{8}' => out.push(BACK),
            '\u{b}' | '\u{c}' => out.push(MOVED),
            '\n' | '\t' => out.push(c),
            c if !c.is_control() && !is_invisible(c) => out.push(c),
            _ => {}
        }
    }

    fn mark(&mut self, mark: char, out: &mut String) {
        if std::mem::take(&mut self.returned) {
            out.push(MOVED);
        }
        out.push(mark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_are_removed_and_moves_separate_words() {
        for (given, want) in [
            ("\u{1b}[1;32mbold\u{1b}[0m text", "bold text"),
            ("two\u{1b}[1Cwords", "two words"),
            ("one\u{1b}[2;1Htwo", "one\ntwo"),
            ("a\r\nb\rc", "a\nb\nc"),
            ("a\r\r\nb", "a\nb"),
            ("\u{1b}(Bplain", "plain"),
            ("\u{1b}7saved\u{1b}8", "saved\n"),
            ("\u{1}\u{2}own\u{3}", "own"),
            ("\u{1b}]0;title\u{7}shown", "shown"),
            (
                "\u{1b}]8;;https://x.test\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("\u{1b}]never closed\nnext", "\nnext"),
            ("\u{1b}[?25l\u{1b}[2Kline\u{8}", "line"),
            ("caf\u{e9}\ttab", "caf\u{e9}\ttab"),
            // a right-to-left override and a zero-width joiner: the line reads as it is written
            ("run \u{202e}moc.evil\u{200d} now", "run moc.evil now"),
        ] {
            assert_eq!(plain(given), want, "{given:?}");
        }
    }

    #[test]
    fn a_sequence_split_anywhere_reads_the_same() {
        let text = "a\u{1b}[31mred\u{1b}[0m \u{1b}]8;;u\u{1b}\\l\u{1b}]8;;\u{1b}\\\r\nz";
        for (at, _) in text.char_indices() {
            let mut split = PlainText::default();
            let got = [split.push(&text[..at]), split.push(&text[at..])].concat();
            let got: String = got.chars().filter_map(shown).collect();
            assert_eq!(got, plain(text), "split at {at}");
        }
    }
}
