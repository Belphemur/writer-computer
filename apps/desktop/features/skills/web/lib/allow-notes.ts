// What a skill's shell card says under "Allow for this chat" and "Allow for this project", from
// `shared/skill-allow-notes.json`: the Rust native dialogs (`rust/core.rs`) read the same file, so
// the card and the dialog never say two things (ADR 2026-12-09).
import notes from "@shared/skill-allow-notes.json";

export const CHAT_NOTE: string = notes.chat;
export const PROJECT_NOTE: string = notes.project;
