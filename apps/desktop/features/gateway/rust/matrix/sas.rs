//! SAS payload shaping (SPECs/server-mode-spec.md §6.2): the emoji list and decimals the desktop
//! shows for the user to compare with their phone. Pure enough to test without a homeserver.

use crate::features::gateway::core::transport::{EmojiEntry, SasInfo};
use matrix_sdk::encryption::verification::{format_emojis, Emoji};

/// Shape the seven SAS emoji and three decimals for `gateway.status`, naming the flow's user
/// and device so the desktop shows who is being verified.
pub fn sas_info(
    emojis: [Emoji; 7],
    decimals: (u16, u16, u16),
    user_id: Option<String>,
    device_id: Option<String>,
    flow_id: Option<String>,
) -> SasInfo {
    let formatted = format_emojis(emojis.clone());
    let mut lines = formatted.lines();
    let emoji_line = lines.next().unwrap_or_default().to_owned();
    let description_line = lines.next().unwrap_or_default().to_owned();
    SasInfo {
        emojis: emojis
            .iter()
            .map(|e| EmojiEntry {
                symbol: e.symbol.to_owned(),
                description: e.description.to_owned(),
            })
            .collect(),
        decimals: [decimals.0, decimals.1, decimals.2],
        emoji_line,
        description_line,
        user_id,
        device_id,
        flow_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emoji(symbol: &'static str, description: &'static str) -> Emoji {
        Emoji {
            symbol,
            description,
        }
    }

    #[test]
    fn sas_info_surfaces_seven_emojis_and_decimals() {
        let list = [
            emoji("🐶", "Dog"),
            emoji("🐱", "Cat"),
            emoji("🦁", "Lion"),
            emoji("🐎", "Horse"),
            emoji("🦄", "Unicorn"),
            emoji("🐷", "Pig"),
            emoji("🐘", "Elephant"),
        ];
        let info = sas_info(
            list,
            (1234, 5678, 9012),
            Some("@alice:m.example".into()),
            Some("DEVICE1".into()),
            Some("flow-1".into()),
        );
        assert_eq!(info.emojis.len(), 7);
        assert_eq!(info.emojis[0].symbol, "🐶");
        assert_eq!(info.emojis[6].description, "Elephant");
        assert_eq!(info.decimals, [1234, 5678, 9012]);
        assert!(info.emoji_line.contains("🐶"));
        assert!(info.description_line.contains("Elephant"));
        assert_eq!(info.user_id.as_deref(), Some("@alice:m.example"));
        assert_eq!(info.device_id.as_deref(), Some("DEVICE1"));
        assert_eq!(info.flow_id.as_deref(), Some("flow-1"));
    }
}
