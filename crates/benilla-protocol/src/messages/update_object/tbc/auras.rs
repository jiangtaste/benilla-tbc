//! Build 8606 streams aura slots as sparse unit fields and sends their timers separately.

use std::io;
use std::time::{Duration, Instant};

use crate::messages::{
    AuraRecord, AuraUpdate, AURA_UPDATE_EFF_INDEX_MASK, AURA_UPDATE_FLAG_CANCELABLE,
    AURA_UPDATE_FLAG_DURATION, AURA_UPDATE_FLAG_HARMFUL, AURA_UPDATE_FLAG_SELF_CAST,
};
use crate::wire::{read_i32_le, read_packed_guid, read_u32_le, read_u8};

const SLOT_COUNT: usize = 56;
const FIRST_DEBUFF: usize = 40;
const SPELLS: u16 = 0x30;
const FLAGS: u16 = SPELLS + SLOT_COUNT as u16;
const LEVELS: u16 = FLAGS + (SLOT_COUNT / 4) as u16;
const APPLICATIONS: u16 = LEVELS + (SLOT_COUNT / 4) as u16;
const AURA_END: u16 = APPLICATIONS + (SLOT_COUNT / 4) as u16;

const UPDATE_DURATION: u16 = 0x0137;
const EXTRA_INFO: u16 = 0x03a4;
const EXTRA_INFO_NEED_UPDATE: u16 = 0x03a5;
const CLEAR_EXTRA_INFO: u16 = 0x03a6;

#[derive(Clone, Copy)]
struct Timer {
    full_ms: u32,
    expires: Instant,
}

impl Timer {
    fn new(full_ms: u32, remaining_ms: u32, now: Instant) -> Self {
        Self {
            full_ms,
            expires: now + Duration::from_millis(u64::from(remaining_ms)),
        }
    }

    fn remaining(self, now: Instant) -> (u32, u32) {
        let remaining = self.expires.saturating_duration_since(now).as_millis() as u32;
        (self.full_ms, remaining)
    }
}

#[derive(Clone, Copy)]
struct Extra {
    spell: u32,
    caster: u64,
    timer: Option<Timer>,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    spell: u32,
    flags: u8,
    level: u8,
    applications: u8,
    timer: Option<Timer>,
    extra: Option<Extra>,
}

pub(super) struct UnitAuras {
    slots: [Slot; SLOT_COUNT],
}

impl Default for UnitAuras {
    fn default() -> Self {
        Self {
            slots: [Slot::default(); SLOT_COUNT],
        }
    }
}

impl UnitAuras {
    pub(super) fn has_fields(fields: &[(u16, u32)]) -> bool {
        fields
            .iter()
            .any(|(index, _)| (SPELLS..AURA_END).contains(index))
    }

    pub(super) fn fields(
        &mut self,
        unit: u64,
        fields: &[(u16, u32)],
        all: bool,
    ) -> Option<AuraUpdate> {
        let mut changed = [false; SLOT_COUNT];
        for &(index, value) in fields {
            if (SPELLS..FLAGS).contains(&index) {
                let index = usize::from(index - SPELLS);
                let slot = &mut self.slots[index];
                if slot.spell != value {
                    if slot.spell != 0 {
                        slot.timer = None;
                    }
                    if slot.extra.is_some_and(|extra| extra.spell != value) {
                        slot.extra = None;
                    }
                    slot.spell = value;
                    changed[index] = true;
                }
            } else if (FLAGS..AURA_END).contains(&index) {
                let offset = usize::from(index - FLAGS);
                let start = (offset % (SLOT_COUNT / 4)) * 4;
                let column = offset / (SLOT_COUNT / 4);
                for (lane, byte) in value.to_le_bytes().into_iter().enumerate() {
                    let index = start + lane;
                    let slot = &mut self.slots[index];
                    let field = match column {
                        0 => &mut slot.flags,
                        1 => &mut slot.level,
                        _ => &mut slot.applications,
                    };
                    if *field != byte {
                        *field = byte;
                        changed[index] |= slot.spell != 0;
                    }
                }
            }
        }
        self.update(unit, all, changed)
    }

    pub(super) fn timing(&mut self, unit: u64, timing: Timing) -> Option<AuraUpdate> {
        let mut changed = [false; SLOT_COUNT];
        let now = Instant::now();
        match timing {
            Timing::Own { slot, remaining_ms } => {
                let index = usize::from(slot);
                let aura = self.slots.get_mut(index)?;
                aura.timer =
                    (remaining_ms != 0).then(|| Timer::new(remaining_ms, remaining_ms, now));
                changed[index] = aura.spell != 0;
            }
            Timing::Extra {
                slot,
                spell,
                caster,
                full_ms,
                remaining_ms,
            } => {
                let index = usize::from(slot);
                let aura = self.slots.get_mut(index)?;
                let timer = (full_ms > 0).then(|| Timer::new(full_ms as u32, remaining_ms, now));
                aura.extra = Some(Extra {
                    spell,
                    caster,
                    timer,
                });
                changed[index] = aura.spell == spell;
            }
            Timing::Clear { spell } => {
                for (index, aura) in self.slots.iter_mut().enumerate() {
                    if aura.extra.is_some_and(|extra| extra.spell == spell) {
                        aura.extra = None;
                        changed[index] = aura.spell == spell;
                    }
                }
            }
        }
        self.update(unit, false, changed)
    }

    fn update(&self, unit: u64, all: bool, changed: [bool; SLOT_COUNT]) -> Option<AuraUpdate> {
        let now = Instant::now();
        let slots: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let record = slot.record(index, now);
                (if all {
                    record.is_some()
                } else {
                    changed[index]
                })
                .then_some((index as u8, record))
            })
            .collect();
        (!slots.is_empty()).then_some(AuraUpdate { unit, all, slots })
    }
}

impl Slot {
    fn record(&self, index: usize, now: Instant) -> Option<AuraRecord> {
        let live_flags =
            AURA_UPDATE_EFF_INDEX_MASK | AURA_UPDATE_FLAG_SELF_CAST | AURA_UPDATE_FLAG_CANCELABLE;
        let mut flags = self.flags & live_flags;
        if self.spell == 0 || flags & AURA_UPDATE_EFF_INDEX_MASK == 0 {
            return None;
        }
        if index >= FIRST_DEBUFF {
            flags |= AURA_UPDATE_FLAG_HARMFUL;
        }
        let extra = self.extra.filter(|extra| extra.spell == self.spell);
        let duration_ms = extra
            .and_then(|extra| extra.timer)
            .or(self.timer)
            .map(|timer| timer.remaining(now));
        if duration_ms.is_some() {
            flags |= AURA_UPDATE_FLAG_DURATION;
        }
        let caster = (flags & AURA_UPDATE_FLAG_SELF_CAST == 0)
            .then_some(extra.map_or(0, |extra| extra.caster));
        Some(AuraRecord {
            spell_id: self.spell,
            flags,
            level: self.level,
            stacks: self.applications.saturating_add(1),
            caster,
            duration_ms,
        })
    }
}

pub(super) enum Timing {
    Own {
        slot: u8,
        remaining_ms: u32,
    },
    Extra {
        slot: u8,
        spell: u32,
        caster: u64,
        full_ms: i32,
        remaining_ms: u32,
    },
    Clear {
        spell: u32,
    },
}

pub(super) fn read_timing(
    opcode: u16,
    mut body: &[u8],
    player: u64,
) -> io::Result<Option<(u64, Timing)>> {
    let packet = match opcode {
        UPDATE_DURATION => (
            player,
            Timing::Own {
                slot: read_u8(&mut body)?,
                remaining_ms: read_u32_le(&mut body)?,
            },
        ),
        EXTRA_INFO | EXTRA_INFO_NEED_UPDATE => {
            let target = read_packed_guid(&mut body)?;
            let timing = Timing::Extra {
                slot: read_u8(&mut body)?,
                spell: read_u32_le(&mut body)?,
                caster: player,
                full_ms: read_i32_le(&mut body)?,
                remaining_ms: read_u32_le(&mut body)?,
            };
            (target, timing)
        }
        CLEAR_EXTRA_INFO => (
            read_packed_guid(&mut body)?,
            Timing::Clear {
                spell: read_u32_le(&mut body)?,
            },
        ),
        _ => return Ok(None),
    };
    Ok(Some(packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_received_before_fields_survives_and_debuff_stacks_are_one_based() {
        let mut auras = UnitAuras::default();
        assert!(auras
            .timing(
                42,
                Timing::Extra {
                    slot: 40,
                    spell: 123,
                    caster: 77,
                    full_ms: 15_000,
                    remaining_ms: 12_000,
                }
            )
            .is_none());
        let packet = auras
            .fields(
                42,
                &[
                    (SPELLS + 40, 123),
                    (FLAGS + 10, 1),
                    (LEVELS + 10, 29),
                    (APPLICATIONS + 10, 2),
                ],
                true,
            )
            .unwrap();
        assert!(packet.all);
        let (slot, record) = packet.slots[0];
        assert_eq!(slot, 40);
        let record = record.unwrap();
        assert!(record.is_harmful());
        assert_eq!(
            (record.stacks, record.level, record.caster),
            (3, 29, Some(77))
        );
        let (full, left) = record.duration_ms.unwrap();
        assert_eq!(full, 15_000);
        assert!((11_900..=12_000).contains(&left));
        let packet = auras.fields(42, &[(SPELLS + 40, 0)], false).unwrap();
        assert_eq!(packet.slots, [(40, None)]);
    }
}
