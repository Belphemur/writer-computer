//! The gateway command grammar (SPECs/server-mode-spec.md §6.5): a message starting with `!` or
//! `/` is a command; arguments are whitespace-separated with quoted names (`!new "Q4 Review"`).
//! The texts show the `!` form: some Matrix clients keep `/` for themselves and never send it.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    New {
        project: Option<String>,
        agent: Option<String>,
    },
    Chats,
    Open {
        id: String,
    },
    Project {
        name: Option<String>,
    },
    Agent {
        id: Option<String>,
    },
    Model {
        id: Option<String>,
    },
    /// Show or set the host's `agent.permission-mode`.
    Mode {
        name: Option<String>,
    },
    Stop,
    Take,
    Archive,
    Help,
    Pair {
        code: String,
    },
    Unknown {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Not a command: user text.
    NotCommand,
    /// A command, or a one-line usage error.
    Command(Result<Command, String>),
}

fn usage(text: &str) -> Result<Command, String> {
    Err(format!("usage: {text}"))
}

/// The curly double quotes phone keyboards type for `"`.
fn is_curly_double(c: char) -> bool {
    matches!(c, '“' | '”' | '„' | '‟')
}

/// Split arguments on whitespace, honouring `"..."` and `'...'` with backslash escapes inside
/// double quotes, and their curly forms (`“...”`, `‘...’`). A curly single quote only opens an
/// argument at its start, so `Anna’s` is one word. A quoted empty string counts as an argument.
fn args(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_arg {
                    out.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            c if c == '"' || is_curly_double(c) => {
                in_arg = true;
                let curly = c != '"';
                loop {
                    match chars.next() {
                        None => return Err("unclosed quote".into()),
                        Some('"') => break,
                        Some(end) if curly && is_curly_double(end) => break,
                        Some('\\') => match chars.next() {
                            Some('"') => cur.push('"'),
                            Some('\\') => cur.push('\\'),
                            Some(other) => {
                                cur.push('\\');
                                cur.push(other);
                            }
                            None => return Err("unclosed quote".into()),
                        },
                        Some(other) => cur.push(other),
                    }
                }
            }
            '\'' => {
                in_arg = true;
                loop {
                    match chars.next() {
                        None => return Err("unclosed quote".into()),
                        Some('\'') => break,
                        Some(other) => cur.push(other),
                    }
                }
            }
            '‘' | '’' if !in_arg => {
                in_arg = true;
                loop {
                    match chars.next() {
                        None => return Err("unclosed quote".into()),
                        // an apostrophe inside the name does not end it
                        Some('‘' | '’' | '\'')
                            if chars.peek().is_none_or(|next| next.is_whitespace()) =>
                        {
                            break
                        }
                        Some(other) => cur.push(other),
                    }
                }
            }
            c => {
                in_arg = true;
                cur.push(c);
            }
        }
    }
    if in_arg {
        out.push(cur);
    }
    Ok(out)
}

/// Parse one user message. A non-command text is returned as [`Parsed::NotCommand`]. `/x`, `//x`
/// (what classic Element Android sends for an escaped `/x`) and `!x` are the same command; `!`
/// counts only before a known name, so `!important note` stays user text.
pub fn parse(body: &str) -> Parsed {
    let body = body.trim_start();
    let (rest, bang) = if let Some(rest) = body.strip_prefix('!') {
        (rest, true)
    } else if let Some(rest) = body.strip_prefix("//").or_else(|| body.strip_prefix('/')) {
        (rest, false)
    } else {
        return Parsed::NotCommand;
    };
    // the command name ends at whitespace; `/` alone is unknown
    let (name, tail) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let name = name.to_ascii_lowercase();
    // an unknown name is settled before its text is read as arguments
    if command(&name, &[]).is_none() {
        return if bang {
            Parsed::NotCommand
        } else {
            Parsed::Command(Ok(Command::Unknown { name }))
        };
    }
    let parsed =
        args(tail).and_then(|a| command(&name, &a).unwrap_or(Ok(Command::Unknown { name })));
    Parsed::Command(parsed)
}

/// The command `name` with its arguments, or its usage line; `None` for an unknown name.
fn command(name: &str, a: &[String]) -> Option<Result<Command, String>> {
    Some(match name {
        "new" => match a.len() {
            0 => Ok(Command::New {
                project: None,
                agent: None,
            }),
            1 => Ok(Command::New {
                project: Some(a[0].clone()),
                agent: None,
            }),
            2 => Ok(Command::New {
                project: Some(a[0].clone()),
                agent: Some(a[1].clone()),
            }),
            _ => usage("!new [project] [agent]"),
        },
        "chats" => {
            if a.is_empty() {
                Ok(Command::Chats)
            } else {
                usage("!chats")
            }
        }
        "open" => match a {
            [id] => Ok(Command::Open { id: id.clone() }),
            _ => usage("!open <id>"),
        },
        "project" => match a.len() {
            0 => Ok(Command::Project { name: None }),
            1 => Ok(Command::Project {
                name: Some(a[0].clone()),
            }),
            _ => usage("!project [name]"),
        },
        "agent" => match a.len() {
            0 => Ok(Command::Agent { id: None }),
            1 => Ok(Command::Agent {
                id: Some(a[0].clone()),
            }),
            _ => usage("!agent [id]"),
        },
        "model" => match a.len() {
            0 => Ok(Command::Model { id: None }),
            1 => Ok(Command::Model {
                id: Some(a[0].clone()),
            }),
            _ => usage("!model [id]"),
        },
        "mode" => match a.len() {
            0 => Ok(Command::Mode { name: None }),
            1 => Ok(Command::Mode {
                name: Some(a[0].clone()),
            }),
            _ => usage("!mode [name]"),
        },
        "stop" => {
            if a.is_empty() {
                Ok(Command::Stop)
            } else {
                usage("!stop")
            }
        }
        "take" => {
            if a.is_empty() {
                Ok(Command::Take)
            } else {
                usage("!take")
            }
        }
        "archive" => {
            if a.is_empty() {
                Ok(Command::Archive)
            } else {
                usage("!archive")
            }
        }
        "help" => {
            if a.is_empty() {
                Ok(Command::Help)
            } else {
                usage("!help")
            }
        }
        "pair" => match a {
            [code] => Ok(Command::Pair {
                code: code.to_ascii_uppercase(),
            }),
            _ => usage("!pair <code>"),
        },
        _ => return None,
    })
}

/// The `/help` text of a room kind: only the commands that room accepts.
pub fn help_text(control_room: bool) -> String {
    if control_room {
        [
            "Commands:",
            "!new [project] [agent] — start a new chat room",
            "!chats — list chats",
            "!open <id> — open a chat room",
            "!project [name] — list or set the default project",
            "!agent [id] — list or set the default agent",
            "!model [id] — list or set the default model",
            "!mode [name] — show or set when the agent asks first",
            "!help — this list",
        ]
        .join("\n")
    } else {
        [
            "Commands:",
            "!model [id] — show or set this chat's model",
            "!stop — stop the running turn",
            "!take — take this chat over from its owner device",
            "!archive — archive this chat and close the room",
            "!help — this list",
        ]
        .join("\n")
    }
}

/// What a user reads right after pairing in their new control room (SPEC §6.4). Fixed text: it
/// names no vault, path, chat or note.
pub fn welcome_text() -> String {
    format!(
        "Welcome to Writer. Commands work once your device is verified.\n\n{}",
        help_text(true)
    )
}

/// How a user with no control room gets one.
pub const NO_CONTROL_ROOM: &str = "Invite the bot to a new direct chat.";

/// The `/help` text of a room that is bound to nothing (SPEC §6.5): the control room's list, and
/// where it works.
pub fn unbound_help_text(has_control_room: bool) -> String {
    let mut text = format!(
        "{}\n\nCommands work in the control room, your direct chat with the bot.",
        help_text(true)
    );
    if !has_control_room {
        text.push(' ');
        text.push_str(NO_CONTROL_ROOM);
    }
    text
}

/// Parsed answers to one question card (SPEC §6.7): option numbers (`1 2` for multi-select) on
/// a single question, or `<question><letter>` (`1a 2b`) when there are several questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerError {
    Syntax,
    OutOfRange,
    NotAnOption,
}

/// Parse the user's answer text against `questions`, returning one `(question index, chosen option
/// indices)` per answered question. A token is either:
/// - digits: with one question, the 1-based option number (a multi-select answer repeats them);
/// - `<q><letter>`: with several questions, the question number (1-based) and option letter
///   (a=1, b=2, …).
pub fn parse_answers(
    questions: &[crate::agent::events::Question],
    text: &str,
) -> Result<Vec<(usize, Vec<usize>)>, AnswerError> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(AnswerError::Syntax);
    }
    let mut picks: Vec<(usize, Vec<usize>)> = Vec::new();
    if questions.len() == 1 {
        for tok in &tokens {
            let digits: String = tok.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() {
                return Err(AnswerError::Syntax);
            }
            let rest: String = tok[digits.len()..].to_string();
            let q = &questions[0];
            if !rest.is_empty() {
                return Err(AnswerError::Syntax);
            }
            let n: usize = digits.parse().map_err(|_| AnswerError::Syntax)?;
            if n == 0 || n > q.options.len() {
                return Err(AnswerError::OutOfRange);
            }
            let pick = &mut picks;
            match pick.iter_mut().find(|(qi, _)| *qi == 0).map(|(_, v)| v) {
                Some(v) => {
                    if !q.multi_select {
                        return Err(AnswerError::NotAnOption);
                    }
                    if v.contains(&(n - 1)) {
                        return Err(AnswerError::NotAnOption);
                    }
                    v.push(n - 1);
                }
                None => picks.push((0, vec![n - 1])),
            }
        }
    } else {
        for tok in &tokens {
            let digits: String = tok.chars().take_while(char::is_ascii_digit).collect();
            let letters: String = tok[digits.len()..].to_string();
            if digits.is_empty()
                || letters.len() != 1
                || !letters.chars().all(|c| c.is_ascii_alphabetic())
            {
                return Err(AnswerError::Syntax);
            }
            let qn: usize = digits.parse().map_err(|_| AnswerError::Syntax)?;
            if qn == 0 || qn > questions.len() {
                return Err(AnswerError::OutOfRange);
            }
            let q = &questions[qn - 1];
            let letter = letters.chars().next().unwrap().to_ascii_lowercase();
            let on = (letter as u8 - b'a') as usize + 1;
            if on == 0 || on > q.options.len() {
                return Err(AnswerError::OutOfRange);
            }
            match picks.iter_mut().find(|(qi, _)| *qi == qn - 1) {
                Some((_, v)) => {
                    if !q.multi_select || v.contains(&(on - 1)) {
                        return Err(AnswerError::NotAnOption);
                    }
                    v.push(on - 1);
                }
                None => picks.push((qn - 1, vec![on - 1])),
            }
        }
        // each question must be answered once
        if picks.len() != questions.len() {
            return Err(AnswerError::Syntax);
        }
        picks.sort_by_key(|(qi, _)| *qi);
    }
    Ok(picks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::events::{Question, QuestionOption};

    fn q(multi: bool, options: &[&str]) -> Question {
        Question {
            question: "Which?".into(),
            header: "Pick".into(),
            multi_select: multi,
            options: options
                .iter()
                .map(|o| QuestionOption {
                    label: (*o).into(),
                    description: String::new(),
                    preview: None,
                })
                .collect(),
        }
    }

    #[test]
    fn plain_text_is_not_a_command() {
        assert_eq!(parse("hello /new"), Parsed::NotCommand);
        assert_eq!(parse("!"), Parsed::NotCommand);
        assert_eq!(parse("!important note"), Parsed::NotCommand);
        assert_eq!(parse("!note \"half open"), Parsed::NotCommand);
    }

    #[test]
    fn the_bang_the_double_slash_and_a_leading_space_are_the_same_command() {
        for (alias, command) in [
            ("!new \"Q4 Review\"", "/new \"Q4 Review\""),
            ("//new Demo", "/new Demo"),
            (" /new", "/new"),
            ("\n!stop", "/stop"),
            ("!PAIR abcd2345", "/pair abcd2345"),
            ("!open", "/open"),
        ] {
            assert_eq!(parse(alias), parse(command), "{alias}");
            assert!(matches!(parse(alias), Parsed::Command(_)), "{alias}");
        }
        // an unknown name is not read for arguments
        assert_eq!(
            parse("/notes/a.md doesn't fit"),
            Parsed::Command(Ok(Command::Unknown {
                name: "notes/a.md".into()
            }))
        );
    }

    #[test]
    fn phone_quotes_group_a_name_and_an_apostrophe_stays_in_its_word() {
        let new = |project: &str| {
            Parsed::Command(Ok(Command::New {
                project: Some(project.into()),
                agent: None,
            }))
        };
        assert_eq!(parse("/new “Q4 Review”"), new("Q4 Review"));
        assert_eq!(parse("/new „Q4 Review“"), new("Q4 Review"));
        assert_eq!(parse("/new ‘Q4 Review’"), new("Q4 Review"));
        assert_eq!(parse("/new ‘Anna’s notes’"), new("Anna’s notes"));
        assert_eq!(parse("/new Anna’s"), new("Anna’s"));
        assert_eq!(
            parse("/new “Q4"),
            Parsed::Command(Err("unclosed quote".into()))
        );
    }

    #[test]
    fn parses_every_command_and_quoted_arguments() {
        assert_eq!(
            parse("/new \"Q4 Review\" opencode"),
            Parsed::Command(Ok(Command::New {
                project: Some("Q4 Review".into()),
                agent: Some("opencode".into())
            }))
        );
        assert_eq!(
            parse("/new"),
            Parsed::Command(Ok(Command::New {
                project: None,
                agent: None
            }))
        );
        assert_eq!(parse("/chats"), Parsed::Command(Ok(Command::Chats)));
        assert_eq!(
            parse("/open 5328964b"),
            Parsed::Command(Ok(Command::Open {
                id: "5328964b".into()
            }))
        );
        assert_eq!(
            parse("/project"),
            Parsed::Command(Ok(Command::Project { name: None }))
        );
        assert_eq!(
            parse("/project Demo"),
            Parsed::Command(Ok(Command::Project {
                name: Some("Demo".into())
            }))
        );
        assert_eq!(
            parse("/agent"),
            Parsed::Command(Ok(Command::Agent { id: None }))
        );
        assert_eq!(
            parse("/agent opencode"),
            Parsed::Command(Ok(Command::Agent {
                id: Some("opencode".into())
            }))
        );
        assert_eq!(
            parse("/model default"),
            Parsed::Command(Ok(Command::Model {
                id: Some("default".into())
            }))
        );
        assert_eq!(
            parse("/mode"),
            Parsed::Command(Ok(Command::Mode { name: None }))
        );
        assert_eq!(
            parse("/mode acceptEdits"),
            Parsed::Command(Ok(Command::Mode {
                name: Some("acceptEdits".into())
            }))
        );
        assert_eq!(parse("/stop"), Parsed::Command(Ok(Command::Stop)));
        assert_eq!(parse("/take"), Parsed::Command(Ok(Command::Take)));
        assert_eq!(parse("/archive"), Parsed::Command(Ok(Command::Archive)));
        assert_eq!(parse("/help"), Parsed::Command(Ok(Command::Help)));
        assert_eq!(
            parse("/pair abcd2345"),
            Parsed::Command(Ok(Command::Pair {
                code: "ABCD2345".into()
            }))
        );
        assert_eq!(
            parse("/what"),
            Parsed::Command(Ok(Command::Unknown {
                name: "what".into()
            }))
        );
    }

    #[test]
    fn command_names_are_case_insensitive_and_bad_args_are_one_line_errors() {
        assert_eq!(parse("/STOP"), Parsed::Command(Ok(Command::Stop)));
        assert_eq!(
            parse("/open"),
            Parsed::Command(Err("usage: !open <id>".into()))
        );
        assert_eq!(
            parse("/new a b c"),
            Parsed::Command(Err("usage: !new [project] [agent]".into()))
        );
        assert_eq!(
            parse("/new \"unclosed"),
            Parsed::Command(Err("unclosed quote".into()))
        );
        assert_eq!(
            parse("/stop now"),
            Parsed::Command(Err("usage: !stop".into()))
        );
    }

    #[test]
    fn help_lists_only_the_commands_of_that_room() {
        let control = help_text(true);
        let chat = help_text(false);
        assert!(control.contains("!new"));
        assert!(control.contains("!chats"));
        assert!(!control.contains("!archive"));
        assert!(chat.contains("!archive"));
        assert!(chat.contains("!model"));
        assert!(!chat.contains("!new"));
    }

    #[test]
    fn answers_parse_numbers_and_multi_select_tokens() {
        let single = vec![q(false, &["One", "Two"])];
        assert_eq!(parse_answers(&single, "1"), Ok(vec![(0, vec![0])]));
        assert_eq!(parse_answers(&single, "2"), Ok(vec![(0, vec![1])]));
        assert_eq!(parse_answers(&single, "3"), Err(AnswerError::OutOfRange));
        assert_eq!(parse_answers(&single, "1b"), Err(AnswerError::Syntax));
        assert_eq!(parse_answers(&single, "2z"), Err(AnswerError::Syntax));
        assert_eq!(
            parse_answers(&single, "free text"),
            Err(AnswerError::Syntax)
        );
        assert_eq!(parse_answers(&single, "1 2"), Err(AnswerError::NotAnOption));

        let multi = vec![q(true, &["A", "B", "C"])];
        assert_eq!(parse_answers(&multi, "1b"), Err(AnswerError::Syntax));
        assert_eq!(parse_answers(&multi, "1a 2b"), Err(AnswerError::Syntax));
        assert_eq!(parse_answers(&multi, "1 2"), Ok(vec![(0, vec![0, 1])]));
        assert_eq!(parse_answers(&multi, "1 3"), Ok(vec![(0, vec![0, 2])]));
        assert_eq!(parse_answers(&multi, "1 1"), Err(AnswerError::NotAnOption));

        let two = vec![q(false, &["A", "B"]), q(true, &["C", "D"])];
        assert_eq!(
            parse_answers(&two, "1a 2b"),
            Ok(vec![(0, vec![0]), (1, vec![1])])
        );
        assert_eq!(parse_answers(&two, "1"), Err(AnswerError::Syntax));
        assert_eq!(parse_answers(&two, "1c 2a"), Err(AnswerError::OutOfRange));
    }
}
