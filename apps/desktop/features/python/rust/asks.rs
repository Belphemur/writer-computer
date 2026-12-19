//! What a request for secrets (`ask_user_for_secret`) asks, parsed and checked once, for both
//! halves of the call: the `writer` process before it asks the app, and the app before it opens a
//! card (ADR 2026-12-02, addendum of 2026-12-03; ADR 2026-12-13 dated note on an explicit update
//! request). One card asks for up to [`MAX_PER_CARD`] secrets, given as a JSON list `secrets` or,
//! for one, as `name` + `reason` (+ `hint`). The reason and hint are the agent's words, read by
//! the user: they reach the card as plain text. `update` marks a secret the agent asks to replace
//! (one it is already granted in this chat's project): per item in `secrets` (`"update": true`),
//! or the flag on the call for the one-secret form and as the default for items that do not say.

use serde::Deserialize;

/// The most secrets one card asks for: a card must not become a flood.
pub const MAX_PER_CARD: usize = 5;

/// Longest reason and hint a card shows.
const MAX_REASON: usize = 400;
const MAX_HINT: usize = 200;

/// One secret a card asks for, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub name: String,
    pub reason: String,
    pub hint: Option<String>,
    /// The agent asks to replace the value of a secret it is already granted in this chat's
    /// project, instead of adding one.
    pub update: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    name: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    hint: Option<String>,
    /// Per-item intent; `None` takes the call's `update` flag.
    #[serde(default)]
    update: Option<bool>,
}

/// Characters that change how text reads without showing: zero-width spaces and joiners, the
/// left-to-right and right-to-left marks, the embeddings and overrides, the isolates and the byte
/// order mark. An agent's words on a card must read as they are written (a bidi override can make
/// one address look like another).
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn plain(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| (!c.is_control() || *c == '\n') && !is_invisible(*c))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

const SHAPE: &str = "secrets is a JSON list like [{\"name\":\"DD_API_KEY\",\"reason\":\"what the script does with it\"}]";

fn check(item: Item, update: bool) -> Result<Ask, String> {
    let name = item.name.trim().to_string();
    if !crate::secret_consumers::is_env_name(&name) {
        return Err(format!(
            "name is like JIRA_TOKEN: capitals, digits and underscores, starting with a letter (got {:?})",
            plain(&name, 60)
        ));
    }
    let reason = plain(&item.reason, MAX_REASON);
    if reason.is_empty() {
        return Err(format!(
            "reason is required for {name}: one or two sentences the user reads, saying what the script does with it"
        ));
    }
    Ok(Ask {
        name,
        reason,
        hint: item
            .hint
            .map(|h| plain(&h, MAX_HINT))
            .filter(|h| !h.is_empty()),
        update: item.update.unwrap_or(update),
    })
}

/// The asks of a call, from either form. `secrets` (a JSON list) excludes `name`, `reason` and
/// `hint`. The names are valid and appear once; there are one to [`MAX_PER_CARD`]. `update` is
/// the call's flag: the single-secret form takes it, and an item of `secrets` without its own
/// `update` inherits it.
pub fn parse(
    secrets: Option<&str>,
    name: Option<&str>,
    reason: Option<&str>,
    hint: Option<&str>,
    update: bool,
) -> Result<Vec<Ask>, String> {
    let secrets = secrets.map(str::trim).filter(|s| !s.is_empty());
    let items: Vec<Item> = match secrets {
        Some(json) => {
            if name.is_some() || reason.is_some() || hint.is_some() {
                return Err("give secrets, or name and reason, not both".into());
            }
            serde_json::from_str(json).map_err(|_| SHAPE.to_string())?
        }
        None => vec![Item {
            name: name
                .ok_or("name is required (or secrets, a JSON list of name and reason)")?
                .to_string(),
            reason: reason
                .ok_or("reason is required: one or two sentences the user reads")?
                .to_string(),
            hint: hint.map(str::to_string),
            update: Some(update),
        }],
    };
    if items.is_empty() {
        return Err(format!("secrets is empty: {SHAPE}"));
    }
    if items.len() > MAX_PER_CARD {
        return Err(format!(
            "ask for at most {MAX_PER_CARD} secrets in one request ({} given); ask for the rest after the user answers",
            items.len()
        ));
    }
    let asks = items
        .into_iter()
        .map(|item| check(item, update))
        .collect::<Result<Vec<_>, _>>()?;
    for (i, a) in asks.iter().enumerate() {
        if asks[..i].iter().any(|b| b.name == a.name) {
            return Err(format!("{} is named twice", a.name));
        }
    }
    Ok(asks)
}

/// The asks as the one JSON text the `writer` process hands the app (and the app reads back with
/// [`parse`]).
pub fn to_json(asks: &[Ask]) -> String {
    serde_json::Value::Array(
        asks.iter()
            .map(|a| {
                let mut o = serde_json::json!({ "name": a.name, "reason": a.reason });
                if let Some(h) = &a.hint {
                    o["hint"] = serde_json::json!(h);
                }
                if a.update {
                    o["update"] = serde_json::json!(true);
                }
                o
            })
            .collect(),
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(secrets: Option<&str>) -> Result<Vec<Ask>, String> {
        parse(secrets, None, None, None, false)
    }

    #[test]
    fn the_one_secret_form_is_a_list_of_one() {
        let one = parse(
            None,
            Some(" JIRA_TOKEN "),
            Some("to sync"),
            Some("Account"),
            false,
        )
        .unwrap();
        assert_eq!(
            one,
            [Ask {
                name: "JIRA_TOKEN".into(),
                reason: "to sync".into(),
                hint: Some("Account".into()),
                update: false,
            }]
        );
        let list = p(Some(
            r#"[{"name":"JIRA_TOKEN","reason":"to sync","hint":"Account"}]"#,
        ))
        .unwrap();
        assert_eq!(one, list);
    }

    #[test]
    fn several_secrets_keep_their_order_and_a_missing_hint_is_none() {
        let asks = p(Some(
            r#"[{"name":"DD_API_KEY","reason":"a"},{"name":"DD_APP_KEY","reason":"b"}]"#,
        ))
        .unwrap();
        assert_eq!(asks.len(), 2);
        assert_eq!(asks[1].name, "DD_APP_KEY");
        assert!(asks.iter().all(|a| a.hint.is_none()));
    }

    #[test]
    fn six_names_duplicates_bad_names_and_empty_reasons_are_refused_with_a_clear_message() {
        let item = |n: &str| format!(r#"{{"name":"{n}","reason":"r"}}"#);
        let six = (0..6).map(|i| item(&format!("K{i}"))).collect::<Vec<_>>();
        let five = &six[..5];
        assert!(p(Some(&format!("[{}]", five.join(",")))).is_ok());
        let e = p(Some(&format!("[{}]", six.join(",")))).unwrap_err();
        assert!(e.contains("at most 5"), "{e}");
        let e = p(Some(&format!("[{},{}]", item("A_KEY"), item("A_KEY")))).unwrap_err();
        assert!(e.contains("A_KEY is named twice"), "{e}");
        assert!(p(Some(&format!("[{}]", item("jira")))).is_err());
        assert!(p(Some(r#"[{"name":"A_KEY","reason":"  "}]"#)).is_err());
        assert!(p(Some("[]")).unwrap_err().contains("empty"));
        assert!(p(Some("not json")).unwrap_err().contains("JSON list"));
        assert!(p(Some(r#"[{"name":"A_KEY","reason":"r","extra":1}]"#)).is_err());
        assert!(p(None).is_err());
    }

    #[test]
    fn the_two_forms_are_not_mixed() {
        let e = parse(
            Some(r#"[{"name":"A_KEY","reason":"r"}]"#),
            Some("B_KEY"),
            None,
            None,
            false,
        )
        .unwrap_err();
        assert!(e.contains("not both"), "{e}");
    }

    #[test]
    fn the_words_of_a_card_lose_invisible_characters_and_are_capped() {
        let reason = format!(
            "open https://a\u{202E}moc.evil\u{200B}.test\u{0007} now{}",
            "x".repeat(600)
        );
        let a = parse(
            None,
            Some("JIRA_TOKEN"),
            Some(&reason),
            Some("go\u{2066}here\u{FEFF}"),
            false,
        )
        .unwrap()
        .remove(0);
        assert!(a.reason.starts_with("open https://amoc.evil.test now"));
        assert_eq!(a.reason.chars().count(), MAX_REASON);
        assert_eq!(a.hint.as_deref(), Some("gohere"));
    }

    #[test]
    fn the_secrets_json_parses_back_to_the_same_asks() {
        let asks = vec![
            Ask {
                name: "A_KEY".into(),
                reason: "why".into(),
                hint: Some("where".into()),
                update: false,
            },
            Ask {
                name: "B_KEY".into(),
                reason: "because".into(),
                hint: None,
                update: true,
            },
        ];
        let text = r#"[{"name":"A_KEY","reason":"why","hint":"where"},{"name":"B_KEY","reason":"because","update":true}]"#;
        assert_eq!(p(Some(text)).unwrap(), asks);
        // a normal ask writes no update key: the digest of an ordinary ask stays the same
        assert!(!to_json(&asks[..1]).contains("update"));
        assert!(to_json(&asks[1..]).contains("\"update\":true"));
    }

    #[test]
    fn an_update_flag_marks_the_whole_call_and_each_item_can_override_it() {
        // single form: the flag is the ask's
        let one = parse(None, Some("JIRA_TOKEN"), Some("r"), None, true).unwrap();
        assert!(one[0].update);
        // list form: items inherit the flag; an item can say otherwise
        let list =
            r#"[{"name":"A_KEY","reason":"a"},{"name":"B_KEY","reason":"b","update":false}]"#;
        let asks = parse(Some(list), None, None, None, true).unwrap();
        assert_eq!(
            asks.iter().map(|a| a.update).collect::<Vec<_>>(),
            [true, false]
        );
        // no flag: only the item that says update is one
        let mixed =
            r#"[{"name":"A_KEY","reason":"a"},{"name":"B_KEY","reason":"b","update":true}]"#;
        let asks = parse(Some(mixed), None, None, None, false).unwrap();
        assert_eq!(
            asks.iter().map(|a| a.update).collect::<Vec<_>>(),
            [false, true]
        );
    }
}
