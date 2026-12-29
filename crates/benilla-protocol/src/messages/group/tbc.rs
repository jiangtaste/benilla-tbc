//! Party and group-loot layouts sent by the 8606 realm.

use super::{
    capacity_hint, fold_member_flags, io, read_cstring, read_member_stats, read_u32_le,
    read_u64_le, read_u8, GroupDifficulties, GroupList, GroupLootInfo, GroupMemberEntry,
    ServerPacket,
};
use crate::messages::{loot, opcode, LootAllPassed, LootStartRoll};

const SMSG_LOOT_LIST_TBC: u16 = 0x03F8;

pub(crate) fn parse_tbc_group(
    op: u16,
    mut r: &[u8],
    map_id: u32,
) -> io::Result<Option<ServerPacket>> {
    let event = match op {
        opcode::SMSG_GROUP_INVITE => ServerPacket::GroupInvite {
            can_accept: true,
            inviter: read_cstring(&mut r)?,
        },
        opcode::SMSG_GROUP_LIST => read_list(&mut r)?.packet(),
        opcode::SMSG_PARTY_COMMAND_RESULT => ServerPacket::PartyCommandResult {
            operation: read_u32_le(&mut r)?,
            member: read_cstring(&mut r)?,
            result: read_u32_le(&mut r)?,
            value: 0,
        },
        opcode::SMSG_PARTY_MEMBER_STATS | opcode::SMSG_PARTY_MEMBER_STATS_FULL => {
            let full = op == opcode::SMSG_PARTY_MEMBER_STATS_FULL;
            let (guid, info) = read_member_stats(&mut r, full, true)?;
            ServerPacket::PartyMemberStats {
                guid,
                full,
                info: Box::new(info),
            }
        }
        opcode::SMSG_LOOT_START_ROLL => ServerPacket::LootStartRoll(LootStartRoll {
            looted_target: read_u64_le(&mut r)?,
            map_id,
            item_slot: read_u32_le(&mut r)?,
            item_id: read_u32_le(&mut r)?,
            random_suffix: read_u32_le(&mut r)?,
            random_property_id: read_u32_le(&mut r)?,
            // The 8606 roll notice omits the stack size.
            count: 1,
            countdown_ms: read_u32_le(&mut r)?,
            vote_mask: read_u8(&mut r)?,
        }),
        opcode::SMSG_LOOT_ALL_PASSED => ServerPacket::LootAllPassed(LootAllPassed {
            looted_target: read_u64_le(&mut r)?,
            item_slot: read_u32_le(&mut r)?,
            item_id: read_u32_le(&mut r)?,
            random_suffix: read_u32_le(&mut r)?,
            random_property_id: read_u32_le(&mut r)?,
        }),
        SMSG_LOOT_LIST_TBC => ServerPacket::LootList(loot::read_loot_list(&mut r)?),
        _ => return Ok(None),
    };
    if !r.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extra bytes in 8606 party packet",
        ));
    }
    Ok(Some(event))
}

fn read_list(r: &mut &[u8]) -> io::Result<GroupList> {
    fn flags(r: &mut &[u8]) -> io::Result<u8> {
        let subgroup = read_u8(r)?;
        let flags = read_u8(r)?;
        // 8606 assigns main assistant to bit 1 and main tank to bit 2.
        let roles = (flags & 0x01) | ((flags & 0x02) << 1) | ((flags & 0x04) >> 1);
        Ok(fold_member_flags(subgroup, roles))
    }

    let group_type = read_u8(r)?;
    let battleground = read_u8(r)? != 0;
    let own_flags = flags(r)?;
    let group_guid = read_u64_le(r)?;
    let count = read_u32_le(r)?;
    // A 40-person raid lists everyone except the recipient.
    const MAX_OTHER_MEMBERS: u32 = 39;
    if count > MAX_OTHER_MEMBERS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many 8606 party members",
        ));
    }
    let mut members = Vec::with_capacity(capacity_hint(count, MAX_OTHER_MEMBERS as usize));
    for _ in 0..count {
        members.push(GroupMemberEntry {
            name: read_cstring(r)?,
            guid: read_u64_le(r)?,
            status: read_u8(r)?,
            flags: flags(r)?,
            roles: 0,
        });
    }
    let leader = read_u64_le(r)?;
    let (loot, difficulties) = if count == 0 {
        (None, None)
    } else {
        let loot = GroupLootInfo {
            method: read_u8(r)?,
            master: read_u64_le(r)?,
            threshold: read_u8(r)?,
        };
        let difficulties = GroupDifficulties {
            dungeon: read_u8(r)?,
            raid: 0,
            dynamic: 0,
        };
        (Some(loot), Some(difficulties))
    };
    Ok(GroupList {
        group_type,
        own_flags,
        own_roles: 0,
        members,
        leader,
        loot,
        difficulties,
        lfg_restricted: false,
        lfg_status: 0,
        lfg_slot: 0,
        battleground,
        group_guid,
        counter: 0,
    })
}
