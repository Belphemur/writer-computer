//! Shape handed to the desktop side for SAS verification: the emoji list and
//! decimals the caller compares (later forwarded over `gateway.status`).

use matrix_sdk::encryption::verification::{format_emojis, Emoji};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmojiEntry {
    pub symbol: String,
    pub description: String,
}

/// Payload the gateway will later forward over `gateway.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SasEmojiStatus {
    pub emojis: Vec<EmojiEntry>,
    pub decimals: [u16; 3],
    pub emoji_line: String,
    pub description_line: String,
}

pub fn sas_emoji_status(emojis: [Emoji; 7], decimals: (u16, u16, u16)) -> SasEmojiStatus {
    let formatted = format_emojis(emojis.clone());
    let mut lines = formatted.lines();
    let emoji_line = lines.next().unwrap_or_default().to_owned();
    let description_line = lines.next().unwrap_or_default().to_owned();
    SasEmojiStatus {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::events::key::verification::ShortAuthenticationString;

    fn emoji(symbol: &'static str, description: &'static str) -> Emoji {
        Emoji {
            symbol,
            description,
        }
    }

    #[test]
    fn sas_status_surfaces_seven_emojis_and_decimals() {
        let list = [
            emoji("🐶", "Dog"),
            emoji("🐱", "Cat"),
            emoji("🦁", "Lion"),
            emoji("🐎", "Horse"),
            emoji("🦄", "Unicorn"),
            emoji("🐷", "Pig"),
            emoji("🐘", "Elephant"),
        ];
        let status = sas_emoji_status(list.clone(), (1234, 5678, 9012));
        assert_eq!(status.emojis.len(), 7);
        assert_eq!(status.emojis[0].symbol, "🐶");
        assert_eq!(status.emojis[6].description, "Elephant");
        assert_eq!(status.decimals, [1234, 5678, 9012]);
        assert!(status.emoji_line.contains("🐶"));
        assert!(status.description_line.contains("Elephant"));

        // The emoji method is the negotiated short-auth-string variant.
        let _ = ShortAuthenticationString::Emoji;

        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["emojis"].as_array().unwrap().len(), 7);
        assert_eq!(json["emojis"][0]["symbol"], "🐶");
        assert_eq!(json["decimals"][0], 1234);
    }
}
