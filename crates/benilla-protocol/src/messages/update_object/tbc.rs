//! 8606 object stream. Field indices and movement flags remain in their wire version.

mod auras;
mod scene;
pub use scene::SceneUpdates;

use std::io::{self, Read};

use flate2::bufread::ZlibDecoder;

use crate::messages::movement::{classic_flags_from_wire, wire_flag};
use crate::messages::{opcode, JumpInfo, MonsterMoveFacing, RelayVerb, TransportPose};
use crate::wire::{read_array, read_f32_le, read_packed_guid, read_u32_le, read_u64_le, read_u8};

use super::{ObjectFields, ObjectType};

const MAX_UPDATE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct ObjectUpdateBatch {
    pub has_transport: bool,
    pub objects: Vec<ObjectUpdate>,
}

#[derive(Debug, PartialEq)]
pub enum ObjectUpdate {
    Values {
        guid: u64,
        fields: Vec<(u16, u32)>,
    },
    Movement {
        guid: u64,
        pose: Box<Pose>,
    },
    Create {
        guid: u64,
        object_type: ObjectType,
        pose: Box<Pose>,
        fields: Vec<(u16, u32)>,
        spawned: bool,
    },
    OutOfRange(Vec<u64>),
    Near(Vec<u64>),
    Destroy(u64),
}

#[derive(Debug, Default, PartialEq)]
pub struct Pose {
    pub flags: u8,
    /// X, Y, Z and facing, as sent by the server.
    pub position: Option<[f32; 4]>,
    pub motion: Option<UnitMotion>,
    pub attack_target: Option<u64>,
    pub transport_progress: Option<u32>,
}

#[derive(Debug, PartialEq)]
pub struct UnitMotion {
    pub flags: u32,
    pub extra_flags: u8,
    pub timestamp: u32,
    pub transport: Option<Transport>,
    pub pitch: Option<f32>,
    pub fall_time: u32,
    pub jump: Option<[f32; 4]>,
    pub spline_elevation: Option<f32>,
    /// Walk, run, run back, swim, swim back, flight, flight back and turn.
    pub speeds: [f32; 8],
    pub spline: Option<Spline>,
}

#[derive(Debug, PartialEq)]
pub struct Transport {
    pub guid: u64,
    pub local_position: [f32; 4],
    pub time: u32,
}

#[derive(Debug, PartialEq)]
pub struct Spline {
    pub flags: u32,
    pub facing: MonsterMoveFacing,
    pub elapsed_ms: u32,
    pub duration_ms: u32,
    pub id: u32,
    pub nodes: Vec<[f32; 3]>,
    pub destination: [f32; 3],
}

/// Decode 8606 object updates from either the plain or the compressed server message.
pub fn object_updates(op: u16, mut body: &[u8]) -> io::Result<ObjectUpdateBatch> {
    match op {
        opcode::SMSG_UPDATE_OBJECT => read_batch(body),
        opcode::SMSG_COMPRESSED_UPDATE_OBJECT => {
            let length = read_u32_le(&mut body)? as usize;
            if length > MAX_UPDATE_BYTES {
                return Err(invalid(
                    "8606 object update exceeds the decompression limit",
                ));
            }
            let mut decoded = Vec::new();
            ZlibDecoder::new(body)
                .take(length as u64 + 1)
                .read_to_end(&mut decoded)?;
            if decoded.len() != length {
                return Err(invalid(
                    "8606 object update decompressed length differs from header",
                ));
            }
            read_batch(&decoded)
        }
        opcode::SMSG_DESTROY_OBJECT => {
            let guid = read_u64_le(&mut body)?;
            if !body.is_empty() {
                return Err(invalid("trailing bytes in 8606 destroy object"));
            }
            Ok(ObjectUpdateBatch {
                has_transport: false,
                objects: vec![ObjectUpdate::Destroy(guid)],
            })
        }
        _ => Err(invalid("expected an 8606 object update opcode")),
    }
}

fn read_batch(mut body: &[u8]) -> io::Result<ObjectUpdateBatch> {
    let count = read_u32_le(&mut body)? as usize;
    let has_transport = read_u8(&mut body)? != 0;
    if count > body.len() / 3 {
        return Err(invalid("8606 object count exceeds packet length"));
    }
    let objects = (0..count)
        .map(|_| read_object(&mut body))
        .collect::<io::Result<_>>()?;
    if !body.is_empty() {
        return Err(invalid("trailing bytes in 8606 object update"));
    }
    Ok(ObjectUpdateBatch {
        has_transport,
        objects,
    })
}

fn read_object(r: &mut &[u8]) -> io::Result<ObjectUpdate> {
    let ty = read_u8(r)?;
    Ok(match ty {
        0 => ObjectUpdate::Values {
            guid: read_packed_guid(r)?,
            fields: read_fields(r)?,
        },
        1 => ObjectUpdate::Movement {
            guid: read_packed_guid(r)?,
            pose: Box::new(read_pose(r)?),
        },
        2 | 3 => ObjectUpdate::Create {
            guid: read_packed_guid(r)?,
            object_type: ObjectType::from_u8(read_u8(r)?),
            pose: Box::new(read_pose(r)?),
            fields: read_fields(r)?,
            spawned: ty == 3,
        },
        4 | 5 => {
            let count = read_u32_le(r)? as usize;
            if count > r.len() {
                return Err(invalid("8606 GUID count exceeds packet length"));
            }
            let guids = (0..count)
                .map(|_| read_packed_guid(r))
                .collect::<io::Result<_>>()?;
            if ty == 4 {
                ObjectUpdate::OutOfRange(guids)
            } else {
                ObjectUpdate::Near(guids)
            }
        }
        _ => return Err(invalid("unknown 8606 object update type")),
    })
}

fn read_fields(r: &mut &[u8]) -> io::Result<Vec<(u16, u32)>> {
    Ok(ObjectFields::read(r)?.raw_fields().collect())
}

fn floats<const N: usize>(r: &mut &[u8]) -> io::Result<[f32; N]> {
    let mut out = [0.0; N];
    for value in &mut out {
        *value = read_f32_le(r)?;
    }
    Ok(out)
}

fn read_pose(r: &mut &[u8]) -> io::Result<Pose> {
    let flags = read_u8(r)?;
    let mut pose = Pose {
        flags,
        ..Pose::default()
    };
    if flags & 0x20 != 0 {
        let (position, motion) = read_motion(r, true)?;
        pose.position = Some(position);
        pose.motion = Some(motion);
    } else if flags & 0x40 != 0 {
        pose.position = Some(floats(r)?);
    }
    for flag in [0x08, 0x10] {
        if flags & flag != 0 {
            read_array::<4>(r)?;
        }
    }
    if flags & 0x04 != 0 {
        let guid = read_packed_guid(r)?;
        pose.attack_target = (guid != 0).then_some(guid);
    }
    if flags & 0x02 != 0 {
        pose.transport_progress = Some(read_u32_le(r)?);
    }
    Ok(pose)
}

fn read_motion(r: &mut &[u8], in_object: bool) -> io::Result<([f32; 4], UnitMotion)> {
    let flags = read_u32_le(r)?;
    let extra_flags = read_u8(r)?;
    let timestamp = read_u32_le(r)?;
    let position = floats(r)?;
    let transport = (flags & wire_flag::ON_TRANSPORT != 0)
        .then(|| -> io::Result<_> {
            Ok(Transport {
                guid: read_u64_le(r)?,
                local_position: floats(r)?,
                time: read_u32_le(r)?,
            })
        })
        .transpose()?;
    let pitch = (flags & (wire_flag::SWIMMING | wire_flag::FLYING) != 0)
        .then(|| read_f32_le(r))
        .transpose()?;
    let fall_time = read_u32_le(r)?;
    let jump = (flags & wire_flag::FALLING != 0)
        .then(|| floats(r))
        .transpose()?;
    let spline_elevation = (flags & wire_flag::SPLINE_ELEVATION != 0)
        .then(|| read_f32_le(r))
        .transpose()?;
    let speeds = if in_object { floats(r)? } else { [0.0; 8] };
    let spline = (in_object && flags & wire_flag::SPLINE_ENABLED != 0)
        .then(|| read_spline(r))
        .transpose()?;
    Ok((
        position,
        UnitMotion {
            flags,
            extra_flags,
            timestamp,
            transport,
            pitch,
            fall_time,
            jump,
            spline_elevation,
            speeds,
            spline,
        },
    ))
}

/// A same-map teleport order contains a packed mover, a counter and 8606 movement info.
pub(crate) fn teleport(mut body: &[u8]) -> io::Result<crate::SessionEvent> {
    let guid = read_packed_guid(&mut body)?;
    let counter = read_u32_le(&mut body)?;
    let ([x, y, z, orientation], motion) = read_motion(&mut body, false)?;
    Ok(crate::SessionEvent::Teleport {
        guid,
        counter,
        position: [x, y, z],
        orientation,
        transport: motion.transport.map(TransportPose::from),
    })
}

#[cfg(test)]
#[test]
fn same_map_teleport_order_keeps_8606_pose_and_counter() {
    let mut body = vec![1, 5];
    body.extend_from_slice(&4u32.to_le_bytes()); // counter
    body.extend_from_slice(&0u32.to_le_bytes()); // movement flags
    body.push(0); // secondary flags
    body.extend_from_slice(&10u32.to_le_bytes()); // movement time
    for value in [-8949.95f32, -132.493, 83.5312, 1.0] {
        body.extend_from_slice(&value.to_le_bytes());
    }
    body.extend_from_slice(&0u32.to_le_bytes()); // fall time
    assert!(matches!(
        teleport(&body).unwrap(),
        crate::SessionEvent::Teleport {
            guid: 5,
            counter: 4,
            position: [-8949.95, -132.493, 83.5312],
            orientation: 1.0,
            transport: None,
        }
    ));
}

/// Decode the remote player's movement relays that carry a plain 8606 MovementInfo.
pub(crate) fn movement_relay(op: u16, mut body: &[u8]) -> io::Result<Option<crate::SessionEvent>> {
    if !matches!(
        op,
        opcode::MSG_MOVE_START_FORWARD
            | opcode::MSG_MOVE_START_BACKWARD
            | opcode::MSG_MOVE_STOP
            | opcode::MSG_MOVE_START_STRAFE_LEFT
            | opcode::MSG_MOVE_START_STRAFE_RIGHT
            | opcode::MSG_MOVE_STOP_STRAFE
            | opcode::MSG_MOVE_START_TURN_LEFT
            | opcode::MSG_MOVE_START_TURN_RIGHT
            | opcode::MSG_MOVE_STOP_TURN
            | opcode::MSG_MOVE_START_PITCH_UP
            | opcode::MSG_MOVE_START_PITCH_DOWN
            | opcode::MSG_MOVE_STOP_PITCH
            | opcode::MSG_MOVE_SET_RUN_MODE
            | opcode::MSG_MOVE_SET_WALK_MODE
            | opcode::MSG_MOVE_START_ASCEND
            | opcode::MSG_MOVE_STOP_ASCEND
            | opcode::MSG_MOVE_START_DESCEND
            | opcode::MSG_MOVE_TELEPORT
            | opcode::MSG_MOVE_ROOT
            | opcode::MSG_MOVE_UNROOT
            | opcode::MSG_MOVE_HOVER
            | opcode::MSG_MOVE_FEATHER_FALL
            | opcode::MSG_MOVE_WATER_WALK
            | opcode::MSG_MOVE_UPDATE_CAN_FLY
            | opcode::MSG_MOVE_JUMP
            | opcode::MSG_MOVE_FALL_LAND
            | opcode::MSG_MOVE_HEARTBEAT
            | opcode::MSG_MOVE_START_SWIM
            | opcode::MSG_MOVE_STOP_SWIM
            | opcode::MSG_MOVE_SET_FACING
            | opcode::MSG_MOVE_SET_PITCH
    ) {
        return Ok(None);
    }
    let guid = read_packed_guid(&mut body)?;
    let ([x, y, z, orientation], motion) = read_motion(&mut body, false)?;
    if !body.is_empty() {
        return Err(invalid("trailing bytes in 8606 movement relay"));
    }
    Ok(Some(crate::SessionEvent::UnitMove {
        guid,
        position: [x, y, z],
        orientation,
        flags: classic_flags_from_wire(motion.flags),
        pitch: motion.pitch.unwrap_or(0.0),
        time: motion.timestamp,
        verb: RelayVerb::of(op, 0),
        fall_time: motion.fall_time,
        jump: motion
            .jump
            .map(|[zspeed, cos_angle, sin_angle, xy_speed]| JumpInfo {
                zspeed,
                cos_angle,
                sin_angle,
                xy_speed,
            }),
        transport: motion.transport.map(TransportPose::from),
    }))
}

impl From<Transport> for TransportPose {
    fn from(transport: Transport) -> Self {
        let [x, y, z, orientation] = transport.local_position;
        Self {
            guid: transport.guid,
            pos: crate::wire::Vector3d { x, y, z },
            orientation,
            seat: -1,
        }
    }
}

fn read_spline(r: &mut &[u8]) -> io::Result<Spline> {
    let flags = read_u32_le(r)?;
    let facing = match flags & 0x70000 {
        0 => MonsterMoveFacing::None,
        0x10000 => MonsterMoveFacing::Spot(floats(r)?),
        0x20000 => MonsterMoveFacing::Target(read_u64_le(r)?),
        0x40000 => MonsterMoveFacing::Angle(read_f32_le(r)?),
        _ => return Err(invalid("ambiguous 8606 spline facing")),
    };
    let elapsed_ms = read_u32_le(r)?;
    let duration_ms = read_u32_le(r)?;
    let id = read_u32_le(r)?;
    let count = read_u32_le(r)? as usize;
    if r.len() / 12 <= count {
        return Err(invalid("truncated 8606 spline"));
    }
    let nodes = (0..count).map(|_| floats(r)).collect::<io::Result<_>>()?;
    Ok(Spline {
        flags,
        facing,
        elapsed_ms,
        duration_ms,
        id,
        nodes,
        destination: floats(r)?,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
