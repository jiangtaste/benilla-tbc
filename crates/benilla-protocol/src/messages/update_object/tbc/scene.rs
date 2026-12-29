//! Map 8606 object updates to the renderer's shared scene events.

use std::collections::HashMap;
use std::io;

use crate::messages::movement::TransportPose;
use crate::wire::Vector3d;
use crate::SessionEvent;

use super::super::{
    field, CreateSpline, MovementBlock, MoverState, Object, ObjectFields, ObjectType,
};
use super::auras::{read_timing, UnitAuras};
use super::{ObjectUpdate, ObjectUpdateBatch, Pose, Spline};

/// Per-world state for interpreting sparse updates after a create.
#[derive(Default)]
pub struct SceneUpdates {
    objects: HashMap<u64, Descriptor>,
    auras: HashMap<u64, UnitAuras>,
}

struct Descriptor {
    kind: ObjectType,
    gameobject_bytes: [u8; 4],
    unit_flags: u32,
    unit_bytes_2: u32,
    player_flags: u32,
    voluntary_pvp_cooldown: bool,
}

impl SceneUpdates {
    /// Translate a packet in arrival order, reusing the ordinary game object lifecycle.
    pub fn apply(&mut self, batch: ObjectUpdateBatch) -> Vec<SessionEvent> {
        if let [ObjectUpdate::Destroy(guid)] = batch.objects.as_slice() {
            self.objects.remove(guid);
            self.auras.remove(guid);
            return vec![SessionEvent::ObjectDestroyed(*guid)];
        }
        let mut aura_events = Vec::new();
        let objects = batch
            .objects
            .into_iter()
            .filter_map(|object| match object {
                ObjectUpdate::Create {
                    guid,
                    object_type,
                    pose,
                    fields,
                    spawned,
                } => {
                    let mut descriptor = Descriptor {
                        kind: object_type,
                        gameobject_bytes: [0; 4],
                        unit_flags: 0,
                        unit_bytes_2: 0,
                        player_flags: 0,
                        voluntary_pvp_cooldown: false,
                    };
                    let rotation = (object_type == ObjectType::GameObject)
                        .then(|| read_rotation(&fields))
                        .flatten();
                    let movement = movement(*pose);
                    if matches!(object_type, ObjectType::Player | ObjectType::Unit) {
                        if let Some(update) = self.aura_fields(guid, &fields, true) {
                            aura_events.push(SessionEvent::AuraUpdate(update));
                        }
                    }
                    let mut mask = descriptor.translate(fields).into_created(object_type);
                    mask.place_movement_values(object_type, movement.position, rotation);
                    self.objects.insert(guid, descriptor);
                    Some(Object::Create {
                        guid,
                        object_type,
                        movement,
                        mask,
                        spawned,
                    })
                }
                ObjectUpdate::Values { guid, fields } => {
                    if matches!(
                        self.objects.get(&guid)?.kind,
                        ObjectType::Player | ObjectType::Unit
                    ) {
                        if let Some(update) = self.aura_fields(guid, &fields, false) {
                            aura_events.push(SessionEvent::AuraUpdate(update));
                        }
                    }
                    let mask = self.objects.get_mut(&guid)?.translate(fields);
                    Some(Object::Values { guid, mask })
                }
                ObjectUpdate::Movement { guid, pose } => Some(Object::Movement {
                    guid,
                    movement: movement(*pose),
                }),
                ObjectUpdate::OutOfRange(guids) => {
                    for guid in &guids {
                        self.objects.remove(guid);
                        self.auras.remove(guid);
                    }
                    Some(Object::OutOfRange { guids })
                }
                ObjectUpdate::Near(guids) => Some(Object::Near { guids }),
                ObjectUpdate::Destroy(_) => None, // A destroy is a separate packet.
            })
            .collect();
        let mut events = crate::events::decode_objects(objects);
        events.extend(aura_events);
        events
    }

    fn aura_fields(
        &mut self,
        guid: u64,
        fields: &[(u16, u32)],
        all: bool,
    ) -> Option<crate::messages::AuraUpdate> {
        if !UnitAuras::has_fields(fields) {
            return None;
        }
        self.auras
            .entry(guid)
            .or_default()
            .fields(guid, fields, all)
    }

    pub(crate) fn aura_timing(
        &mut self,
        opcode: u16,
        body: &[u8],
        player: u64,
    ) -> io::Result<Option<Vec<SessionEvent>>> {
        let Some((guid, timing)) = read_timing(opcode, body, player)? else {
            return Ok(None);
        };
        let event = self.auras.entry(guid).or_default().timing(guid, timing);
        Ok(Some(
            event.into_iter().map(SessionEvent::AuraUpdate).collect(),
        ))
    }
}

impl Descriptor {
    fn translate(&mut self, raw: Vec<(u16, u32)>) -> ObjectFields {
        let mut pairs = Vec::with_capacity(raw.len());
        let mut changed_gameobject_bytes = false;
        const TBC_PVP_ACTIVE: u32 = 0x1000;
        const PVP_DESIRED: u32 = 0x200;
        const COMPAT_PVP_TIMER: u32 = 0x0004_0000;
        let mut changed_unit_pvp = false;
        let mut changed_player_flags = false;
        let old_player_flags = self.player_flags;
        let old_cooldown = self.voluntary_pvp_cooldown;
        let unit = matches!(self.kind, ObjectType::Player | ObjectType::Unit);
        for (index, value) in raw {
            if self.kind == ObjectType::Player && (0xf4..=0x157).contains(&index) {
                let slot_word = index - 0xf4;
                let base = field::FIELD_PLAYER_QUEST_LOG_1_1
                    + (slot_word / 4) * field::QUEST_LOG_SLOT_FIELDS;
                match slot_word % 4 {
                    0 => pairs.push((base, value)),
                    1 => pairs.push((base + 1, value)),
                    2 => {
                        let [a, b, c, d] = value.to_le_bytes();
                        pairs.push((base + 2, u32::from(a) | (u32::from(b) << 16)));
                        pairs.push((base + 3, u32::from(c) | (u32::from(d) << 16)));
                    }
                    _ => pairs.push((base + 4, value)),
                }
                continue;
            }
            let mapped = if index < 6 {
                Some(index)
            } else {
                let offset = index - 6;
                match self.kind {
                    ObjectType::Player if index >= 0xea => player_field(index - 0xea),
                    ObjectType::Player | ObjectType::Unit => unit_field(offset),
                    ObjectType::GameObject => match offset {
                        0..=3 => Some(index),
                        8 | 15 | 17 | 18 => {
                            let byte = match offset {
                                8 => 0,
                                15 => 1,
                                17 => 2,
                                _ => 3,
                            };
                            self.gameobject_bytes[byte] = value as u8;
                            changed_gameobject_bytes = true;
                            None
                        }
                        13 => Some(field::FIELD_GAMEOBJECT_DYNAMIC),
                        14 => Some(field::FIELD_GAMEOBJECT_FACTION),
                        16 => Some(field::FIELD_GAMEOBJECT_LEVEL),
                        _ => None,
                    },
                    ObjectType::DynamicObject => match offset {
                        0..=4 => Some(index),
                        9 => Some(field::FIELD_DYNAMICOBJECT_CASTTIME),
                        _ => None,
                    },
                    ObjectType::Corpse => match offset {
                        0..=3 => Some(index),
                        8..=32 => Some(index - 4),
                        _ => None,
                    },
                    ObjectType::Item | ObjectType::Container => match offset {
                        0..=48 => Some(index),
                        49..=50 => Some(field::FIELD_ITEM_PROPERTY_SEED + offset - 49),
                        52..=53 => Some(field::FIELD_ITEM_DURABILITY + offset - 52),
                        54..=127 if self.kind == ObjectType::Container => {
                            Some(field::ITEM_END + offset - 54)
                        }
                        _ => None,
                    },
                    ObjectType::Object => None,
                }
            };
            match mapped {
                Some(field::FIELD_UNIT_FLAGS) if unit => {
                    self.unit_flags = value;
                    changed_unit_pvp = true;
                    pairs.push((field::FIELD_UNIT_FLAGS, value));
                }
                Some(field::FIELD_UNIT_BYTES_2) if unit => {
                    self.unit_bytes_2 = value;
                    changed_unit_pvp = true;
                }
                Some(field::FIELD_PLAYER_FLAGS) if self.kind == ObjectType::Player => {
                    self.player_flags = value;
                    changed_player_flags = true;
                }
                Some(dst) => pairs.push((dst, value)),
                None => {}
            }
        }
        if changed_unit_pvp || changed_player_flags {
            // The 8606 byte is a debuff limit (40 for players), so it cannot be
            // forwarded to shared consumers as the 12340 PvP flag byte.
            let pvp = u32::from(self.unit_flags & TBC_PVP_ACTIVE != 0);
            let contested = u32::from(self.player_flags & 0x0000_0100 != 0) << 1;
            let ffa = u32::from(self.player_flags & 0x0000_0080 != 0) << 2;
            let sanctuary = u32::from(self.player_flags & 0x0001_0000 != 0) << 3;
            let flags = (pvp | contested | ffa | sanctuary) << 8;
            pairs.push((
                field::FIELD_UNIT_BYTES_2,
                (self.unit_bytes_2 & !0xff00) | flags,
            ));
        }
        if self.kind == ObjectType::Player {
            // Build 8606 predates the explicit timer bit. The desired-on to desired-off
            // edge starts a local display countdown while the server still flags the player.
            let desired = self.player_flags & PVP_DESIRED != 0;
            if desired || self.unit_flags & TBC_PVP_ACTIVE == 0 {
                self.voluntary_pvp_cooldown = false;
            } else if old_player_flags & PVP_DESIRED != 0 {
                self.voluntary_pvp_cooldown = true;
            }
            if changed_player_flags || old_cooldown != self.voluntary_pvp_cooldown {
                let timer = if self.voluntary_pvp_cooldown {
                    COMPAT_PVP_TIMER
                } else {
                    0
                };
                pairs.push((field::FIELD_PLAYER_FLAGS, self.player_flags | timer));
            }
        }
        if changed_gameobject_bytes {
            pairs.push((
                field::FIELD_GAMEOBJECT_BYTES_1,
                u32::from_le_bytes(self.gameobject_bytes),
            ));
        }
        ObjectFields::from_pairs(&pairs)
    }
}

fn unit_field(offset: u16) -> Option<u16> {
    Some(match offset {
        0..=3 => 6 + offset,
        4..=11 => field::FIELD_UNIT_CHARMEDBY + offset - 4,
        14..=15 => field::FIELD_UNIT_CHANNEL_OBJECT + offset - 14,
        16..=21 => field::FIELD_UNIT_HEALTH + offset - 16,
        22..=27 => field::FIELD_UNIT_MAXHEALTH + offset - 22,
        28..=29 => field::FIELD_UNIT_LEVEL + offset - 28,
        30 => field::FIELD_UNIT_BYTES_0,
        40..=41 => field::FIELD_UNIT_FLAGS + offset - 40,
        0x8c..=0x9e => field::FIELD_UNIT_AURASTATE + offset - 0x8c,
        0x9f => field::FIELD_UNIT_CHANNEL_SPELL,
        0xa0..=0xa3 => field::FIELD_UNIT_MOD_CAST_SPEED + offset - 0xa0,
        0xa4 => field::FIELD_TBC_UNIT_TRAINING_POINTS,
        0xa5..=0xe2 => field::FIELD_UNIT_STAT0 + offset - 0xa5,
        _ => return None,
    })
}

fn player_field(offset: u16) -> Option<u16> {
    if offset <= 9 {
        return Some(field::UNIT_END + offset);
    }
    // Each of the 19 visible slots carries an item entry followed by enchant IDs and properties.
    if (0x70..0x1a0).contains(&offset) {
        let slot = (offset - 0x70) / 16;
        let word = (offset - 0x70) % 16;
        if word == 0 {
            return Some(field::FIELD_PLAYER_VISIBLE_ITEM_1_ENTRYID + 2 * slot);
        }
    }
    match offset {
        0x19e => Some(field::FIELD_PLAYER_CHOSEN_TITLE),
        0x1a0..=0x1cd => Some(field::FIELD_PLAYER_INV_SLOT_HEAD + offset - 0x1a0),
        0x1ce..=0x1ed => Some(field::FIELD_PLAYER_PACK_SLOT_1 + offset - 0x1ce),
        0x1ee..=0x225 => Some(field::FIELD_PLAYER_BANK_SLOT_1 + offset - 0x1ee),
        0x226..=0x233 => Some(field::FIELD_PLAYER_BANK_BAG_SLOT_1 + offset - 0x226),
        0x234..=0x24b => Some(field::FIELD_PLAYER_VENDORBUYBACK_SLOT_1 + offset - 0x234),
        0x24c..=0x28b => Some(field::FIELD_PLAYER_KEYRING_SLOT_1 + offset - 0x24c),
        0x2b2..=0x2b3 => Some(field::FIELD_PLAYER_KNOWN_TITLES + offset - 0x2b2),
        0x2b4 => Some(field::FIELD_PLAYER_XP),
        0x2b5 => Some(field::FIELD_PLAYER_NEXT_LEVEL_XP),
        0x2b6..=0x435 => Some(field::FIELD_PLAYER_SKILL_INFO_1_1 + offset - 0x2b6),
        0x436 => Some(field::FIELD_PLAYER_CHARACTER_POINTS1),
        0x437 => Some(field::FIELD_PLAYER_CHARACTER_POINTS2),
        // Both builds keep block through shield block in the same order.
        0x43a..=0x449 => Some(field::FIELD_PLAYER_BLOCK_PERCENTAGE + offset - 0x43a),
        0x44a..=0x4c9 => Some(field::FIELD_PLAYER_EXPLORED_ZONES_1 + offset - 0x44a),
        0x4ca => Some(field::FIELD_PLAYER_REST_STATE_EXPERIENCE),
        0x4cb => Some(field::FIELD_PLAYER_FIELD_COINAGE),
        0x4e5 => Some(field::FIELD_PLAYER_AMMO_ID),
        0x4e6 => Some(field::FIELD_PLAYER_SELF_RES_SPELL),
        0x4e8..=0x4f3 => Some(field::FIELD_PLAYER_BUYBACK_PRICE_1 + offset - 0x4e8),
        0x4f4..=0x4ff => Some(field::FIELD_PLAYER_BUYBACK_TIMESTAMP_1 + offset - 0x4f4),
        0x500..=0x503 => Some(field::FIELD_PLAYER_FIELD_KILLS + offset - 0x500),
        0x505 => Some(field::FIELD_PLAYER_WATCHED_FACTION_INDEX),
        0x506..=0x51d => Some(field::FIELD_PLAYER_COMBAT_RATING_1 + offset - 0x506),
        // 8606 stores six words per team. The shared view has a type word after the id.
        0x51e..=0x52f => {
            let word = offset - 0x51e;
            let slot = word / 6;
            let index = [0, 2, 3, 4, 5, 6][usize::from(word % 6)];
            Some(field::FIELD_PLAYER_FIELD_ARENA_TEAM_INFO_1_1 + slot * 7 + index)
        }
        0x530 => Some(field::FIELD_PLAYER_FIELD_HONOR_CURRENCY),
        0x531 => Some(field::FIELD_PLAYER_FIELD_ARENA_CURRENCY),
        0x534 => Some(field::FIELD_PLAYER_MAX_LEVEL),
        _ => None,
    }
}

fn read_rotation(fields: &[(u16, u32)]) -> Option<[f32; 4]> {
    let mut quaternion = [0.0; 4];
    for &(index, bits) in fields {
        if (10..14).contains(&index) {
            quaternion[usize::from(index - 10)] = f32::from_bits(bits);
        }
    }
    (quaternion.iter().all(|v| v.is_finite()) && quaternion.iter().any(|&v| v != 0.0))
        .then_some(quaternion)
}

fn movement(pose: Pose) -> MovementBlock {
    let mut block = MovementBlock {
        position: pose
            .position
            .map(|[x, y, z, facing]| (Vector3d { x, y, z }, facing)),
        mover: None,
        speeds: None,
        transport_progress: pose.transport_progress,
        transport: None,
        spline: None,
        vehicle: None,
        attack_target: pose.attack_target,
    };
    if let Some(motion) = pose.motion {
        block.mover = Some(MoverState {
            // The 8606 bits used by the shared mover have the same positions as 12340.
            flags: motion.flags,
            pitch: motion.pitch.unwrap_or(0.0),
            flags2: 0,
        });
        let [walk, run, run_back, swim, swim_back, flight, flight_back, turn] = motion.speeds;
        block.speeds = Some([
            walk,
            run,
            run_back,
            swim,
            swim_back,
            flight,
            flight_back,
            turn,
            0.0,
        ]);
        block.transport = motion.transport.map(TransportPose::from);
        block.spline = motion.spline.and_then(create_spline);
    }
    block
}

fn create_spline(spline: Spline) -> Option<CreateSpline> {
    let [head, path @ .., tail] = spline.nodes.as_slice() else {
        return None;
    };
    let flying = spline.flags & 0x200 != 0;
    let cyclic = spline.flags & 0x100000 != 0;
    if path.len() < 2 {
        return None;
    }
    Some(CreateSpline {
        path: path.to_vec(),
        phantoms: [*head, *tail],
        id: spline.id,
        time_passed_ms: spline.elapsed_ms,
        duration_ms: spline.duration_ms,
        flying,
        cyclic,
        enter_cycle: spline.flags & 0x200000 != 0,
        duration_mods: [1.0; 2],
        run_mode: spline.flags & 0x100 != 0,
        arc: None,
        facing_fixed: false,
        falling: spline.flags & 0x2 != 0,
        final_facing: spline.facing,
        catmull_rom: flying,
    })
}

#[cfg(test)]
#[test]
fn tbc_pvp_flag_survives_sparse_unit_bytes_updates_until_cleared() {
    let mut descriptor = Descriptor {
        kind: ObjectType::Player,
        gameobject_bytes: [0; 4],
        unit_flags: 0,
        unit_bytes_2: 0,
        player_flags: 0,
        voluntary_pvp_cooldown: false,
    };
    assert_eq!(
        descriptor
            .translate(vec![(0x28 + 6, 0x1008)])
            .unit_byte2_flags(),
        1,
    );
    let fields = descriptor.translate(vec![(0xcb + 6, 0x0303_2801)]);
    assert_eq!(fields.unit_byte2_flags(), 1);
    assert_eq!(fields.unit_sheath_state(), Some(1));
    assert_eq!(fields.unit_pet_flags(), 3);
    assert_eq!(fields.unit_shapeshift_form(), 3);
    assert_eq!(
        descriptor
            .translate(vec![(6 + 0xe4 + 2, 0x0001_0180)])
            .unit_byte2_flags(),
        0xf,
    );
    assert_eq!(
        descriptor.translate(vec![(0x28 + 6, 8)]).unit_byte2_flags(),
        0xe,
    );
    assert_eq!(
        descriptor
            .translate(vec![(6 + 0xe4 + 2, 0)])
            .unit_byte2_flags(),
        0,
    );
}

#[cfg(test)]
#[test]
fn tbc_pvp_cooldown_follows_the_voluntary_disable_edge() {
    const UNIT_FLAGS: u16 = 6 + 0x28;
    const PLAYER_FLAGS: u16 = 6 + 0xe4 + 2;
    let mut descriptor = Descriptor {
        kind: ObjectType::Player,
        gameobject_bytes: [0; 4],
        unit_flags: 0,
        unit_bytes_2: 0,
        player_flags: 0,
        voluntary_pvp_cooldown: false,
    };
    let forced = descriptor.translate(vec![(UNIT_FLAGS, 0x1000), (PLAYER_FLAGS, 0x8)]);
    assert_eq!(forced.player_flags(), 0x8);
    let enabled = descriptor.translate(vec![(PLAYER_FLAGS, 0x208)]);
    assert_eq!(enabled.player_flags(), 0x208);
    let disabled = descriptor.translate(vec![(PLAYER_FLAGS, 0x8)]);
    assert_eq!(disabled.player_flags(), 0x40008);
    let afk_change = descriptor.translate(vec![(PLAYER_FLAGS, 0x0a)]);
    assert_eq!(afk_change.player_flags(), 0x4000a);
    let expired = descriptor.translate(vec![(UNIT_FLAGS, 0)]);
    assert_eq!(expired.player_flags(), 0x0a);
}

#[test]
fn tbc_self_res_spell_survives_death_and_clears_on_use() {
    const SELF_RES: u16 = 6 + 0xe4 + 0x4e6;
    let mut descriptor = Descriptor {
        kind: ObjectType::Player,
        gameobject_bytes: [0; 4],
        unit_flags: 0,
        unit_bytes_2: 0,
        player_flags: 0,
        voluntary_pvp_cooldown: false,
    };
    let mut dead = descriptor.translate(vec![(SELF_RES - 1, 42), (SELF_RES, 3026)]);
    assert_eq!(dead.player_self_res_spell(), Some(3026));
    let spent = descriptor.translate(vec![(SELF_RES, 0)]);
    dead.merge(spent);
    assert_eq!(dead.player_self_res_spell(), None);
}

#[test]
fn tbc_exploration_and_rest_do_not_overlap_money() {
    assert_eq!(
        player_field(0x4c9),
        Some(field::FIELD_PLAYER_EXPLORED_ZONES_1 + 127)
    );
    assert_eq!(
        player_field(0x4ca),
        Some(field::FIELD_PLAYER_REST_STATE_EXPERIENCE)
    );
    assert_eq!(player_field(0x4cb), Some(field::FIELD_PLAYER_FIELD_COINAGE));
}

#[test]
fn tbc_combat_percentages_keep_their_indices() {
    assert_eq!(
        player_field(0x43f),
        Some(field::FIELD_PLAYER_CRIT_PERCENTAGE)
    );
    assert_eq!(
        player_field(0x442),
        Some(field::FIELD_PLAYER_SPELL_CRIT_PERCENTAGE1)
    );
    assert_eq!(player_field(0x449), Some(field::FIELD_PLAYER_SHIELD_BLOCK));
}

#[test]
fn tbc_arena_slots_end_before_the_currency_fields() {
    for slot in 0..3 {
        let source = 0x51e + slot * 6;
        let dest = field::FIELD_PLAYER_FIELD_ARENA_TEAM_INFO_1_1 + slot * 7;
        assert_eq!(player_field(source), Some(dest));
        assert_eq!(player_field(source + 1), Some(dest + 2));
        assert_eq!(player_field(source + 5), Some(dest + 6));
    }
    assert_eq!(
        player_field(0x530),
        Some(field::FIELD_PLAYER_FIELD_HONOR_CURRENCY)
    );
    assert_eq!(
        player_field(0x531),
        Some(field::FIELD_PLAYER_FIELD_ARENA_CURRENCY)
    );
    assert_eq!(
        player_field(0x503),
        Some(field::FIELD_PLAYER_FIELD_LIFETIME_HONORABLE_KILLS)
    );
}
