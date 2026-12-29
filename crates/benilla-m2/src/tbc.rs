//! The 8606 MD20 renderer inputs, using the common model types.

use super::{
    arr, f32_at, get, get_n, md20_version, rd_c3, rd_vec3, read_bounds, read_materials,
    read_textures, read_vertices, records, u16_at, u16s, u32_at, AnimFiles, Error, M2Attachment,
    M2Bone, M2BoneFlags, M2Camera, M2Event, M2EventMarker, M2LightDef, M2Model, M2RawData,
    M2Sequence, M2SplineKey, M2TextureTransform, M2Track, M2Vertex, Result, Skin,
};

/// TBC vertex data and the first embedded view. Animation tracks are independent.
pub struct TbcGeometry {
    pub vertices: Vec<M2Vertex>,
    pub skin: Skin,
}

/// The TBC skeleton and its authored animation sequences.
pub struct TbcAnimation {
    pub bones: Vec<M2Bone>,
    pub sequences: Vec<M2Sequence>,
}

/// Read the 8606 model's 68-byte sequences and 112-byte bones with flat animation tracks.
pub fn parse_tbc_animation(bytes: &[u8]) -> Result<TbcAnimation> {
    check_tbc_version(bytes)?;
    let sequences = records(bytes, 0x1c, 68, |r| {
        Ok(M2Sequence {
            id: u16_at(bytes, r)?,
            sub: u16_at(bytes, r + 2)?,
            start: u32_at(bytes, r + 4)?,
            end: u32_at(bytes, r + 8)?,
            move_speed: f32_at(bytes, r + 12)?,
            flags: u32_at(bytes, r + 16)?,
            frequency: u16_at(bytes, r + 20)?,
            min_replay: u32_at(bytes, r + 24)?,
            max_replay: u32_at(bytes, r + 28)?,
            blend_time: u32_at(bytes, r + 32)?,
            bounds_min: rd_vec3(bytes, r + 36)?,
            bounds_max: rd_vec3(bytes, r + 48)?,
            bounds_radius: f32_at(bytes, r + 60)?,
            variation_next: u16_at(bytes, r + 64)? as i16,
            alias_next: u16_at(bytes, r + 66)?,
        })
    })?;
    let bones = records(bytes, 0x34, 112, |r| {
        Ok(M2Bone {
            key_bone: u16_at(bytes, r)? as i16,
            flags: M2BoneFlags(u32_at(bytes, r + 4)?),
            parent: u16_at(bytes, r + 8)? as i16,
            pivot: rd_c3(bytes, r + 100)?,
            translation: tbc_bone_track(bytes, r + 16, 12, rd_vec3)?,
            rotation: tbc_bone_track(bytes, r + 44, 8, read_tbc_quaternion)?,
            scale: tbc_bone_track(bytes, r + 72, 12, rd_vec3)?,
        })
    })?;
    Ok(TbcAnimation { bones, sequences })
}

fn tbc_bone_track<T>(
    bytes: &[u8],
    at: usize,
    stride: usize,
    read_key: impl FnMut(&[u8], usize) -> Result<T>,
) -> Result<M2Track<T>> {
    let interp = u16_at(bytes, at)?;
    if interp > 1 {
        return Err(Error::UnsupportedInterpolation(interp));
    }
    tbc_track(bytes, at, stride, read_key)
}

fn tbc_track<T>(
    bytes: &[u8],
    at: usize,
    stride: usize,
    mut read_key: impl FnMut(&[u8], usize) -> Result<T>,
) -> Result<M2Track<T>> {
    let interp = u16_at(bytes, at)?;
    let gseq = u16_at(bytes, at + 2)?;
    let ranges = records(bytes, at + 4, 8, |r| {
        Ok((u32_at(bytes, r)?, u32_at(bytes, r + 4)?))
    })?;
    let times = records(bytes, at + 12, 4, |r| u32_at(bytes, r))?;
    let values = records(bytes, at + 20, stride, |r| read_key(bytes, r))?;
    if values.len() != times.len() {
        return Err(Error::MismatchedTrackLengths);
    }
    let keys = times.into_iter().zip(values).collect();
    Ok(M2Track {
        interp,
        gseq,
        ranges,
        keys,
    })
}

pub(crate) fn particle_track(bytes: &[u8], at: usize, enabled: bool) -> Result<M2Track<f32>> {
    if enabled {
        tbc_track(bytes, at, 1, |b, o| Ok(f32::from(get(b, o, 1)?[0] != 0)))
    } else {
        tbc_track(bytes, at, 4, f32_at)
    }
}

fn tbc_camera_track<T: Copy>(
    bytes: &[u8],
    at: usize,
    stride: usize,
    read_key: impl Fn(&[u8], usize) -> Result<T>,
) -> Result<M2Track<M2SplineKey<T>>> {
    let interp = u16_at(bytes, at)?;
    if interp > 3 {
        return Err(Error::UnsupportedInterpolation(interp));
    }
    let spline = interp >= 2;
    tbc_track(
        bytes,
        at,
        if spline { stride * 3 } else { stride },
        |b, offset| {
            let value = read_key(b, offset)?;
            let (in_tan, out_tan) = if spline {
                (
                    read_key(b, offset + stride)?,
                    read_key(b, offset + 2 * stride)?,
                )
            } else {
                (value, value)
            };
            Ok(M2SplineKey {
                value,
                in_tan,
                out_tan,
            })
        },
    )
}

fn read_tbc_quaternion(bytes: &[u8], at: usize) -> Result<[f32; 4]> {
    let mut out = [0.0; 4];
    for (i, component) in out.iter_mut().enumerate() {
        let raw = u16_at(bytes, at + i * 2)? as i16 as i32;
        let signed = if raw < 0 { raw + 32768 } else { raw - 32767 };
        *component = signed as f32 / 32767.0;
    }
    Ok(out)
}

/// Read the 8606 mesh, whose 44-byte view records live inside the M2 file.
pub fn parse_tbc_geometry(bytes: &[u8]) -> Result<TbcGeometry> {
    check_tbc_version(bytes)?;
    let vertices = read_vertices(bytes, 0x44)?;
    let (count, offset) = arr(bytes, 0x4c)?;
    if count == 0 {
        if vertices.is_empty() {
            return Ok(TbcGeometry {
                vertices,
                skin: Skin::default(),
            });
        }
        return Err(Error::InvalidView);
    }
    get_n(bytes, offset, count, 44)?;
    let skin = Skin::parse_profile(bytes, offset)?;
    if skin.triangles().len() % 3 != 0
        || skin
            .indices()
            .iter()
            .any(|&i| usize::from(i) >= vertices.len())
        || skin
            .triangles()
            .iter()
            .any(|&i| usize::from(i) >= skin.indices().len())
    {
        return Err(Error::InvalidView);
    }
    Ok(TbcGeometry { vertices, skin })
}

fn check_tbc_version(bytes: &[u8]) -> Result<()> {
    match md20_version(bytes) {
        Some(260..=263) => Ok(()),
        Some(actual) => Err(Error::UnsupportedTbcVersion(actual)),
        None => Err(Error::NotMd20),
    }
}

/// Adapt a TBC model to the shared mesh, material, and animation representation.
pub fn parse_tbc_model(bytes: Vec<u8>) -> Result<M2Model> {
    let b = &bytes[..];
    let TbcGeometry { vertices, skin } = parse_tbc_geometry(b)?;
    let TbcAnimation { bones, sequences } = parse_tbc_animation(b)?;
    let alpha = |b: &[u8], at| Ok(f32::from(u16_at(b, at)? as i16) / 32767.0);
    let colors = records(b, 0x54, 56, |r| {
        Ok((
            tbc_bone_track(b, r, 12, rd_vec3)?,
            tbc_bone_track(b, r + 28, 2, alpha)?,
        ))
    })?;
    let (color_rgb_tracks, color_alpha_tracks) = colors.into_iter().unzip();
    let transparency_tracks = records(b, 0x64, 28, |r| tbc_bone_track(b, r, 2, alpha))?;
    let texture_transforms = records(b, 0x6c, 84, |r| {
        Ok(M2TextureTransform {
            translation: tbc_bone_track(b, r, 12, rd_vec3)?,
            rotation: tbc_bone_track(b, r + 28, 8, read_tbc_quaternion)?,
            scaling: tbc_bone_track(b, r + 56, 12, rd_vec3)?,
        })
    })?;
    let raw_attachments = records(b, 0x104, 48, |r| {
        Ok((u32_at(b, r)?, u16_at(b, r + 4)?, rd_vec3(b, r + 8)?))
    })?;
    let mut attachments = Vec::new();
    let emitted_at: Vec<_> = raw_attachments
        .iter()
        .map(|&(id, bone, position)| match u16::try_from(id) {
            Ok(id) if usize::from(bone) < bones.len() => {
                let index = u16::try_from(attachments.len()).unwrap_or(0xffff);
                attachments.push(M2Attachment { id, bone, position });
                index
            }
            _ => 0xffff,
        })
        .collect();
    let raw_lookup = u16s(b, 0x10c)?;
    let pivot_attach_z = raw_lookup
        .get(17)
        .and_then(|&i| raw_attachments.get(usize::from(i)))
        .map(|a| a.2[2]);
    let attach_lookup = raw_lookup
        .iter()
        .map(|&i| emitted_at.get(usize::from(i)).copied().unwrap_or(0xffff))
        .collect();
    let (n, ofs) = arr(b, 0xec)?;
    let bounding_triangles = get_n(b, ofs, n, 2)?.to_vec();
    let (n, ofs) = arr(b, 0xf4)?;
    let bounding_vertices = get_n(b, ofs, n, 12)?.to_vec();
    let cameras = records(b, 0x124, 124, |r| {
        Ok(M2Camera {
            camera_type: u32_at(b, r)? as i32,
            fov: f32_at(b, r + 4)?,
            far_clip: f32_at(b, r + 8)?,
            near_clip: f32_at(b, r + 12)?,
            positions: tbc_camera_track(b, r + 16, 12, rd_vec3)?,
            position_base: rd_vec3(b, r + 44)?,
            target: tbc_camera_track(b, r + 56, 12, rd_vec3)?,
            target_base: rd_vec3(b, r + 84)?,
            roll: tbc_camera_track(b, r + 96, 4, f32_at)?,
        })
    })?;
    let events = records(b, 0x114, 44, |r| {
        let ranges = records(b, r + 28, 8, |o| Ok((u32_at(b, o)?, u32_at(b, o + 4)?)))?;
        let times = records(b, r + 36, 4, |o| u32_at(b, o))?;
        Ok(M2Event {
            ident: get(b, r, 4)?.try_into().map_err(|_| Error::Truncated)?,
            data: u32_at(b, r + 4)?,
            bone: u16::try_from(u32_at(b, r + 8)?).unwrap_or(u16::MAX),
            position: rd_vec3(b, r + 12)?,
            gseq: u16_at(b, r + 26)?,
            ranges,
            times,
        })
    })?;
    let event_markers = events
        .iter()
        .filter(|event| usize::from(event.bone) < bones.len())
        .map(|event| M2EventMarker {
            ident: event.ident,
            bone: event.bone,
            position: event.position,
        })
        .collect();
    let lights = records(b, 0x11c, 212, |r| {
        let at = |i: usize| r + 16 + i * 28;
        Ok(M2LightDef {
            light_type: u16_at(b, r)?,
            bone: u16_at(b, r + 2)? as i16,
            position: rd_vec3(b, r + 4)?,
            ambient_color: tbc_bone_track(b, at(0), 12, rd_vec3)?,
            ambient_intensity: tbc_bone_track(b, at(1), 4, f32_at)?,
            diffuse_color: tbc_bone_track(b, at(2), 12, rd_vec3)?,
            diffuse_intensity: tbc_bone_track(b, at(3), 4, f32_at)?,
            attenuation_start: tbc_bone_track(b, at(4), 4, f32_at)?,
            attenuation_end: tbc_bone_track(b, at(5), 4, f32_at)?,
            visibility: tbc_bone_track(b, at(6), 1, |b, o| Ok(f32::from(get(b, o, 1)?[0])))?,
        })
    })?;
    let global_flags = u32_at(b, 0x10)?;
    let dropped = Vec::new();
    Ok(M2Model {
        sequences,
        vertices,
        textures: read_textures(b, 0x5c)?,
        materials: read_materials(b, 0x84)?,
        color_alpha_tracks,
        color_rgb_tracks,
        transparency_tracks,
        transparency_lookup: u16s(b, 0xa4)?,
        texture_unit_lookup: u16s(b, 0x9c)?,
        texture_transforms,
        texture_transform_lookup: u16s(b, 0xac)?,
        global_sequences: records(b, 0x14, 4, |o| u32_at(b, o))?,
        bones,
        cameras,
        camera_lookup: u16s(b, 0x12c)?,
        lights,
        raw_data: M2RawData {
            texture_lookup_table: u16s(b, 0x94)?,
            bounding_triangles,
            bounding_vertices,
        },
        header: read_bounds(b, 0xb4)?,
        pivot_attach_z,
        attachments,
        attach_lookup,
        events,
        event_markers,
        animation_lookup: u16s(b, 0x24)?,
        global_flags,
        texture_combiner_combos: Vec::new(),
        skin,
        dropped,
        bytes,
        anims: AnimFiles::new(),
    })
}

impl M2Model {
    /// The six flat tracks of a build 8606 ribbon, starting at its color track.
    pub fn tbc_ribbon_tracks(&self, at: usize) -> Result<(M2Track<[f32; 3]>, [M2Track<f32>; 5])> {
        let b = self.bytes();
        let color = tbc_track(b, at, 12, rd_vec3)?;
        let alpha = tbc_track(b, at + 28, 2, |b, i| {
            Ok(f32::from(u16_at(b, i)? as i16) / 32767.0)
        })?;
        let above = tbc_track(b, at + 56, 4, f32_at)?;
        let below = tbc_track(b, at + 84, 4, f32_at)?;
        // Four tracks, then three floats and two u16 atlas dimensions.
        let slot = tbc_track(b, at + 128, 2, |b, i| Ok(f32::from(u16_at(b, i)?)))?;
        let visible = particle_track(b, at + 156, true)?;
        Ok((color, [alpha, above, below, slot, visible]))
    }
}
