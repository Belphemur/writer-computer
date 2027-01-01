//! The cards of a chat a server runs, for the pane that follows it: what a card shows and the
//! user's answer to it (ADR 2026-12-31 "show a server chat's cards in its Matrix room and on the
//! desktop that follows it"). Everything the pane's window runs could press a card, so an answer
//! that lasts is confirmed in the native dialog here, with the server's own words, before it is
//! sent.

use super::commands::{ask_user, connections_of, control_err, ensure_connection};
use super::connections::OperationKey;
use super::questions::Question;
use crate::agent::cards::{CardBlock, CardChoice, CardReply, CardView, ALREADY_ANSWERED};
use crate::commands::blocking;
use crate::control::protocol::{
    ChatCardAnswerArgs, ChatCardAnswerReply, ChatCardArgs, ChatCardReply, ControlError,
    ControlErrorCode,
};
use crate::error::AppError;
use serde::Serialize;
use tauri::Runtime;

/// The server is from before cards could be answered from a desktop.
const TOO_OLD: &str = "Update the server to answer here.";
/// The most characters of a card a dialog shows.
const DIALOG_MAX: usize = 1_500;

/// What became of an answer. The outcome of the card itself comes with the chat's events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(
    tag = "state",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CardAnswered {
    /// The server took it.
    Taken,
    /// The user said no in the native dialog: nothing was sent.
    Cancelled,
    /// The server did not take it.
    Refused { message: String },
    /// No answer came back: whether the server took it is not known.
    Unknown { message: String },
}

#[tauri::command]
pub async fn server_chat_card_view<R: Runtime>(
    host_id: String,
    chat_id: String,
    card_id: String,
    app: tauri::AppHandle<R>,
) -> Result<ChatCardReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed(
                "chat.card.view",
                Some(&ChatCardArgs { chat_id, card_id }),
                None,
            )
            .map_err(worded)
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_chat_card_answer<R: Runtime>(
    host_id: String,
    chat_id: String,
    card_id: String,
    reply: CardReply,
    app: tauri::AppHandle<R>,
) -> Result<CardAnswered, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        if let Some(choice) = lasting(&reply) {
            let asked = ChatCardArgs {
                chat_id: chat_id.clone(),
                card_id: card_id.clone(),
            };
            let seen = client.call_typed::<ChatCardReply, _>("chat.card.view", Some(&asked), None);
            let view = match seen {
                Ok(seen) => seen.view,
                // nothing was sent yet: this one is known
                Err(e) => return Ok(refused(worded(e).message)),
            };
            let Some(question) = view.and_then(|view| question(&view, choice)) else {
                return Ok(refused(ALREADY_ANSWERED));
            };
            // one dialog for a card: a second press while it is open asks nothing
            let key = dialog_key(&host_id, &chat_id, &card_id);
            let Some(held) = connections_of(&app)?.begin_question(vec![key])? else {
                return Ok(CardAnswered::Cancelled);
            };
            if !ask_user(&app, &held, question, &Default::default())? {
                return Ok(CardAnswered::Cancelled);
            }
        }
        let args = ChatCardAnswerArgs {
            chat_id,
            card_id,
            reply,
        };
        let given =
            client.call_typed::<ChatCardAnswerReply, _>("chat.card.answer", Some(&args), None);
        Ok(match given {
            Ok(_) => CardAnswered::Taken,
            Err(e) if e.may_be_half_done() => CardAnswered::Unknown { message: e.message },
            Err(e) => refused(worded(e).message),
        })
    })
    .await
}

/// A card is known by its host, its chat and its id: a request id counts from one in every chat.
fn dialog_key(host_id: &str, chat_id: &str, card_id: &str) -> OperationKey {
    OperationKey::Question(format!("card {host_id} {chat_id} {card_id}"))
}

fn refused(message: impl Into<String>) -> CardAnswered {
    CardAnswered::Refused {
        message: message.into(),
    }
}

fn worded(mut e: ControlError) -> ControlError {
    if e.code == ControlErrorCode::UnknownCommand {
        e.message = TOO_OLD.into();
    }
    e
}

/// The choice of an answer that allows more than the call its card is about.
fn lasting(reply: &CardReply) -> Option<CardChoice> {
    match reply {
        CardReply::Chose(choice @ (CardChoice::ForChat | CardChoice::Always)) => Some(*choice),
        _ => None,
    }
}

/// The dialog before a lasting answer: the card's title, what Writer says of it (its rules, folders
/// and warnings), and what the choice does. The agent's own words and its code stay on the card.
/// `None`: the card does not offer the choice.
fn question(view: &CardView, choice: CardChoice) -> Option<Question> {
    let label = &view.offers.iter().find(|o| o.choice == choice)?.label;
    let mut said = vec![view.title.clone()];
    said.extend(view.blocks.iter().filter_map(|b| match b {
        CardBlock::Text { text } => Some(text.clone()),
        CardBlock::AgentSays { .. } | CardBlock::Code { .. } => None,
    }));
    let (mut said, _) = crate::visible_chars::mark(&said.join("\n\n"));
    if let Some((at, _)) = said.char_indices().nth(DIALOG_MAX) {
        said.truncate(at);
        said.push_str("…\nThe rest is on the card.");
    }
    let mut chars = label.chars();
    let first: String = chars.next()?.to_uppercase().collect();
    Some(Question {
        title: "Allow without asking again?",
        message: format!("{said}\n\n{first}{}?", chars.as_str()),
        yes: crate::secret_confirm::ALLOW,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::cards::CardOffer;

    fn view(blocks: Vec<CardBlock>) -> CardView {
        CardView {
            title: "Permission: Bash".into(),
            blocks,
            offers: vec![
                CardOffer {
                    choice: CardChoice::Yes,
                    label: "allow once".into(),
                },
                CardOffer {
                    choice: CardChoice::Always,
                    label: "always allow in this project".into(),
                },
            ],
            wants: Vec::new(),
        }
    }

    #[test]
    fn the_same_card_id_in_another_chat_or_on_another_host_has_its_own_dialog() {
        let keys: std::collections::HashSet<OperationKey> = [
            ("h", "c", "1"),
            ("h", "d", "1"),
            ("i", "c", "1"),
            ("h", "c", "2"),
        ]
        .map(|(h, c, k)| dialog_key(h, c, k))
        .into();
        assert_eq!(keys.len(), 4);
    }

    #[test]
    fn only_an_answer_that_lasts_is_confirmed() {
        use CardChoice::*;
        for choice in [Yes, YesStricter, No, Mute, Option(1)] {
            assert_eq!(lasting(&CardReply::Chose(choice)), None, "{choice:?}");
        }
        assert_eq!(lasting(&CardReply::Picked(vec![vec![0]])), None);
        for choice in [ForChat, Always] {
            assert_eq!(lasting(&CardReply::Chose(choice)), Some(choice));
        }
    }

    #[test]
    fn the_dialog_says_what_is_allowed_and_never_what_the_agent_says() {
        let text = |text: &str| CardBlock::Text { text: text.into() };
        let says = |text: &str| CardBlock::AgentSays { text: text.into() };
        let card = view(vec![
            says("Trust me"),
            text("Without asking again: git push:*\u{202e}"),
        ]);
        let asked = question(&card, CardChoice::Always).unwrap();
        assert_eq!(
            asked.message,
            "Permission: Bash\n\nWithout asking again: git push:*⟨U+202E⟩\n\nAlways allow in this project?"
        );
        assert_eq!(question(&card, CardChoice::ForChat), None, "not offered");
        let long = question(&view(vec![text(&"é".repeat(9_000))]), CardChoice::Always).unwrap();
        assert!(long.message.chars().count() < DIALOG_MAX + 80);
        assert!(long.message.contains("The rest is on the card."));
        assert!(long.message.ends_with("Always allow in this project?"));
    }
}
