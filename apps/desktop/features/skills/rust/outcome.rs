//! What a skill tool answers, as data first and text second (ADR 2026-12-02 Addendum). The text is
//! for the model; the card in the chat needs the same facts (the folder, the review id), so the
//! text ends with one marker line, `writer-skill <json>`, holding the [`Outcome`], and the web
//! parses that line, never the prose. Both ends are pinned by `shared/skill-outcome-vectors.json`
//! (this file's tests render and parse it; `web/lib/outcome.ts`'s test parses it).

use serde::{Deserialize, Serialize};

/// The marker line's prefix.
pub const MARKER: &str = "writer-skill ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// The skill was written.
    Written,
    /// Waiting for the user's answer on the card (`review_id`).
    Review,
    /// A skill's script ran.
    Ran,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub status: Status,
    /// `skill_create`, `skill_update` or `skill_run`.
    pub tool: String,
    pub name: String,
    /// `vault`, or the project's folder.
    pub place: String,
    /// The skill's folder, vault-relative (the card's Open, Switch off and Delete use it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    /// A run: the vault files it may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn place_label(place: &str) -> String {
    if place == "vault" {
        "vault".into()
    } else {
        format!("project {place}")
    }
}

fn names(list: &[String]) -> String {
    if list.is_empty() {
        "none".into()
    } else {
        list.join(", ")
    }
}

impl Outcome {
    /// The text the agent reads: what happened in words, then the marker line. `output` is what a
    /// run printed.
    pub fn render(&self, output: Option<&str>) -> String {
        format!(
            "{}\n{MARKER}{}",
            self.sentence(output),
            serde_json::to_string(self).expect("an outcome is JSON")
        )
    }

    /// What happened, in words, without the marker line: the render of a note to the agent.
    pub fn sentence(&self, output: Option<&str>) -> String {
        match self.status {
            Status::Written => {
                let verb = if self.update { "Updated" } else { "Created" };
                let folder = self.folder.as_deref().unwrap_or("");
                let mut files = vec!["SKILL.md".to_string()];
                files.extend(self.files.iter().cloned());
                let mut out = format!(
                    "{verb} skill {} in {} ({folder}/).\nFiles: {}\nSecrets (names only; you never see a value): {}\nThe user stores the values in Writer. The skill is on for the next chat.",
                    self.name,
                    place_label(&self.place),
                    files.join(", "),
                    names(&self.secrets),
                );
                for h in &self.hints {
                    out.push_str(&format!("\nHint: {h}"));
                }
                out
            }
            Status::Review => {
                let what = if self.tool == "skill_run" {
                    "run"
                } else {
                    "skill"
                };
                format!(
                    "Still waiting for the user to review the {what} in Writer. Do not call it again and do not end the task as done: when they answer, Writer does it and tells you the result in a message."
                )
            }
            Status::Ran => output.unwrap_or("").trim_end().to_string(),
        }
    }
}

/// The outcome in a tool's result text: the last marker line, or `None` (the web half is
/// `web/lib/outcome.ts`; Rust only parses it to pin the two with one set of vectors).
#[cfg(test)]
pub fn parse(text: &str) -> Option<Outcome> {
    text.lines()
        .rev()
        .find_map(|l| l.strip_prefix(MARKER))
        .and_then(|json| serde_json::from_str(json).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[derive(Deserialize)]
    struct Case {
        name: String,
        outcome: Outcome,
        output: Option<String>,
        text: String,
    }

    fn cases() -> Vec<Case> {
        let raw = include_str!("../../../shared/skill-outcome-vectors.json");
        serde_json::from_str::<Value>(raw)
            .map(|v| serde_json::from_value(v["cases"].clone()).expect("cases"))
            .expect("the vectors are JSON")
    }

    #[test]
    fn every_vector_renders_to_its_text_and_parses_back() {
        let all = cases();
        assert!(all.len() >= 5);
        for c in all {
            assert_eq!(c.outcome.render(c.output.as_deref()), c.text, "{}", c.name);
            assert_eq!(parse(&c.text), Some(c.outcome), "{}", c.name);
        }
    }

    #[test]
    fn text_without_a_marker_has_no_outcome() {
        assert_eq!(parse("Created skill x in vault (.agents/skills/x/)."), None);
        assert_eq!(parse("writer-skill {not json"), None);
    }
}
