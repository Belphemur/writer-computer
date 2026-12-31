//! A review as a card anyone can show (ADR 2026-12-30): what the pane's card says
//! (`web/components/skill-cards.tsx`), as plain text blocks for a Matrix room or a desktop that
//! follows a server's chat, and the answer given there. The answers to the agent's
//! `agent.card-view` and `agent.card-answer` points. Tauri-free.

use super::core::{self, ReviewAnswer};
use super::review::{FileChange, Preview, ReviewError, ReviewFile, Reviews};
use super::secrets::AgentSecrets;
use super::trust::CardReason;
use crate::agent::api::{CardAnswerAsk, CardLook, CardQuery};
use crate::agent::cards::{
    code, folder_lines, writable, CardBlock, CardChoice, CardEnd, CardOffer, CardView,
    ALREADY_ANSWERED, READ_ONLY_LABEL,
};
use crate::agent::session::AgentSessions;
use crate::secret_confirm::AnsweredByUser;
use crate::text_diff::DiffRowKind;
use std::time::Instant;

fn text(text: impl Into<String>) -> CardBlock {
    CardBlock::Text { text: text.into() }
}

/// Seconds as the card says them: whole minutes as minutes.
fn duration(secs: u32) -> String {
    if secs >= 60 && secs % 60 == 0 {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

fn title(p: &Preview) -> String {
    match p.kind.as_str() {
        "create" => format!("New skill {}", p.name),
        "update" => format!("Update of skill {}", p.name),
        "keep" => format!("{}: keep these changes?", p.name),
        _ => format!("Run of skill {}", p.name),
    }
}

/// Why a run's card is there.
fn reason(r: &CardReason) -> Option<String> {
    Some(match r {
        CardReason::Secrets { names } => format!("It uses your secrets {}", names.join(", ")),
        CardReason::Folders => "It reads folders of your home folder".into(),
        CardReason::Vault => "It reads your whole vault and uses the network".into(),
        CardReason::Changed => "It changed since you approved it".into(),
        CardReason::Unapproved => "It isn't approved yet".into(),
        CardReason::KeepData => return None,
    })
}

fn language(path: &str) -> String {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("py") => "python".into(),
        Some(ext) if ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric()) => ext.into(),
        _ => String::new(),
    }
}

/// A file the user has to read: whole, or as the diff that shows every character of both texts.
fn file(f: &ReviewFile, out: &mut Vec<CardBlock>) {
    let what = match f.change {
        FileChange::New => "New: ",
        FileChange::Changed => "Changed: ",
        _ => "",
    };
    let note = f
        .note
        .as_ref()
        .map_or(String::new(), |n| format!(" ({n}, shown whole)"));
    out.push(text(format!("{what}{}{note}", f.path)));
    match &f.diff {
        Some(diff) => {
            let rows: Vec<String> = diff
                .rows
                .iter()
                .map(|r| {
                    let sign = match r.kind {
                        DiffRowKind::Add => '+',
                        DiffRowKind::Del => '-',
                        DiffRowKind::Context => ' ',
                    };
                    format!("{sign}{}", r.text)
                })
                .collect();
            out.extend(code("diff", &rows.join("\n")));
        }
        None => out.extend(code(&language(&f.path), &f.text)),
    }
}

fn files(p: &Preview, out: &mut Vec<CardBlock>) {
    let named = |change: FileChange| -> Vec<&str> {
        p.files
            .iter()
            .filter(|f| f.change == change)
            .map(|f| f.path.as_str())
            .collect()
    };
    for f in p.files.iter().filter(|f| {
        matches!(
            f.change,
            FileChange::New | FileChange::Changed | FileChange::Shown
        )
    }) {
        file(f, out);
    }
    let same = named(FileChange::Unchanged);
    if !same.is_empty() {
        out.push(text(format!("Unchanged: {}", same.join(", "))));
    }
    let data: Vec<String> = p
        .files
        .iter()
        .filter(|f| f.change == FileChange::Data)
        .map(|f| {
            let note = f.note.as_ref().map_or(String::new(), |n| format!("{n}, "));
            format!("{} ({note}{} bytes)", f.path, f.size.unwrap_or(0))
        })
        .collect();
    if !data.is_empty() {
        out.push(text(format!("Data files:\n{}", data.join("\n"))));
    }
    let left_out = named(FileChange::LeftOut);
    if !left_out.is_empty() {
        out.push(text(format!("Left out: {}", left_out.join(", "))));
    }
}

/// What the network line says, and the settings' reason when it cannot be used.
fn network(p: &Preview, out: &mut Vec<CardBlock>) {
    let write = matches!(p.kind.as_str(), "create" | "update");
    let line = match (p.online, p.was_online) {
        (true, false) if p.kind == "update" => "Now uses the network",
        (true, _) => "Uses the network",
        (false, true) if write => "No longer uses the network",
        _ => return,
    };
    out.push(text(line));
    if let Some(why) = p.online_blocked.as_ref().filter(|_| p.online) {
        out.push(text(why.clone()));
    }
}

/// The card of a review. `missing`: the secrets it names that this chat's project does not have.
pub fn view(p: &Preview, missing: Vec<String>) -> CardView {
    let keep = p.kind == "keep";
    let run = p.kind == "run";
    let mut blocks = vec![text(if p.place == "vault" {
        "In the vault".to_string()
    } else {
        format!("In the project {}", p.place)
    })];
    if let Some(why) = p.run.as_ref().and_then(|r| reason(&r.reason)) {
        blocks.push(text(why));
    }
    if p.user_written {
        blocks.push(text("You wrote this skill"));
    }
    network(p, &mut blocks);
    if let Some(secs) = p.timeout_secs {
        let was = p
            .was_timeout_secs
            .map_or(String::new(), |w| format!(", was {}", duration(w)));
        blocks.push(text(format!("Runs up to {}{was}", duration(secs))));
    }
    if !p.args.is_empty() {
        blocks.push(text("Arguments:"));
        let args: Vec<String> = p
            .args
            .iter()
            .map(|a| serde_json::to_string(a).unwrap_or_default())
            .collect();
        blocks.extend(code("", &args.join("\n")));
    }
    if !p.reads.is_empty() {
        blocks.push(text(format!("Reads:\n{}", p.reads.join("\n"))));
    }
    let folders: Vec<_> = p.folders.iter().chain(&p.info).cloned().collect();
    blocks.extend(folder_lines(&folders));
    if !p.secrets.is_empty() {
        blocks.push(text(format!("Secrets: {}", p.secrets.join(", "))));
    }
    if !missing.is_empty() {
        blocks.push(text(format!(
            "Not stored yet: {}. {}",
            missing.join(", "),
            crate::agent::cards::ENTER_ON_DESKTOP
        )));
    }
    if let Some(script) = &p.script {
        blocks.push(text("Made by a script:"));
        blocks.extend(code("python", script));
    }
    files(p, &mut blocks);
    if p.writes_data && !keep {
        blocks.push(text(core::data_writes_line()));
    }
    blocks.extend(p.hints.iter().map(text));
    if keep {
        blocks.push(text("Without an answer now they are not kept."));
    }
    let offer = |choice, label: &str| CardOffer {
        choice,
        label: label.into(),
    };
    let remembers = p.run.as_ref();
    // approving a skill that has nothing to remember is what trusts it: that is not "once"
    let lasting = remembers.is_some_and(|r| r.for_chat() || r.for_project());
    let yes = match (keep, lasting) {
        (true, _) => "keep",
        (_, true) => "allow once",
        _ => "approve",
    };
    let mut offers = vec![offer(CardChoice::Yes, yes)];
    if run && !writable(&p.folders).is_empty() {
        offers.push(offer(CardChoice::YesStricter, READ_ONLY_LABEL));
    } else if !run && !keep && p.online {
        offers.push(offer(
            CardChoice::YesStricter,
            "approve without the network",
        ));
    }
    let verb = if keep { "keep" } else { "allow" };
    if remembers.is_some_and(|r| r.for_chat()) {
        offers.push(offer(CardChoice::ForChat, &format!("{verb} in this chat")));
    }
    if remembers.is_some_and(|r| r.for_project()) {
        offers.push(offer(
            CardChoice::Always,
            &format!("always {verb} in this project"),
        ));
    }
    offers.push(offer(CardChoice::No, if keep { "discard" } else { "deny" }));
    CardView {
        title: title(p),
        blocks,
        offers,
        wants: missing,
    }
}

/// The answer to "what does this card show": `None` for a card that is no review.
pub fn look(
    reviews: &Reviews,
    secrets: &dyn AgentSecrets,
    project: Option<&std::path::Path>,
    ask: &CardQuery,
) -> Option<CardLook> {
    Some(
        match reviews.get(&ask.card_id, &ask.root, Some(&ask.chat_id), Instant::now()) {
            Ok(preview) => {
                // a store that cannot be read names nothing as missing: the run itself says so
                let stored = match project {
                    Some(p) if !preview.secrets.is_empty() => secrets.names_in(p).ok(),
                    _ => None,
                };
                let missing = stored.map_or_else(Vec::new, |stored| {
                    preview
                        .secrets
                        .iter()
                        .filter(|n| !stored.contains(n))
                        .cloned()
                        .collect()
                });
                CardLook::Open(view(&preview, missing))
            }
            Err(ReviewError::NotKept) => CardLook::Ended(CardEnd::NotKept),
            Err(ReviewError::Gone) => CardLook::Ended(CardEnd::Gone),
            Err(_) => return None,
        },
    )
}

/// The user's answer from a room or a following desktop, through the one path of the pane's card
/// ([`core::answer_and_tell`]). Where the answer came from is the confirmation of a lasting one.
pub fn answer(
    reviews: &Reviews,
    allow: &dyn super::run_allow::Allowances,
    sessions: &AgentSessions,
    ask: &CardAnswerAsk,
) -> Result<CardEnd, String> {
    let card = &ask.card;
    let shown = reviews
        .get(
            &card.card_id,
            &card.root,
            Some(&card.chat_id),
            Instant::now(),
        )
        .map_err(|_| ALREADY_ANSWERED.to_string())?;
    let choice = ask.choice;
    let stricter = choice == CardChoice::YesStricter;
    let answered = core::answer_and_tell(
        reviews,
        &AnsweredByUser,
        allow,
        Some(sessions),
        &card.root,
        &ask.label,
        &ReviewAnswer {
            id: card.card_id.clone(),
            chat: Some(card.chat_id.clone()),
            allow: choice != CardChoice::No,
            always: choice == CardChoice::Always,
            for_chat: choice == CardChoice::ForChat,
            read_only: if stricter {
                writable(&shown.folders)
            } else {
                Vec::new()
            },
            offline: stricter && shown.kind != "run",
        },
    )
    .map_err(|e| match e {
        core::AnswerError::Review(ReviewError::NotKept) => ReviewError::NotKept.to_string(),
        core::AnswerError::Review(_) => ALREADY_ANSWERED.to_string(),
    })?;
    Ok(match choice {
        CardChoice::No => CardEnd::Denied,
        CardChoice::ForChat if answered.for_chat => CardEnd::AllowedForChat,
        CardChoice::Always if answered.recorded => CardEnd::AlwaysAllowed,
        CardChoice::ForChat | CardChoice::Always => CardEnd::AllowedOnce,
        _ => CardEnd::Allowed,
    })
}

#[cfg(test)]
#[path = "card_tests.rs"]
mod tests;
