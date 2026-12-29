//! Quest records for build 8606. The UI consumes the same models as the later build.

use std::io;

use crate::messages::{opcode, ServerPacket};
use crate::wire::{
    capacity_hint, read_cstring, read_f32_le, read_i32_le, read_u32_le, read_u64_le, read_u8,
};

use super::giver::read_item_block;
use super::{
    dialog_status, read_quest_push_result, QuestComplete, QuestDetails, QuestExtraRewards,
    QuestGiverList, QuestListEntry, QuestOfferReward, QuestRequestItems, QuestShareMsg,
    QuestTemplate,
};

pub(crate) fn parse_tbc_quest(op: u16, mut r: &[u8]) -> io::Result<Option<ServerPacket>> {
    use opcode::*;
    let packet = match op {
        SMSG_QUESTGIVER_STATUS => ServerPacket::QuestGiverStatus {
            npc: read_u64_le(&mut r)?,
            status: status(read_u8(&mut r)?),
        },
        0x0417 => {
            let count = read_u32_le(&mut r)?;
            let mut rows = Vec::with_capacity(capacity_hint(count, 64));
            for _ in 0..count {
                rows.push((read_u64_le(&mut r)?, status(read_u8(&mut r)?)));
            }
            ServerPacket::QuestGiverStatusMultiple(rows)
        }
        SMSG_QUESTGIVER_QUEST_LIST => ServerPacket::QuestGiverQuestList(list(&mut r)?),
        SMSG_QUESTGIVER_QUEST_DETAILS => ServerPacket::QuestGiverDetails(details(&mut r)?),
        SMSG_QUESTGIVER_REQUEST_ITEMS => {
            ServerPacket::QuestGiverRequestItems(request_items(&mut r)?)
        }
        SMSG_QUESTGIVER_OFFER_REWARD => ServerPacket::QuestGiverOfferReward(offer_reward(&mut r)?),
        SMSG_QUESTGIVER_QUEST_COMPLETE => ServerPacket::QuestGiverComplete(complete(&mut r)?),
        SMSG_QUEST_QUERY_RESPONSE => ServerPacket::QuestQueryResponse(Box::new(template(&mut r)?)),
        MSG_QUEST_PUSH_RESULT => {
            let mut result = read_quest_push_result(&mut r)?;
            result.msg = match result.msg.0 {
                4 => QuestShareMsg::TOO_FAR_TBC,
                5..=8 => QuestShareMsg(result.msg.0 - 1),
                _ => result.msg,
            };
            ServerPacket::QuestPushResult(result)
        }
        _ => return Ok(None),
    };
    Ok(Some(packet))
}

fn status(value: u8) -> u32 {
    match value {
        1 => dialog_status::UNAVAILABLE,
        2 => dialog_status::CHAT_TBC,
        3 => dialog_status::INCOMPLETE,
        4 => dialog_status::REWARD_REP,
        5 => dialog_status::AVAILABLE_REP,
        6 => dialog_status::AVAILABLE,
        7 => dialog_status::REWARD2,
        8 => dialog_status::REWARD,
        _ => dialog_status::NONE,
    }
}

fn list(r: &mut &[u8]) -> io::Result<QuestGiverList> {
    let mut list = QuestGiverList {
        npc: read_u64_le(r)?,
        greeting: read_cstring(r)?,
        emote_delay: read_u32_le(r)?,
        emote: read_u32_le(r)?,
        quests: Vec::new(),
    };
    let count = read_u8(r)?;
    for _ in 0..count {
        list.quests.push(QuestListEntry {
            quest_id: read_u32_le(r)?,
            icon: read_u32_le(r)?,
            level: read_u32_le(r)?,
            title: read_cstring(r)?,
            ..Default::default()
        });
    }
    Ok(list)
}

fn details(r: &mut &[u8]) -> io::Result<QuestDetails> {
    let mut details = QuestDetails {
        npc: read_u64_le(r)?,
        quest_id: read_u32_le(r)?,
        title: read_cstring(r)?,
        details: read_cstring(r)?,
        objectives: read_cstring(r)?,
        auto_launched: read_u32_le(r)? != 0,
        suggested_players: read_u32_le(r)?,
        choices: read_item_block(r)?,
        rewards: read_item_block(r)?,
        extra: rewards(r, false)?,
        ..Default::default()
    };
    let count = read_u32_le(r)?;
    for _ in 0..count {
        let emote = read_u32_le(r)?;
        let delay = read_u32_le(r)?;
        details.emotes.push((delay, emote));
    }
    Ok(details)
}

fn rewards(r: &mut &[u8], offer: bool) -> io::Result<QuestExtraRewards> {
    let money = read_i32_le(r)?;
    let honor = read_u32_le(r)?;
    if offer {
        let _reserved = read_u32_le(r)?;
    }
    Ok(QuestExtraRewards {
        money,
        honor,
        spell: read_u32_le(r)?,
        spell_cast: read_i32_le(r)?,
        title: read_u32_le(r)?,
        ..Default::default()
    })
}

fn offer_reward(r: &mut &[u8]) -> io::Result<QuestOfferReward> {
    let mut offer = QuestOfferReward {
        npc: read_u64_le(r)?,
        quest_id: read_u32_le(r)?,
        title: read_cstring(r)?,
        offer_text: read_cstring(r)?,
        auto_finish: read_u32_le(r)? != 0,
        suggested_players: read_u32_le(r)?,
        ..Default::default()
    };
    let count = read_u32_le(r)?;
    for _ in 0..count {
        offer.emotes.push((read_u32_le(r)?, read_u32_le(r)?));
    }
    offer.choices = read_item_block(r)?;
    offer.rewards = read_item_block(r)?;
    offer.extra = rewards(r, true)?;
    Ok(offer)
}

fn request_items(r: &mut &[u8]) -> io::Result<QuestRequestItems> {
    let mut request = QuestRequestItems {
        npc: read_u64_le(r)?,
        quest_id: read_u32_le(r)?,
        title: read_cstring(r)?,
        request_text: read_cstring(r)?,
        emote_delay: read_u32_le(r)?,
        emote: read_u32_le(r)?,
        close_on_cancel: read_u32_le(r)?,
        suggested_players: read_u32_le(r)?,
        required_money: read_u32_le(r)?,
        required_items: read_item_block(r)?,
        is_complete: true,
        ..Default::default()
    };
    for _ in 0..4 {
        request.is_complete &= read_u32_le(r)? != 0;
    }
    Ok(request)
}

fn complete(r: &mut &[u8]) -> io::Result<QuestComplete> {
    let quest_id = read_u32_le(r)?;
    let _dialog = read_u32_le(r)?;
    Ok(QuestComplete {
        quest_id,
        xp: read_u32_le(r)?,
        money: read_u32_le(r)?,
        honor: read_u32_le(r)?,
        ..Default::default()
    })
}

fn template(r: &mut &[u8]) -> io::Result<QuestTemplate> {
    let mut quest = QuestTemplate {
        quest_id: read_u32_le(r)?,
        method: read_u32_le(r)?,
        level: read_u32_le(r)?,
        zone_or_sort: read_i32_le(r)?,
        quest_type: read_u32_le(r)?,
        suggested_players: read_u32_le(r)?,
        rep_objective_faction: read_u32_le(r)?,
        rep_objective_value: read_u32_le(r)?,
        opposite_rep_faction: read_u32_le(r)?,
        opposite_rep_value: read_u32_le(r)?,
        next_quest_in_chain: read_u32_le(r)?,
        money: read_i32_le(r)?,
        money_max_level: read_u32_le(r)?,
        reward_spell: read_u32_le(r)?,
        reward_spell_cast: read_i32_le(r)?,
        honor: read_u32_le(r)?,
        src_item_id: read_u32_le(r)?,
        flags: read_u32_le(r)?,
        reward_title: read_u32_le(r)?,
        ..Default::default()
    };
    for reward in quest.rewards.iter_mut().chain(&mut quest.choices) {
        *reward = (read_u32_le(r)?, read_u32_le(r)?);
    }
    quest.point_map_id = read_u32_le(r)?;
    quest.point_x = read_f32_le(r)?;
    quest.point_y = read_f32_le(r)?;
    quest.point_opt = read_u32_le(r)?;
    quest.title = read_cstring(r)?;
    quest.objectives_text = read_cstring(r)?;
    quest.details = read_cstring(r)?;
    quest.end_text = read_cstring(r)?;
    for (objective, item) in quest.objectives.iter_mut().zip(&mut quest.required_items) {
        objective.creature_or_go = read_u32_le(r)?;
        objective.required_count = read_u32_le(r)?;
        *item = (read_u32_le(r)?, read_u32_le(r)?);
    }
    for objective in &mut quest.objectives {
        objective.text = read_cstring(r)?;
    }
    Ok(quest)
}

#[cfg(test)]
#[test]
fn tbc_trivial_quest_status_retains_the_dialog() {
    let mut packet = 42u64.to_le_bytes().to_vec();
    packet.push(2);
    assert!(matches!(
        parse_tbc_quest(opcode::SMSG_QUESTGIVER_STATUS, &packet).unwrap(),
        Some(ServerPacket::QuestGiverStatus {
            npc: 42,
            status: dialog_status::CHAT_TBC,
        })
    ));
}
