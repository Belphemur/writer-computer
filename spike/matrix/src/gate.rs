//! Pure encryption gate: a room is usable only when it declares Megolm encryption.

use matrix_sdk::ruma::events::AnyStrippedStateEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::EncryptionState;

/// The only encryption algorithm the gateway accepts.
pub const REQUIRED_ALGORITHM: &str = "m.megolm.v1.aes-sha2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Unencrypted,
    Unknown,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Unencrypted => write!(f, "unencrypted room"),
            Refusal::Unknown => write!(f, "room encryption state unknown"),
        }
    }
}

/// Gate for read/send on a joined room: only `Encrypted` is admitted.
pub fn require_encrypted(state: EncryptionState) -> Result<(), Refusal> {
    match state {
        EncryptionState::Encrypted => Ok(()),
        EncryptionState::NotEncrypted => Err(Refusal::Unencrypted),
        EncryptionState::Unknown => Err(Refusal::Unknown),
    }
}

/// Gate for accepting an invite: the invite's stripped state must carry
/// `m.room.encryption` with the Megolm algorithm before we join.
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

/// Refuse to join an invite whose stripped state lacks Megolm encryption.
pub fn require_encrypted_invite(events: &[Raw<AnyStrippedStateEvent>]) -> Result<String, Refusal> {
    match invite_encryption_algorithm(events) {
        Some(algorithm) if algorithm == REQUIRED_ALGORITHM => Ok(algorithm),
        Some(_) => Err(Refusal::Unencrypted),
        None => Err(Refusal::Unencrypted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::serde::Raw;
    use serde_json::json;

    fn raw_event(value: serde_json::Value) -> Raw<AnyStrippedStateEvent> {
        Raw::from_json(serde_json::value::to_raw_value(&value).unwrap())
    }

    #[test]
    fn joined_room_gate_admits_only_encrypted() {
        assert_eq!(require_encrypted(EncryptionState::Encrypted), Ok(()));
        assert_eq!(
            require_encrypted(EncryptionState::NotEncrypted),
            Err(Refusal::Unencrypted)
        );
        assert_eq!(
            require_encrypted(EncryptionState::Unknown),
            Err(Refusal::Unknown)
        );
    }

    #[test]
    fn invite_gate_reads_megolm_algorithm() {
        let events = vec![
            raw_event(json!({
                "type": "m.room.create",
                "state_key": "",
                "sender": "@bot:localhost",
                "content": {"room_version": "10"}
            })),
            raw_event(json!({
                "type": "m.room.encryption",
                "state_key": "",
                "sender": "@bot:localhost",
                "content": {"algorithm": "m.megolm.v1.aes-sha2"}
            })),
        ];
        assert_eq!(
            invite_encryption_algorithm(&events).as_deref(),
            Some(REQUIRED_ALGORITHM)
        );
        assert_eq!(
            require_encrypted_invite(&events),
            Ok(REQUIRED_ALGORITHM.to_owned())
        );
    }

    #[test]
    fn invite_gate_refuses_missing_or_wrong_algorithm() {
        let unencrypted = vec![raw_event(json!({
            "type": "m.room.create",
            "state_key": "",
            "sender": "@bot:localhost",
            "content": {"room_version": "10"}
        }))];
        assert_eq!(invite_encryption_algorithm(&unencrypted), None);
        assert_eq!(
            require_encrypted_invite(&unencrypted),
            Err(Refusal::Unencrypted)
        );

        let wrong_algorithm = vec![raw_event(json!({
            "type": "m.room.encryption",
            "state_key": "",
            "sender": "@bot:localhost",
            "content": {"algorithm": "something.else"}
        }))];
        assert_eq!(
            require_encrypted_invite(&wrong_algorithm),
            Err(Refusal::Unencrypted)
        );
    }
}
