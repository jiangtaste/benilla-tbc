//! The reputation pane's send verbs (vmangos `Misc.cpp`). A faction is addressed by its
//! reputation-list id (`Faction.dbc` `reputationIndex`, its `SMSG_INITIALIZE_FACTIONS` slot),
//! never by the DBC id or the panel row. None is acked: at-war and inactive return only at the
//! next login, so the client keeps its own copy; the watched index returns as a descriptor update.

/// Length of the reputation list `SMSG_INITIALIZE_FACTIONS` is positional in: 12340 keeps 128
/// slots (`0xc22b70`); every `repListId` on this wire indexes it.
pub const FACTION_LIST_LEN: usize = 128;

/// "Watch no faction" for `CMSG_SET_WATCHED_FACTION` and `PLAYER_FIELD_WATCHED_FACTION_INDEX`. Not
/// 0: slot 0 is a real faction (Bloodsail Buccaneers) and vmangos stores the value as sent
/// (`HandleSetWatchedFactionOpcode`). FrameXML's row 0 means none; the binding maps it to this.
pub const WATCHED_FACTION_NONE: i32 = -1;

/// Body of `CMSG_SET_FACTION_ATWAR`. vmangos drops it without a reply while the player is in combat
/// (`HandleSetFactionAtWarOpcode`).
pub fn set_faction_at_war(rep_list_id: u32, at_war: bool) -> Vec<u8> {
    let mut out = rep_list_id.to_le_bytes().to_vec();
    out.push(u8::from(at_war));
    out
}

/// Body of `CMSG_SET_FACTION_INACTIVE`.
pub fn set_faction_inactive(rep_list_id: u32, inactive: bool) -> Vec<u8> {
    let mut out = rep_list_id.to_le_bytes().to_vec();
    out.push(u8::from(inactive));
    out
}

/// Body of `CMSG_SET_WATCHED_FACTION`: a slot, or [`WATCHED_FACTION_NONE`] to stop watching.
pub fn set_watched_faction(rep_list_id: i32) -> Vec<u8> {
    rep_list_id.to_le_bytes().to_vec()
}

/// Build 8606 carries the bonus and row count without the later rank-effect byte.
pub(crate) fn read_tbc_faction_standing(r: &mut &[u8]) -> std::io::Result<super::ServerPacket> {
    use crate::wire::{capacity_hint, read_f32_le, read_i32_le, read_u32_le};
    let bonus = read_f32_le(r)?;
    let count = read_u32_le(r)?;
    let mut standings = Vec::with_capacity(capacity_hint(count, FACTION_LIST_LEN));
    for _ in 0..count {
        standings.push((read_u32_le(r)?, read_i32_le(r)?));
    }
    Ok(super::ServerPacket::SetFactionStanding {
        bonus,
        show_effect: false,
        standings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ServerPacket;

    #[test]
    fn tbc_standing_rows_are_not_shifted_by_a_rank_effect_byte() {
        let mut body = Vec::new();
        body.extend(0.0f32.to_le_bytes());
        body.extend(2u32.to_le_bytes());
        body.extend(5u32.to_le_bytes());
        body.extend(345i32.to_le_bytes());
        body.extend(12u32.to_le_bytes());
        body.extend((-420i32).to_le_bytes());
        let mut input = body.as_slice();
        let ServerPacket::SetFactionStanding {
            bonus,
            show_effect,
            standings,
        } = read_tbc_faction_standing(&mut input).unwrap()
        else {
            panic!("expected reputation standings");
        };
        assert_eq!(bonus, 0.0);
        assert!(!show_effect);
        assert_eq!(standings, [(5, 345), (12, -420)]);
        assert!(input.is_empty());
    }
}
