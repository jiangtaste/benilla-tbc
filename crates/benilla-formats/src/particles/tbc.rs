//! 8606 stores ten flat emission tracks and three inline lifetime samples per emitter.

use super::*;
use anyhow::ensure;

const STRIDE: usize = 0x1f8;

pub(super) fn parse(model: &M2Model) -> Result<Vec<ParticleEmitterDef>> {
    let bytes = model.bytes();
    let (count, base) = model.particle_emitters();
    if count == 0 {
        return Ok(Vec::new());
    }
    ensure!(count <= 256, "too many 8606 particle emitters");
    let records = base
        .checked_add(count * STRIDE)
        .and_then(|end| bytes.get(base..end))
        .ok_or_else(|| anyhow::anyhow!("truncated 8606 particle records"))?;

    let mut slots = model
        .sequences
        .iter()
        .enumerate()
        .map(|(index, seq)| SeqSlot {
            index,
            band: (seq.start, seq.end),
            looping: seq.flags & 1 == 0,
        })
        .collect::<Vec<_>>();
    if slots.is_empty() {
        slots.push(SeqSlot {
            index: 0,
            band: (0, u32::MAX),
            looping: true,
        });
    }

    records
        .chunks_exact(STRIDE)
        .enumerate()
        .map(|(index, row)| {
            let start = base + index * STRIDE;
            let track = |off| model.tbc_particle_track(start + off, false);
            let params = [
                track(0x34)?,
                track(0x50)?,
                track(0x6c)?,
                track(0x88)?,
                track(0xa4)?,
                track(0xc0)?,
                track(0xf8)?,
                track(0x114)?,
                track(0x130)?,
            ];
            let rate = track(0xdc)?;
            let enabled = model.tbc_particle_track(start + 0x1dc, true)?;
            let blend = row[0x28];
            let flags = le_u32(row, 4);
            let tiles = match (le_u16(row, 0x30), le_u16(row, 0x32)) {
                (r, c) if r.is_power_of_two() && c.is_power_of_two() => (r, c),
                _ => (1, 1),
            };
            let model_path = |at| {
                let len = le_u32(row, at) as usize;
                let start = le_u32(row, at + 4) as usize;
                let raw = bytes.get(start..start.checked_add(len)?)?;
                let path = String::from_utf8_lossy(raw);
                let path = path.trim_end_matches('\0');
                (!path.is_empty()).then(|| path.to_owned())
            };
            let texture = model
                .textures
                .get(usize::from(le_u16(row, 0x16)))
                .map(|t| t.filename.string.to_string_lossy())
                .filter(|s| !s.is_empty())
                .map(|s| s.into_owned());
            Ok(ParticleEmitterDef {
                color_index: le_u16(row, 0x2a),
                flags,
                position: le_vec3(row, 8),
                bone: le_u16(row, 0x14),
                shape: shape_of(row[0x29]),
                spline: None,
                geometry_model: model_path(0x18),
                recursion_model: model_path(0x20),
                blend: blend_of(blend),
                lit: lit_of(flags, blend),
                texture,
                tile_rows: tiles.0,
                tile_cols: tiles.1,
                timing: EmitTiming::bake(&rate, &enabled, &slots, &model.global_sequences),
                params: EmitParams::bake(
                    std::array::from_fn(|i| &params[i]),
                    &slots,
                    &model.global_sequences,
                ),
                lifespan_vary: 0.0,
                rate_vary: 0.0,
                scale_vary: [0.0; 2],
                // The legacy tail, spin and follow parameters need their own mappings.
                tail_time: 0.0,
                drag: 0.0,
                inherit_scale: 1.0,
                twinkle_speed: 0.0,
                twinkle_percent: 1.0,
                twinkle_min: 0.0,
                twinkle_max: 0.0,
                base_spin: 0.0,
                base_spin_vary: 0.0,
                spin: 0.0,
                spin_vary: 0.0,
                angular_velocity_min: [0.0; 3],
                angular_velocity_max: [0.0; 3],
                follow_speed1: 0.0,
                follow_scale1: 0.0,
                follow_speed2: 0.0,
                follow_scale2: 0.0,
                over_life: lifetime(row),
            })
        })
        .collect()
}

fn lifetime(row: &[u8]) -> OverLife {
    let mid = le_f32(row, 0x14c);
    let mid = if mid > 0.0 && mid < 1.0 { mid } else { 0.5 };
    let times = vec![0.0, mid, 1.0];
    let bgra = (0..3)
        .map(|i| le_u32(row, 0x150 + 4 * i).to_le_bytes())
        .collect::<Vec<_>>();
    OverLife {
        color: LifeTrack {
            times: times.clone(),
            values: bgra
                .iter()
                .map(|&[b, g, r, _]| [r, g, b].map(f32::from))
                .collect(),
        },
        alpha: LifeTrack {
            times: times.clone(),
            values: bgra
                .iter()
                .map(|pixel| f32::from(pixel[3]) / 255.0)
                .collect(),
        },
        scale: LifeTrack {
            times,
            values: (0..3).map(|i| [le_f32(row, 0x15c + i * 4); 2]).collect(),
        },
        head_cell: LifeTrack::default(),
        tail_cell: LifeTrack::default(),
    }
}
