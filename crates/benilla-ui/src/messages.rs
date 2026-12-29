//! Routes for localized UI messages. The client resolves the text from its own
//! GlobalStrings. The build 8606 registry is independent of the legacy indices.

mod catalog;

pub use catalog::{CATALOG, TBC_CATALOG};

/// Where a message is shown: the record's `+0x04`, as the jump reads it. Its fourth arm, `3`, has
/// no row in this build's table, and the generator refuses a kind it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgKind {
    /// `0`: a chat-window line through the composer, on the record's `chat_type`.
    Chat,
    /// `1`: the error-message add with kind 0, `UI_INFO_MESSAGE` (`0xe1`), yellow in
    /// `UIErrorsFrame`.
    Info,
    /// `2`: the error-message add with kind 1, `UI_ERROR_MESSAGE` (`0xe0`), red in `UIErrorsFrame`.
    Error,
}

/// Display and audio metadata for a localized key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageRecord {
    /// Position in this catalog. Do not use it to identify a key across builds.
    pub id: u16,
    /// `+0x00`, the `GlobalStrings.lua` key; an absent or empty string shows nothing.
    pub key: &'static str,
    /// `+0x04`, where it is shown.
    pub kind: MsgKind,
    /// `+0x08`, the sound cue; `None` on the 689 silent rows.
    pub sound: Option<&'static str>,
    /// `+0x0c`: `0x44` plays [`Self::sound`]; the other 64 rows carry an error-speech id, spoken
    /// in the player's race and gender voice.
    pub type_tag: u8,
    /// `+0x10`, read on [`MsgKind::Chat`] rows only: `0` (`CHAT_MSG_SYSTEM`), except `26`
    /// (`CHAT_MSG_SKILL`) on the skill-up rows `ERR_PROFICIENCY_GAINED_S`, `ERR_SKILL_GAINED_S`
    /// and `ERR_SKILL_UP_SI`.
    pub chat_type: u8,
}

/// The 8606 key set comes from the installed FrameXML. Do not look up missing
/// entries in the compatibility catalog, even if the other build has the same index.
pub fn for_build(key: &str, tbc: bool) -> Option<&'static MessageRecord> {
    if tbc {
        let index = TBC_CATALOG.binary_search_by(|r| r.key.cmp(key)).ok()?;
        Some(&TBC_CATALOG[index])
    } else {
        by_key(key)
    }
}

/// Shared engine compatibility lookup by legacy index.
pub fn by_id(id: u16) -> Option<&'static MessageRecord> {
    CATALOG.get(usize::from(id))
}

/// The record for a `GlobalStrings` key; keys are unique (the generator refuses a duplicate).
pub fn by_key(key: &str) -> Option<&'static MessageRecord> {
    CATALOG.iter().find(|r| r.key == key)
}

/// Where a message goes, by key. A key with no row is a benilla typo, never a reference state
/// (the reference addresses messages by index), and falls back to the red line.
pub fn kind_of(key: &str) -> MsgKind {
    by_key(key).map_or(MsgKind::Error, |r| r.kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tbc_catalog_is_sorted_and_resolves_only_8606_keys() {
        assert_eq!(TBC_CATALOG.len(), 620);
        for (id, row) in TBC_CATALOG.iter().enumerate() {
            assert_eq!(row.id as usize, id);
            assert_eq!(for_build(row.key, true), Some(row));
        }
        assert!(for_build("ERR_MATCHMAKING_TIMEDOUT", true).is_some());
        assert!(for_build("ERR_MATCHMAKING_TIMEDOUT", false).is_none());
        assert!(for_build("ERR_BATTLEGROUND_JOIN_XP_GAIN", true).is_none());
        assert_eq!(
            for_build("ERR_BAG_FULL", true).unwrap().kind,
            MsgKind::Error
        );
        assert_eq!(for_build("ERR_SKILL_UP_SI", true).unwrap().chat_type, 26);
    }

    #[test]
    fn ids_are_dense_and_the_table_is_whole() {
        assert_eq!(CATALOG.len(), 730);
        for (i, r) in CATALOG.iter().enumerate() {
            assert_eq!(usize::from(r.id), i, "row {i} carries id {}", r.id);
        }
        assert!(by_id(730).is_none());
    }

    #[test]
    fn keys_are_unique() {
        let mut keys: Vec<&str> = CATALOG.iter().map(|r| r.key).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n);
    }

    #[test]
    fn the_surface_is_not_guessable_from_the_key() {
        assert_eq!(kind_of("ERR_PETITION_SIGNED_S"), MsgKind::Chat);
        assert_eq!(kind_of("ERR_PETITION_ALREADY_SIGNED"), MsgKind::Error);
        assert_eq!(kind_of("ERR_FISH_ESCAPED"), MsgKind::Info);
        assert_eq!(kind_of("ERR_INV_FULL"), MsgKind::Error);
    }

    #[test]
    fn the_skill_up_rows_speak_on_chat_msg_skill() {
        for key in [
            "ERR_PROFICIENCY_GAINED_S",
            "ERR_SKILL_GAINED_S",
            "ERR_SKILL_UP_SI",
        ] {
            let r = by_key(key).expect(key);
            assert_eq!(r.kind, MsgKind::Chat);
            assert_eq!(r.chat_type, 26, "{key}");
        }
        assert_eq!(by_key("ERR_QUEST_ALREADY_ON").unwrap().chat_type, 0);
    }

    #[test]
    fn an_unknown_key_falls_back_to_the_red_line() {
        assert!(by_key("ERR_NOT_A_REAL_MESSAGE").is_none());
        assert_eq!(kind_of("ERR_NOT_A_REAL_MESSAGE"), MsgKind::Error);
    }
}
