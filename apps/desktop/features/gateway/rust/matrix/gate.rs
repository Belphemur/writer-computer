//! Pure encryption gates (SPECs/server-mode-spec.md §6.2): a room is usable only when it
//! declares Megolm encryption; an invite is accepted only when its stripped state carries
//! `m.room.encryption` with the supported algorithm. Mirrors the phase-6 spike gate.

use matrix_sdk::ruma::events::AnyStrippedStateEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::EncryptionState;

/// The only encryption algorithm the gateway accepts.
pub const REQUIRED_ALGORITHM: &str = "m.megolm.v1.aes-sha2";

/// Gate for a joined room: only `Encrypted` is usable.
pub fn require_encrypted(state: EncryptionState) -> bool {
    matches!(state, EncryptionState::Encrypted)
}

/// The algorithm in the invite's stripped `m.room.encryption` state event, when present.
pub fn invite_encryption_algorithm(events: &[Raw<AnyStrippedStateEvent>]) -> Option<String> {
    for raw in events {
        let event_type = raw.get_field::<String>("type").ok().flatten();
        if event_type.as_deref() != Some("m.room.encryption") {
            continue;
        }
        let state_key = raw
            .get_field::<String>("state_key")
            .ok()
            .flatten()
            .unwrap_or_default();
        if !state_key.is_empty() {
            continue;
        }
        let content = raw
            .get_field::<serde_json::Value>("content")
            .ok()
            .flatten()?;
        return content
            .get("algorithm")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
    }
    None
}

/// Is an invite's stripped state encrypted with the supported Megolm algorithm?
pub fn invite_encrypted(events: &[Raw<AnyStrippedStateEvent>]) -> bool {
    invite_encryption_algorithm(events).as_deref() == Some(REQUIRED_ALGORITHM)
}

/// The sender of the invite: the `m.room.member` stripped event whose `state_key` is the bot
/// (invitee) and whose membership is `invite` (the latest such event wins).
pub fn invite_sender(events: &[Raw<AnyStrippedStateEvent>], bot_user_id: &str) -> Option<String> {
    let mut sender = None;
    for raw in events {
        let event_type = raw.get_field::<String>("type").ok().flatten();
        if event_type.as_deref() != Some("m.room.member") {
            continue;
        }
        let state_key = raw
            .get_field::<String>("state_key")
            .ok()
            .flatten()
            .unwrap_or_default();
        if state_key != bot_user_id {
            continue;
        }
        let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
        if content
            .as_ref()
            .and_then(|c| c.get("membership"))
            .and_then(|m| m.as_str())
            == Some("invite")
        {
            if let Some(s) = raw.get_field::<String>("sender").ok().flatten() {
                sender = Some(s);
            }
        }
    }
    sender
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::serde::Raw;
    use serde_json::json;

    fn raw_event(value: serde_json::Value) -> Raw<AnyStrippedStateEvent> {
        Raw::from_json(serde_json::value::to_raw_value(&value).unwrap())
    }

    fn invite_events(algorithm: Option<&str>) -> Vec<Raw<AnyStrippedStateEvent>> {
        let mut events = vec![
            raw_event(json!({
                "type": "m.room.create",
                "state_key": "",
                "sender": "@alice:m.example",
                "content": {"room_version": "10"}
            })),
            raw_event(json!({
                "type": "m.room.member",
                "state_key": "@bot:m.example",
                "sender": "@alice:m.example",
                "content": {"membership": "invite"}
            })),
        ];
        if let Some(alg) = algorithm {
            events.push(raw_event(json!({
                "type": "m.room.encryption",
                "state_key": "",
                "sender": "@alice:m.example",
                "content": {"algorithm": alg}
            })));
        }
        events
    }

    #[test]
    fn joined_gate_admits_only_encrypted() {
        assert!(require_encrypted(EncryptionState::Encrypted));
        assert!(!require_encrypted(EncryptionState::NotEncrypted));
        assert!(!require_encrypted(EncryptionState::Unknown));
    }

    #[test]
    fn invite_gate_reads_the_megolm_algorithm_and_declines_the_rest() {
        let ok = invite_events(Some(REQUIRED_ALGORITHM));
        assert_eq!(
            invite_encryption_algorithm(&ok).as_deref(),
            Some(REQUIRED_ALGORITHM)
        );
        assert!(invite_encrypted(&ok));
        assert_eq!(
            invite_sender(&ok, "@bot:m.example").as_deref(),
            Some("@alice:m.example")
        );
        // missing encryption
        let none = invite_events(None);
        assert!(!invite_encrypted(&none));
        // unsupported algorithm
        let wrong = invite_events(Some("something.else"));
        assert!(!invite_encrypted(&wrong));
        // an m.room.encryption with a non-empty state_key is not the room's encryption
        let bad_key = vec![raw_event(json!({
            "type": "m.room.encryption",
            "state_key": "x",
            "sender": "@alice:m.example",
            "content": {"algorithm": REQUIRED_ALGORITHM}
        }))];
        assert!(!invite_encrypted(&bad_key));
        // wrong invitee is not the sender
        assert_eq!(invite_sender(&ok, "@other:m.example"), None);
    }
}
