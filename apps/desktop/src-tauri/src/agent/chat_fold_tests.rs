use super::*;
use crate::agent::chat_store::{self, HandoffComment, HandoffSource};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const DEFAULT_CHAT_ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatFacts {
    #[serde(default)]
    title: String,
    #[serde(default)]
    project_path: Option<String>,
    #[serde(default)]
    backend_id: String,
    #[serde(default)]
    session: Option<SessionFixture>,
    #[serde(default)]
    resume_session_id: Option<String>,
    #[serde(default)]
    reported_model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionFixture {
    session_id: String,
    #[serde(default)]
    cli_version: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SentLineInput {
    message_id: String,
    text: String,
    #[serde(default)]
    context: Vec<ContextRef>,
    ts: i64,
    #[serde(default)]
    record: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct EventItem {
    ts: i64,
    event: AgentEvent,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Step {
    SessionStarted {
        info: ChatSessionInfo,
    },
    MarkDelivered {
        message_id: String,
    },
    UnrecordSend {
        message_id: String,
    },
    Steer {
        message_id: String,
        text: String,
        #[serde(default)]
        context: Vec<ContextRef>,
        ts: i64,
    },
    TurnFinished {
        ts: i64,
        #[serde(default)]
        reason: Option<String>,
    },
    DropLastExchange,
    /// An `AgentEvent` applied at this point in the step list (so a fixture can place an event
    /// after a session start, steer or turn end).
    Event {
        ts: i64,
        event: AgentEvent,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerFact {
    device: String,
    epoch: u32,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    #[serde(default)]
    initial: Option<ChatNoteDoc>,
    chat: ChatFacts,
    #[serde(default, deserialize_with = "double_option")]
    chosen_model: Option<Option<String>>,
    #[serde(default)]
    sent_lines: Vec<SentLineInput>,
    #[serde(default)]
    events: Vec<EventItem>,
    #[serde(default)]
    steps: Vec<Step>,
    now: i64,
    #[serde(default)]
    owner: Option<OwnerFact>,
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/agent-chat-notes/event-sequences")
}

fn run(input: &Fixture) -> BuiltNote {
    let chat_id = input
        .initial
        .as_ref()
        .map(|d| d.meta.chat_id.clone())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| DEFAULT_CHAT_ID.to_string());
    let mut lines: HashMap<String, SentLine> = HashMap::new();
    for l in &input.sent_lines {
        lines.insert(
            l.message_id.clone(),
            SentLine {
                text: l.text.clone(),
                context: l.context.clone(),
            },
        );
    }
    let lookup = |id: &str| lines.get(id).cloned();
    let mut note = match &input.initial {
        Some(doc) => note_state_from_doc(doc.clone()),
        None => new_note_state(
            &chat_id,
            input.chat.project_path.as_deref(),
            input.now,
            &input.chat.backend_id,
        ),
    };
    for l in &input.sent_lines {
        if l.record == Some(false) {
            continue;
        }
        note = record_send(
            note,
            &SentMessage {
                message_id: l.message_id.clone(),
                text: l.text.clone(),
                context: l.context.clone(),
                ts: l.ts,
            },
        );
    }
    for item in &input.events {
        note = record_events(
            note,
            std::slice::from_ref(&item.event),
            item.ts,
            Some(&lookup),
        )
        .note;
    }
    for step in &input.steps {
        note = match step {
            Step::SessionStarted { info } => apply_session_started(note, info),
            Step::MarkDelivered { message_id } => mark_delivered(note, message_id),
            Step::UnrecordSend { message_id } => unrecord_send(note, message_id),
            Step::Steer {
                message_id,
                text,
                context,
                ts,
            } => record_steer(
                note,
                &SentMessage {
                    message_id: message_id.clone(),
                    text: text.clone(),
                    context: context.clone(),
                    ts: *ts,
                },
            ),
            Step::TurnFinished { ts, reason } => {
                let ev = AgentEvent::TurnFinished {
                    reason: reason
                        .as_deref()
                        .and_then(|r| serde_json::from_value(Value::String(r.to_string())).ok())
                        .unwrap_or(TurnFinishReason::Completed),
                    duration_ms: 0,
                    api_duration_ms: None,
                    num_turns: None,
                    is_error: false,
                    result: None,
                    session_id: None,
                    errors: vec![],
                    turn_id: None,
                };
                record_events(note, &[ev], *ts, Some(&lookup)).note
            }
            Step::DropLastExchange => drop_last_exchange(note),
            Step::Event { ts, event } => {
                record_events(note, std::slice::from_ref(event), *ts, Some(&lookup)).note
            }
        };
    }
    if let Some(owner) = &input.owner {
        note.meta.owner = Some(owner.device.clone());
        note.meta.owner_epoch = Some(owner.epoch);
        note.meta.owner_at = Some(input.now);
    }
    let chat = BuildChat {
        title: input.chat.title.clone(),
        project_path: input.chat.project_path.clone(),
        backend_id: Some(input.chat.backend_id.clone()),
        session: input.chat.session.as_ref().map(|s| SessionFacts {
            session_id: s.session_id.clone(),
            cli_version: s.cli_version.clone(),
            model: s.model.clone(),
        }),
        resume_session_id: input.chat.resume_session_id.clone(),
        reported_model: input.chat.reported_model.clone(),
    };
    build_note(&chat, &note, input.now, input.chosen_model.clone())
}

#[test]
fn event_sequence_goldens_match_the_shared_fixtures() {
    let dir = fixture_dir();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n.ends_with(".json") && !n.ends_with(".parsed.json")).then_some(n)
        })
        .collect();
    names.sort();
    assert!(
        !names.is_empty(),
        "no event-sequence fixtures in {}",
        dir.display()
    );
    for name in names {
        let stem = name.trim_end_matches(".json");
        let input: Fixture = serde_json::from_str(
            &std::fs::read_to_string(dir.join(&name)).unwrap_or_else(|e| panic!("{name}: {e}")),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let built = run(&input);
        let md_path = dir.join(format!("{stem}.md"));
        if !md_path.is_file() {
            panic!(
                "{stem}.md is missing: run the TS test with WRITER_UPDATE_GOLDEN=1 (TS is the one golden generator)"
            );
        }
        let expected_md = std::fs::read_to_string(&md_path).unwrap();
        assert_eq!(built.markdown, expected_md, "{stem}: note bytes");
        let golden: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(format!("{stem}.parsed.json"))).unwrap(),
        )
        .unwrap();
        let (meta, body) = chat_store::parse_note(&built.markdown).unwrap();
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            golden["meta"],
            "{stem}: meta"
        );
        assert_eq!(
            serde_json::to_value(&body.turns).unwrap(),
            golden["turns"],
            "{stem}: turns"
        );
        assert_eq!(
            body.trimmed as u64,
            golden["trimmed"].as_u64().unwrap(),
            "{stem}: trimmed"
        );
        // parse -> serialize round-trips: a dropped field (selections, summaries, key order) fails
        let state = parse_note(&expected_md).unwrap_or_else(|e| panic!("{stem}: parse_note: {e}"));
        let doc = ChatNoteDoc {
            meta: state.meta.clone(),
            messages: state.messages.clone(),
            trimmed: state.trimmed,
            session_changes: state.session_changes.as_ref().map(session_changes_files),
            extra_frontmatter: state.extra_frontmatter.clone(),
            handoff: state.handoff.clone(),
        };
        assert_eq!(
            serialize_note(&doc),
            expected_md,
            "{stem}: parse -> serialize round trip"
        );
    }
}

#[test]
fn writer_command_prefixes_come_from_the_shared_table() {
    assert_eq!(writer_command_of("mcp__writer__read", false), Some("read"));
    assert_eq!(writer_command_of("writer_read", false), Some("read"));
    assert_eq!(writer_command_of("mcp__note_writer__read", false), None);
    assert_eq!(writer_command_of("foo_writer_read", false), None);
    assert_eq!(writer_command_of("mcp__writer__read", true), None);
    assert_eq!(writer_command_of("mcp__writer__no_such", false), None);
}

fn handoff() -> HandoffComment {
    HandoffComment {
        from: "dev-a".into(),
        from_name: Some("Studio Mac".into()),
        to: "dev-b".into(),
        epoch: 2,
        at: 10,
        source: HandoffSource::Agent,
        reason: None,
        summary: "Goal: carry on.".into(),
    }
}

#[test]
fn apply_session_started_clears_handoff_once_and_keeps_a_missing_model() {
    let mut note = new_note_state(DEFAULT_CHAT_ID, None, 0, "claude");
    note.meta.model = Some("old-model".into());
    note.handoff = Some(handoff());
    let info = ChatSessionInfo {
        chat_id: DEFAULT_CHAT_ID.into(),
        session_id: "ses-new".into(),
        cli_version: Some("2.1.346".into()),
        model: Some("claude-sonnet-5-5".into()),
    };
    let once = apply_session_started(note, &info);
    assert!(once.handoff.is_none());
    assert_eq!(once.meta.session_id.as_deref(), Some("ses-new"));
    assert_eq!(once.meta.cli_version.as_deref(), Some("2.1.346"));
    assert_eq!(once.meta.model.as_deref(), Some("claude-sonnet-5-5"));
    let twice = apply_session_started(once.clone(), &info);
    assert_eq!(twice.meta, once.meta);
    assert!(twice.handoff.is_none());
    // a missing model leaves the meta's model
    let kept = apply_session_started(
        once.clone(),
        &ChatSessionInfo {
            model: None,
            ..info.clone()
        },
    );
    assert_eq!(kept.meta.model.as_deref(), Some("claude-sonnet-5-5"));
    // a note with no model yet keeps none
    let fresh = new_note_state(DEFAULT_CHAT_ID, None, 0, "claude");
    let no_model = apply_session_started(
        fresh,
        &ChatSessionInfo {
            model: None,
            ..info
        },
    );
    assert_eq!(no_model.meta.model, None);
}

#[test]
fn parse_note_round_trips_a_golden_handoff_note() {
    let dir = fixture_dir();
    let md = std::fs::read_to_string(dir.join("handoff-kept.md")).unwrap();
    let state = parse_note(&md).unwrap();
    let parsed = state.handoff.as_ref().expect("handoff comment");
    assert_eq!(parsed.from, "dev-a");
    assert_eq!(parsed.from_name.as_deref(), Some("Studio Mac"));
    assert_eq!(parsed.to, "dev-b");
    assert_eq!(parsed.epoch, 2);
    assert_eq!(parsed.reason.as_deref(), Some("provider"));
    assert_eq!(parsed.summary, "Goal: carry on. --> <tag>");
    assert_eq!(state.meta.owner.as_deref(), Some("dev-b"));
    assert_eq!(state.meta.owner_epoch, Some(2));
    assert_eq!(state.messages.len(), 2);
    let again = serialize_note(&ChatNoteDoc {
        meta: state.meta.clone(),
        messages: state.messages.clone(),
        trimmed: state.trimmed,
        session_changes: state.session_changes.as_ref().map(session_changes_files),
        extra_frontmatter: state.extra_frontmatter.clone(),
        handoff: state.handoff.clone(),
    });
    assert_eq!(again, md);
}

#[test]
fn context_line_handles_paths_ending_in_a_multibyte_character() {
    assert_eq!(link_of_path("Notes/🎉"), "[[Notes/🎉]]");
    assert_eq!(link_of_path("Notes/plan.md"), "[[Notes/plan]]");
    assert_eq!(link_of_path("Notes/PLAN.MD"), "[[Notes/PLAN]]");
    let refs = vec![
        ContextRef::Note {
            path: "Notes/🎉".into(),
        },
        ContextRef::ActiveNote {
            path: "Notes/🎉".into(),
            inline: false,
        },
        ContextRef::Selection {
            path: "Notes/🎉".into(),
            text: "selected".into(),
            from_line: 1,
            to_line: 2,
        },
        ContextRef::Note {
            path: "Notes/plan.md".into(),
        },
    ];
    assert_eq!(
        context_line(&refs),
        "[[Notes/🎉]], [[Notes/🎉]], selection of [[Notes/🎉]] (lines 1-2), [[Notes/plan]]"
    );
    // a 4-byte character ending a 1-byte-shorter-than-3 path is still safe
    assert_eq!(link_of_path("🎉"), "[[🎉]]");
    assert_eq!(link_of_path("a"), "[[a]]");
}

#[test]
fn image_embed_lines_follow_the_ts_rule_for_every_breaker_and_spaces() {
    assert_eq!(embed_line("assets/plain.png"), "![[assets/plain.png]]");
    // a space without a breaker is still a wikilink embed
    assert_eq!(
        embed_line("assets/with space.png"),
        "![[assets/with space.png]]"
    );
    assert_eq!(embed_line("a.png"), "![[a.png]]");
    for path in [
        "assets/a [1].png",
        "notes/a]b.png",
        "notes/a|b.png",
        "notes/a#b.png",
        "notes/a^b.png",
    ] {
        let line = embed_line(path);
        let dest = line
            .strip_prefix("![](")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or_else(|| panic!("{path}: {line}"));
        assert!(!dest.contains(['[', ']', '|', '#', '^']), "{path}: {line}");
    }
    assert_eq!(
        embed_line("assets/a [1].png"),
        "![](assets/a%20%5B1%5D.png)"
    );
    assert_eq!(embed_line("notes/a|b.png"), "![](notes/a%7Cb.png)");
    assert_eq!(embed_line("notes/a]b.png"), "![](notes/a%5Db.png)");
    assert_eq!(embed_line("notes/a#b.png"), "![](notes/a%23b.png)");
    assert_eq!(embed_line("notes/a^b.png"), "![](notes/a%5Eb.png)");
    // markdownImage percent-encodes parentheses and whitespace in an already-encoded path
    assert_eq!(
        embed_line("notes/a(1).png [x]"),
        "![](notes/a%281%29.png%20%5Bx%5D)"
    );
    // the shared note whitespace set (U+FEFF and U+0085) is percent-encoded like JS
    assert_eq!(super::markdown_image("a\u{FEFF}b"), "![](a%FEFFb)");
    assert_eq!(super::markdown_image("a\u{0085}b"), "![](a%85b)");
}

#[test]
fn chat_frontmatter_refuses_duplicate_keys_and_multiple_documents() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/agent-chat-notes");
    for name in ["frontmatter-duplicate-key.md", "frontmatter-multi-doc.md"] {
        let md = std::fs::read_to_string(dir.join(name)).unwrap();
        let err = chat_store::parse_note(&md).unwrap_err().to_string();
        assert!(
            err.contains("frontmatter")
                && (err.contains("unique") || err.contains("multiple documents")),
            "{name}: {err}"
        );
        assert!(parse_note(&md).is_err(), "{name}: the fold must reject it");
    }
}

#[test]
fn subagent_report_cap_comes_from_the_shared_file() {
    assert_eq!(max_subagent_summary_chars(), 16 * 1024);
    let report = "R".repeat(max_subagent_summary_chars() + 100);
    let kept = kept_report(&report);
    assert_eq!(
        kept,
        format!("{}…", "R".repeat(max_subagent_summary_chars()))
    );
}

#[test]
fn malformed_fields_match_the_ts_projection() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/agent-chat-notes");
    for name in [
        "malformed-fields",
        "malformed-meta",
        "malformed-headers",
        "malformed-trimmed-float",
        "malformed-numbers",
        "header-variants",
        "header-time-range",
        "bom-note",
        "tool-roundtrip",
        "reordered-changes",
        "whitespace-edges",
        "canonical-json",
        "frontmatter-crlf",
        "frontmatter-dots-then-fence",
        "frontmatter-scalar-coercion",
        "whitespace-shared-set",
    ] {
        let md = std::fs::read_to_string(dir.join(format!("{name}.md"))).unwrap();
        let golden: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(format!("{name}.parsed.json"))).unwrap(),
        )
        .unwrap();
        // raw parse: meta, turns and trimmed equal the TS parseChatNote projection
        let (meta, body) = chat_store::parse_note(&md).unwrap();
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            golden["meta"],
            "{name} meta"
        );
        assert_eq!(
            serde_json::to_value(&body.turns).unwrap(),
            golden["turns"],
            "{name} turns"
        );
        assert_eq!(
            body.trimmed as u64,
            golden["trimmed"].as_u64().unwrap(),
            "{name} trimmed"
        );
        let state = parse_note(&md).unwrap();
        assert_eq!(
            state.trimmed as u64,
            golden["trimmed"].as_u64().unwrap(),
            "{name}: the fold keeps the same trimmed count"
        );
        let doc = ChatNoteDoc {
            meta: state.meta.clone(),
            messages: state.messages.clone(),
            trimmed: state.trimmed,
            session_changes: state.session_changes.as_ref().map(session_changes_files),
            extra_frontmatter: state.extra_frontmatter.clone(),
            handoff: state.handoff.clone(),
        };
        assert_eq!(
            serialize_note(&doc),
            golden["serialized"].as_str().unwrap(),
            "{name}: serialized round trip"
        );
    }

    // malformed metadata and header times are parsed by the same rules as the TS twin
    let meta_md = std::fs::read_to_string(dir.join("malformed-meta.md")).unwrap();
    let (meta, _) = chat_store::parse_note(&meta_md).unwrap();
    assert_eq!(meta.session_id.as_deref(), Some("12"));
    assert_eq!(meta.created_at, 0);
    assert_eq!(meta.updated_at, -5);
    assert_eq!(meta.turns, u32::MAX);
    assert_eq!(meta.archived_at, None);
    assert_eq!(meta.branch_message.as_deref(), Some("7"));
    assert_eq!(meta.owner.as_deref(), Some("dev-a"));
    assert_eq!(meta.owner_at, Some(2));
    assert_eq!(meta.parent_id, None);
    assert_eq!(meta.branched_at, None);
    assert_eq!(meta.owner_epoch, None);
    let (edge, _) = chat_store::parse_note(
        "---\nwriter-chat-id: x\nwriter-chat-turns: -3\nwriter-chat-created: 1.5\n---\n",
    )
    .unwrap();
    assert_eq!(edge.turns, 0);
    assert_eq!(edge.created_at, 0);
    let headers_md = std::fs::read_to_string(dir.join("malformed-headers.md")).unwrap();
    let (_, headers) = chat_store::parse_note(&headers_md).unwrap();
    let ats: Vec<i64> = headers.turns.iter().map(|t| t.at).collect();
    assert_eq!(ats[0], 0, "a non-padded header is rejected like TS");
    assert_eq!(ats[2], 0, "a huge year is rejected like TS");

    // fold state: same strict field rules as the TS twin
    let md = std::fs::read_to_string(dir.join("malformed-fields.md")).unwrap();
    let state = parse_note(&md).unwrap();
    assert_eq!(state.meta.backend, None, "an empty backend id is absent");
    assert_eq!(state.messages[0].reason, None);
    assert!(state.messages[0]
        .text
        .contains("> [from @a.md, lines 4294967296-4294967297]"));
    assert!(state.messages[0]
        .text
        .contains("> [from @\"a\"x, lines 1-2]"));
    assert_eq!(state.messages[1].reason, Some(TurnFinishReason::MaxTurns));
    assert_eq!(
        serde_json::to_value(state.messages[0].selections.as_ref().unwrap()).unwrap(),
        serde_json::json!([
            {"path": "A.md", "from": 1, "to": 2, "text": "ok"},
            {"path": "D.md", "from": 0, "to": 4294967295u32, "text": "max"}
        ])
    );
    assert_eq!(
        serde_json::to_value(state.messages[0].summaries.as_ref().unwrap()).unwrap(),
        serde_json::json!([
            {"chatId": "p1", "title": "Parent", "text": "sum", "replay": true},
            {"chatId": "p4", "title": "FalseReplay", "text": "sum", "replay": false}
        ])
    );
    let tools = state.messages[1].tools.as_ref().expect("valid tools kept");
    assert_eq!(tools.len(), 2, "one malformed tool entry is skipped");
    assert_eq!(tools[0].id, "toolu_1");
    assert_eq!(tools[1].sub.as_ref().unwrap().summary.as_deref(), Some(""));
    let files = state.session_changes.as_ref().map(session_changes_files);
    let golden: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("malformed-fields.parsed.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(files).unwrap(),
        golden["sessionChanges"],
        "last valid session-changes wins"
    );
}

#[test]
fn an_empty_writer_command_vault_is_omitted_like_ts() {
    let events = vec![
        AgentEvent::ToolCallStarted {
            tool_call_id: "t".into(),
            message_id: "m".into(),
            tool: "Bash".into(),
            parent_tool_call_id: None,
            foreign: false,
        },
        AgentEvent::ToolCallInput {
            tool_call_id: "t".into(),
            input: serde_json::json!({}),
            writer_command: Some(crate::agent::shell_writer::WriterShellCall {
                command: "create".into(),
                input: Default::default(),
                streamed: Vec::new(),
                vault: Some(String::new()),
            }),
        },
    ];
    let fold = fold_assistant_events(&events, &[]);
    let tool = serialize_tool(&fold.tools[0]);
    assert!(tool.contains("\"writerCommand\""), "{tool}");
    assert!(
        !tool.contains("\"vault\""),
        "an empty vault is omitted: {tool}"
    );
}

#[test]
fn chat_id_is_session_and_the_default_backend_come_from_the_shared_file() {
    assert!(chat_id_is_session("claude"));
    assert!(!chat_id_is_session(""));
    assert!(!chat_id_is_session("other"));
    assert_eq!(agent_backends().default_backend_id, "claude");
    // change the parsed object, not the source: the rule follows the shared file's values
    let mut v: Value =
        serde_json::from_str(include_str!("../../../shared/agent-backends.json")).unwrap();
    let base: AgentBackends = serde_json::from_value(v.clone()).unwrap();
    assert!(base.chat_id_is_session("claude"));
    v["sessionBackendIds"] = serde_json::json!(["other"]);
    v["defaultBackendId"] = serde_json::json!("other");
    let changed: AgentBackends = serde_json::from_value(v).unwrap();
    assert!(!changed.chat_id_is_session("claude"));
    assert!(changed.chat_id_is_session("other"));
    assert!(!changed.chat_id_is_session(""));
    assert_eq!(changed.default_backend_id, "other");
}

#[test]
fn link_shows_come_from_the_shared_writer_commands_table() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../shared/agent-tools/writer-commands.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let base: WriterCommandsFile = serde_json::from_value(v.clone()).unwrap();
    let base_links = WriterCommands::from_file(base)
        .by_name
        .get("read")
        .expect("read command")
        .links
        .clone();
    assert!(base_links.contains("file") && base_links.contains("path"));
    // change the parsed object, not the source: the link kinds follow the shared table
    v["linkShows"] = serde_json::json!(["text"]);
    let changed: WriterCommandsFile = serde_json::from_value(v).unwrap();
    let changed_links = WriterCommands::from_file(changed)
        .by_name
        .get("read")
        .expect("read command")
        .links
        .clone();
    assert!(!changed_links.contains("file") && !changed_links.contains("path"));
}

#[test]
fn reordered_changes_and_nested_tools_normalize_and_huge_at_values_drop() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/agent-chat-notes");
    let md = std::fs::read_to_string(dir.join("reordered-changes.md")).unwrap();
    let state = parse_note(&md).unwrap();
    assert_eq!(state.messages[0].context.as_deref(), Some(""));
    assert_eq!(
        serde_json::to_value(state.messages[0].selections.as_ref().unwrap()).unwrap(),
        serde_json::json!([{"path": "A.md", "from": 1, "to": 2, "text": "ok"}])
    );
    assert_eq!(
        serde_json::to_value(state.messages[0].summaries.as_ref().unwrap()).unwrap(),
        serde_json::json!([{"chatId": "p1", "title": "Parent", "text": "sum", "replay": true}])
    );
    let changes = state.messages[1].changes.as_ref().expect("changes kept");
    assert!(!changes.bash, "explicit bash:false is dropped");
    assert_eq!(
        changes.files.len(),
        2,
        "the malformed file entry is skipped"
    );
    assert_eq!(changes.files[0].path, "Plan.md");
    assert_eq!(changes.files[1].path, "New.md");
    assert!(changes.files[1].no_diff);
    let doc = ChatNoteDoc {
        meta: state.meta.clone(),
        messages: state.messages.clone(),
        trimmed: state.trimmed,
        session_changes: state.session_changes.as_ref().map(session_changes_files),
        extra_frontmatter: state.extra_frontmatter.clone(),
        handoff: state.handoff.clone(),
    };
    let serialized = serialize_note(&doc);
    assert!(
        !serialized.contains("> context:"),
        "empty context is omitted"
    );
    assert!(
        serialized.contains(
            "{\"turnId\":\"t-reordered\",\"files\":[{\"path\":\"Plan.md\",\"status\":\"modified\",\"added\":3,\"removed\":1},{\"path\":\"New.md\",\"status\":\"added\",\"added\":12,\"removed\":0,\"noDiff\":true}]}"
        ),
        "{serialized}"
    );
    // a programmatic whitespace-only context is omitted on serialization too
    let mut only_space = state.messages[0].clone();
    only_space.context = Some(" \t ".into());
    assert!(!serialize_message(&only_space).contains("> context:"));

    // out-of-safe-range at values are dropped by both twins: the handoff comment and writer:msg
    let nums = std::fs::read_to_string(dir.join("malformed-numbers.md")).unwrap();
    let numbers = parse_note(&nums).unwrap();
    assert_eq!(numbers.handoff.as_ref().unwrap().summary, "ok");
    assert_eq!(numbers.handoff.as_ref().unwrap().at, 5000);
    let last = numbers.messages.last().unwrap();
    assert_eq!(last.id, "m-huge-at");
    assert_eq!(last.at, 1_794_906_840_000);

    // a header time after none, a tab or padded spaces parses identically to the TS twin
    let variants_md = std::fs::read_to_string(dir.join("header-variants.md")).unwrap();
    let (_, variants) = chat_store::parse_note(&variants_md).unwrap();
    let variant_ids: Vec<&str> = variants.turns.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(variant_ids, vec!["m-nospace", "m-tab", "m-padded"]);
    let expected_at = 1_794_906_720_000;
    let variant_ats: Vec<i64> = variants.turns.iter().map(|t| t.at).collect();
    assert_eq!(variant_ats, vec![expected_at; 3]);

    // message at values outside the JS Date range fall back to the header time; year 1 pads
    let range_md = std::fs::read_to_string(dir.join("header-time-range.md")).unwrap();
    let (_, range) = chat_store::parse_note(&range_md).unwrap();
    let range_ats: Vec<i64> = range.turns.iter().map(|t| t.at).collect();
    assert_eq!(
        range_ats,
        vec![-62_135_596_800_000, 253_402_300_799_999, expected_at, 0]
    );
    let state = parse_note(&range_md).unwrap();
    let range_doc = ChatNoteDoc {
        meta: state.meta.clone(),
        messages: state.messages.clone(),
        trimmed: state.trimmed,
        session_changes: state.session_changes.as_ref().map(session_changes_files),
        extra_frontmatter: state.extra_frontmatter.clone(),
        handoff: state.handoff.clone(),
    };
    let range_serialized = serialize_note(&range_doc);
    assert!(
        range_serialized.contains("## user · 0001-01-01 00:00"),
        "{range_serialized}"
    );
    assert!(
        range_serialized.contains("## assistant · 9999-12-31 23:59"),
        "{range_serialized}"
    );

    // a leading BOM is stripped and user frontmatter survives the round trip
    let bom_md = std::fs::read_to_string(dir.join("bom-note.md")).unwrap();
    assert!(bom_md.starts_with('\u{feff}'));
    let bom_state = parse_note(&bom_md).unwrap();
    assert_eq!(bom_state.extra_frontmatter, "custom: 1");
    let bom_doc = ChatNoteDoc {
        meta: bom_state.meta.clone(),
        messages: bom_state.messages.clone(),
        trimmed: bom_state.trimmed,
        session_changes: bom_state
            .session_changes
            .as_ref()
            .map(session_changes_files),
        extra_frontmatter: bom_state.extra_frontmatter.clone(),
        handoff: bom_state.handoff.clone(),
    };
    assert!(serialize_note(&bom_doc).contains("custom: 1"));

    // nested writerCommand vault:null and reversed keys normalize canonically
    let tools_md = std::fs::read_to_string(dir.join("tool-roundtrip.md")).unwrap();
    let tools = parse_note(&tools_md).unwrap();
    let tool_list = tools.messages[1].tools.as_ref().unwrap();
    let t8 = tool_list.iter().find(|t| t.id == "t8").unwrap();
    let wc = t8.writer_command.as_ref().unwrap();
    assert_eq!(wc.command, "create");
    assert_eq!(wc.vault, None);
    let t9 = tool_list.iter().find(|t| t.id == "t9").unwrap();
    assert_eq!(
        serde_json::to_string(t9.ask.as_ref().unwrap()).unwrap(),
        "{\"status\":\"answered\",\"answers\":[{\"question\":\"Proceed?\",\"answers\":[\"yes\"]}]}"
    );
}

#[test]
fn handoff_comment_unknown_keys_are_dropped_like_ts() {
    let md = format!(
        "---\nwriter-chat-id: {DEFAULT_CHAT_ID}\n---\n\nAfter.\n\n<!-- writer:handoff {{\"from\":\"dev-a\",\"to\":\"dev-b\",\"epoch\":2,\"at\":5,\"source\":\"agent\",\"summary\":\"Goal\",\"extra\":1,\"replay\":true}} -->\n"
    );
    let (_, body) = chat_store::parse_note(&md).unwrap();
    let h = body.handoff.expect("handoff kept");
    assert_eq!(h.from, "dev-a");
    assert_eq!(h.to, "dev-b");
    assert_eq!(h.epoch, 2);
    assert_eq!(h.at, 5);
    let value = serde_json::to_value(&h).unwrap();
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 6, "{value}");
    assert!(!object.contains_key("extra"));
    assert!(!object.contains_key("replay"));
    assert!(!h.comment_line().contains("extra"));
}

#[test]
fn normalize_text_matches_ts_for_unicode_whitespace_and_lone_cr_edge_lines() {
    assert_eq!(super::normalize_text("\u{00a0}\nhello\n\u{00a0}"), "hello");
    assert_eq!(super::normalize_text("hello\n\r"), "hello");
    // the shared whitespace set: Unicode White_Space plus U+FEFF (JS \s plus U+0085)
    assert_eq!(super::normalize_text("   "), "");
    assert_eq!(super::normalize_text("  \n  "), "");
    assert_eq!(super::normalize_text("\u{FEFF}\nhello"), "hello");
    assert_eq!(super::normalize_text("\u{0085}\nhello"), "hello");
    assert_eq!(super::normalize_text("hello\n\u{FEFF}"), "hello");
    assert_eq!(super::preview_of("a\u{FEFF}b"), "a b");
    assert_eq!(super::preview_of("a\u{0085}b"), "a b");
    assert_eq!(super::title_from_message("a\u{FEFF}b"), "a b");
    let header = format!(
        "---\nwriter-chat-id: {DEFAULT_CHAT_ID}\n---\n\n## user · \u{FEFF}2026-11-17 09:12\n\nhi\n"
    );
    let (_, parsed) = chat_store::parse_note(&header).unwrap();
    assert_eq!(parsed.turns[0].at, 1_794_906_720_000);
    let ctx_msg = ChatNoteMessage {
        role: Role::User,
        id: "m1".into(),
        at: 0,
        reason: None,
        text: "hi".into(),
        context: Some("a\u{FEFF}b".into()),
        selections: None,
        summaries: None,
        images: None,
        steer: false,
        unsent: false,
        tools: None,
        changes: None,
    };
    assert!(serialize_message(&ctx_msg).contains("> context: a b"));
    for text in ["\u{00a0}\nhello\n\u{00a0}", "hello\n\r"] {
        let msg = ChatNoteMessage {
            role: Role::User,
            id: "m1".into(),
            at: 0,
            reason: None,
            text: text.into(),
            context: None,
            selections: None,
            summaries: None,
            images: None,
            steer: false,
            unsent: false,
            tools: None,
            changes: None,
        };
        let serialized = serialize_message(&msg);
        assert!(serialized.ends_with("\n\nhello"), "{serialized:?}");
    }
}

#[test]
fn js_number_and_json_writer_match_ecmascript() {
    // expectations from node `String(x)` / `JSON.stringify(x)` for the same values
    for (x, want) in [
        (1.0, "1"),
        (1e20, "100000000000000000000"),
        (1e-7, "1e-7"),
        (-0.0, "0"),
        (0.0, "0"),
        (0.5, "0.5"),
        (100000.0, "100000"),
        (1e21, "1e+21"),
        (1e300, "1e+300"),
        (5e-324, "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (1e-6, "0.000001"),
        (1.5e-7, "1.5e-7"),
        (0.1 + 0.2, "0.30000000000000004"),
        (9007199254740993.0, "9007199254740992"),
        (123456789012345680000.0, "123456789012345680000"),
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (f64::NEG_INFINITY, "-Infinity"),
    ] {
        assert_eq!(super::format_js_number(x), want, "{x}");
    }
    // node `String(x)` for exact bit patterns, including the even-last-digit tie rule
    // (0x42e2608c84a2d2a4 is 161647069304469.125, a shortest-decimal tie)
    for (bits, want) in [
        (0x42e2608c84a2d2a4u64, "161647069304469.12"),
        (0xc2e2608c84a2d2a4, "-161647069304469.12"),
        (0x0000000000000000, "0"),
        (0x8000000000000000, "0"),
        (0x7ff0000000000000, "Infinity"),
        (0xfff0000000000000, "-Infinity"),
        (0x7ff8000000000000, "NaN"),
        (0x0000000000000001, "5e-324"),
        (0x7fefffffffffffff, "1.7976931348623157e+308"),
        (0x3ff0000000000000, "1"),
        (0x3fd5555555555555, "0.3333333333333333"),
        (0x3ff0000000000001, "1.0000000000000002"),
        (0x4340000000000000, "9007199254740992"),
        (0x4340000000000001, "9007199254740994"),
        (0x44b52d02c7e14af6, "1e+23"),
        (0x44b52d02c7e14af5, "9.999999999999997e+22"),
        (0x3eb0c6f7a0b5ed8d, "0.000001"),
        (0x3e7ad7f29abcaf48, "1e-7"),
        (0x3ff199999999999a, "1.1"),
        (0x4024000000000000, "10"),
        (0x3fb999999999999a, "0.1"),
        (0x3fd3333333333333, "0.3"),
        (0x40fe240c9f8c9c00, "123456.78895245492"),
        (0x40dd4b1a4e8f34d3, "29996.41104488524"),
        (0x4222f1d3c2b1a095, "40683299160.81364"),
        (0x4313c0a0b1e5d2f7, "1389955242357949.8"),
        (0x4059000000000000, "100"),
        (0x3ff8000000000000, "1.5"),
    ] {
        let x = f64::from_bits(bits);
        assert_eq!(super::format_js_number(x), want, "0x{bits:016x}");
    }
    let value: Value = serde_json::from_str(
        r#"{"n":1.0,"b":2,"z":[1e-7,1e20,0.5],"s":"a<b>","u":null,"big":9007199254740992}"#,
    )
    .unwrap();
    assert_eq!(
        super::js_json(&value),
        r#"{"b":2,"big":9007199254740992,"n":1,"s":"a<b>","u":null,"z":[1e-7,100000000000000000000,0.5]}"#
    );
}

#[test]
fn frontmatter_end_is_the_ts_fence_line_not_any_dash_prefixed_line() {
    let md = "---\nwriter-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c\ncustom: first\n---note: second\ntags:\n  - keep\n---\n\n## user · 2026-11-17 09:12\n\nhi\n";
    let state = parse_note(md).unwrap();
    assert_eq!(
        state.extra_frontmatter,
        "custom: first\n---note: second\ntags:\n  - keep"
    );
    // a `...` closing is not a TS fence: the note store and the fold both reject it
    let dots = "---\nwriter-chat-id: 5328964b-5fe4-4e06-8843-5cf92bdc9e7c\ncustom: 1\n...\n\n## user · 2026-11-17 09:12\n\nhi\n";
    assert!(matches!(
        chat_store::parse_note(dots),
        Err(chat_store::ChatStoreError::Invalid(ref m)) if m.contains("frontmatter")
    ));
    assert!(parse_note(dots).is_err());
    // the shared fixtures the TS twin rejects: `...` close, and trailing spaces on the opening fence
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/agent-chat-notes");
    for name in ["frontmatter-dots-close.md", "frontmatter-opening-spaces.md"] {
        let md = std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(
            matches!(
                chat_store::parse_note(&md),
                Err(chat_store::ChatStoreError::Invalid(ref m)) if m.contains("frontmatter")
            ),
            "{name}: chat_store::parse_note must reject it"
        );
        assert!(
            parse_note(&md).is_err(),
            "{name}: fold parse_note must reject it"
        );
    }
}

#[test]
fn js_json_plain_keeps_order_and_the_tool_input_caps_measure_the_js_spelling() {
    let value: Value =
        serde_json::from_str(r#"{"b":1.0,"a":-0.0,"c":1e-7,"d":1e-6,"e":1e30}"#).unwrap();
    assert_eq!(
        super::js_json_plain(&value),
        r#"{"b":1,"a":0,"c":1e-7,"d":0.000001,"e":1e+30}"#
    );
    // the canonical writer still sorts keys
    assert_eq!(
        super::js_json(&value),
        r#"{"a":0,"b":1,"c":1e-7,"d":0.000001,"e":1e+30}"#
    );
    // `{"q":"<474 a's>","ratio":1.0,"neg":-0.0}` is 500 UTF-16 units in JS: kept whole
    let q = "a".repeat(474);
    let input = serde_json::json!({"q": q, "ratio": 1.0, "neg": -0.0});
    assert_eq!(super::js_json_plain(&input).len(), 500);
    assert_eq!(super::json_utf16_len(&input), 500);
    assert_eq!(super::cap_tool_input(&input), input);
    let over = serde_json::json!({"q": "a".repeat(475), "ratio": 1.0, "neg": -0.0});
    let capped = super::cap_tool_input(&over);
    let text = capped.as_str().expect("a capped JSON string");
    assert!(text.ends_with('…'));
    assert_eq!(super::utf16_len(text), 500);
    // a Writer command's args at the 60-char field-cap tier fit exactly in JS spelling
    let args = serde_json::json!({
        "content": "c".repeat(600),
        "name": "n".repeat(300),
        "path": "p".repeat(336),
        "ratio": 1.0,
    });
    let capped = super::cap_writer_args(&args, super::writer_command_spec("create"));
    let obj = capped.as_object().expect("an object");
    assert_eq!(obj["content"].as_str().unwrap().chars().count(), 60);
    assert_eq!(obj["name"].as_str().unwrap().chars().count(), 60);
    assert_eq!(obj["path"].as_str().unwrap().chars().count(), 336);
    assert_eq!(super::json_utf16_len(&capped), 500);
}

#[test]
fn shared_note_whitespace_set_blank_checks_and_trims_match_ts() {
    let id = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
    for title in ["\"\u{FEFF}\"", "\"\u{0085}\""] {
        let md = format!("---\nwriter-chat-id: {id}\nwriter-chat-title: {title}\n---\n");
        let (meta, _) = chat_store::parse_note(&md).unwrap();
        assert_eq!(meta.title, "New chat", "{title}");
    }
    let kept = format!("---\nwriter-chat-id: {id}\nwriter-chat-title: \"Title\u{0085}\"\n---\n");
    let (meta, _) = chat_store::parse_note(&kept).unwrap();
    assert_eq!(meta.title, "Title\u{0085}");
    let nel = format!(
    "---\nwriter-chat-id: {id}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg \u{0085}{{\"id\":\"m1\",\"at\":1}} -->\n\nHi.\n"
);
    let (_, body) = chat_store::parse_note(&nel).unwrap();
    assert_eq!(body.turns[0].id, "m1");
    let feff = format!(
    "---\nwriter-chat-id: {id}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg \u{FEFF}{{\"id\":\"m2\",\"at\":1}} -->\n\nHi.\n"
);
    let (_, body) = chat_store::parse_note(&feff).unwrap();
    assert_eq!(body.turns[0].id, "m2");
    // the context line trims the shared set from a branch-summary title
    let refs = vec![ContextRef::BranchSummary {
        chat_id: "11111111-1111-4111-8111-111111111111".into(),
        title: "\u{0085}\u{FEFF}Title\u{0085}".into(),
        text: "Summary.".into(),
        replay: false,
    }];
    assert_eq!(context_line(&refs), "summary of Title");
    // the seed fields trim the shared set too
    let comment = HandoffComment {
        from: "dev-a".into(),
        from_name: Some("\u{FEFF}".into()),
        to: "dev-b".into(),
        epoch: 2,
        at: 5,
        source: HandoffSource::Agent,
        reason: None,
        summary: "Goal.\u{FEFF}".into(),
    };
    let seed = crate::agent::ports::handoff_seed_text(&comment);
    assert!(
        seed.starts_with("[Handed off from dev-a] Goal. It is context"),
        "{seed}"
    );
}

#[test]
fn js_integer_literals_beyond_safe_range_round_to_the_double() {
    let value: Value = serde_json::from_str(
    r#"{"big":9007199254740993,"max":18446744073709551615,"min":-9223372036854775808,"ok":9007199254740991}"#,
)
.unwrap();
    let expected = r#"{"big":9007199254740992,"max":18446744073709552000,"min":-9223372036854776000,"ok":9007199254740991}"#;
    assert_eq!(super::js_json_plain(&value), expected);
    assert_eq!(super::js_json(&value), expected);
    assert_eq!(super::js_json(&js_value(value.clone())), expected);
    for (raw, want) in [
        ("9007199254740993", "9007199254740992"),
        ("-9007199254740993", "-9007199254740992"),
        ("9007199254740991", "9007199254740991"),
        ("9007199254740992", "9007199254740992"),
    ] {
        let v: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(super::js_json(&v), want, "{raw}");
        assert_eq!(super::js_json(&js_value(v)), want, "{raw}");
    }
}

#[test]
fn serialize_note_writes_a_non_finite_usage_cost_as_null() {
    let mut state = new_note_state(DEFAULT_CHAT_ID, None, 0, "claude");
    state.meta.usage = Some(NoteUsage {
        input_tokens: 1,
        output_tokens: 2,
        cost_usd: f64::INFINITY,
    });
    let doc = ChatNoteDoc {
        meta: state.meta,
        messages: Vec::new(),
        trimmed: 0,
        session_changes: None,
        extra_frontmatter: String::new(),
        handoff: None,
    };
    let md = serialize_note(&doc);
    assert!(md.contains("  costUsd: null\n"), "{md}");
    let null_cost = format!(
    "---\nwriter-chat-id: {DEFAULT_CHAT_ID}\nwriter-chat-usage:\n  inputTokens: 1\n  outputTokens: 2\n  costUsd: null\n---\n"
);
    let (meta, _) = chat_store::parse_note(&null_cost).unwrap();
    assert!(meta.usage.is_none());
}

#[test]
fn js_object_key_order_puts_array_index_keys_first_numerically_in_both_modes() {
    let value = serde_json::json!({
        "2": "two",
        "10": "ten",
        "1": "one",
        "a": "ay",
        "0": "zero",
        "01": "leading zero is not an index",
        "4294967295": "not an array index",
    });
    let canonical = super::js_json(&value);
    assert_eq!(
        canonical,
        r#"{"0":"zero","1":"one","2":"two","10":"ten","01":"leading zero is not an index","4294967295":"not an array index","a":"ay"}"#
    );
    let plain = super::js_json_plain(&value);
    assert_eq!(
        plain,
        r#"{"0":"zero","1":"one","2":"two","10":"ten","a":"ay","01":"leading zero is not an index","4294967295":"not an array index"}"#,
        "insertion order for non-index keys, array-index keys numerically first"
    );
}
