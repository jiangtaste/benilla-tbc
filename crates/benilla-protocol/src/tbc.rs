//! Build 8606 world-session packets and diagnostic names.

use std::io;

use crate::messages::{self, SecureAddon};
use crate::wire::{read_f32_le, read_u32_le, read_u8};
use crate::Character;

pub use crate::messages::update_object::tbc::{
    object_updates, ObjectUpdate, ObjectUpdateBatch, Pose, SceneUpdates, Spline, Transport,
    UnitMotion,
};

pub const CLIENT_BUILD: u16 = 8606;

/// Name a 2.4.3 world opcode for logging and diagnostics.
pub fn opcode_name(opcode: u16) -> Option<&'static str> {
    messages::tbc_opcode_name(opcode)
}

/// The 8606 login clock carries a packed local realm date and a game speed.
pub(crate) fn login_time_speed(reader: &mut &[u8]) -> io::Result<messages::ServerPacket> {
    let packed = read_u32_le(reader)?;
    let timescale = read_f32_le(reader)?;
    if !reader.is_empty() {
        return Err(invalid("trailing bytes in 8606 login clock"));
    }
    let clock = messages::GameClock::new(packed, 0);
    Ok(messages::ServerPacket::TimeSpeed {
        hours: clock.hours,
        minutes: clock.minutes,
        day_serial: clock.day_serial,
        timescale,
        packed: clock.packed,
        zone: clock.zone,
    })
}

/// Read a 2.4.3 `SMSG_AUTH_CHALLENGE` body, which contains only the server seed.
pub fn world_seed(body: &[u8]) -> io::Result<u32> {
    let seed = body
        .try_into()
        .map_err(|_| invalid("invalid 8606 world challenge length"))?;
    Ok(u32::from_le_bytes(seed))
}

/// Build the unencrypted `CMSG_AUTH_SESSION` body following the world challenge.
pub fn world_auth(
    account: &str,
    client_seed: u32,
    proof: &[u8; 20],
    addons: &[SecureAddon<'_>],
) -> Vec<u8> {
    messages::auth_session(u32::from(CLIENT_BUILD), account, client_seed, proof, addons)
}

/// Decode the complete 8606 roster, including the equipment and first bag slot.
pub fn character_list(mut body: &[u8]) -> io::Result<Vec<Character>> {
    let count = read_u8(&mut body)?;
    let characters = (0..count)
        .map(|_| Character::read_tbc(&mut body))
        .collect::<io::Result<Vec<_>>>()?;
    if !body.is_empty() {
        return Err(invalid("trailing bytes in 8606 character list"));
    }
    Ok(characters)
}

/// The map and spawn coordinates in `SMSG_LOGIN_VERIFY_WORLD`.
#[derive(Debug, PartialEq)]
pub struct WorldEntry {
    pub map: u32,
    pub position: [f32; 3],
    pub facing: f32,
}

pub fn world_entry(mut body: &[u8]) -> io::Result<WorldEntry> {
    if body.len() != 20 {
        return Err(invalid("invalid 8606 world entry length"));
    }
    let map = read_u32_le(&mut body)?;
    let x = read_f32_le(&mut body)?;
    let y = read_f32_le(&mut body)?;
    let z = read_f32_le(&mut body)?;
    let facing = read_f32_le(&mut body)?;
    Ok(WorldEntry {
        map,
        position: [x, y, z],
        facing,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tbc_channel_packets_keep_id_flags_and_terminated_strings() {
        assert_eq!(
            messages::join_channel_with_id(1, true, false, "General", ""),
            b"\x01\0\0\0\x01\0General\0\0"
        );
        assert_eq!(
            messages::join_channel_with_id(0, false, true, "Guild", "key"),
            b"\0\0\0\0\0\x01Guild\0key\0"
        );
        assert_eq!(
            messages::leave_channel_with_id(1, "General"),
            b"\x01\0\0\0General\0"
        );
    }

    #[test]
    fn tbc_login_time_speed_reads_the_eight_byte_clock() {
        let packed = (26u32 << 24) | (11 << 20) | (11 << 14) | (16 << 6) | 47;
        let mut bytes = packed.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(1.0f32 / 60.0).to_le_bytes());
        assert!(matches!(
            login_time_speed(&mut bytes.as_slice()).unwrap(),
            messages::ServerPacket::TimeSpeed {
                hours: 16,
                minutes: 47,
                zone: 0,
                ..
            }
        ));
        bytes.push(0);
        assert!(login_time_speed(&mut bytes.as_slice()).is_err());
    }

    #[test]
    fn tbc_realm_challenge_declares_protocol_five_and_build_8606() {
        let mut packet = Vec::new();
        crate::auth::write_tbc_logon_challenge(&mut packet, "TEST", u32::from_be_bytes(*b"zhCN"))
            .unwrap();
        assert_eq!(&packet[..2], &[0, 5]);
        assert_eq!(
            u16::from_le_bytes([packet[2], packet[3]]) as usize,
            packet.len() - 4
        );
        assert_eq!(&packet[8..13], &[2, 4, 3, 0x9e, 0x21]);
        assert_eq!(&packet[21..25], b"NChz");
        assert_eq!(&packet[33..], b"\x04TEST");
    }

    #[test]
    fn tbc_world_auth_has_no_wrath_fields() {
        assert_eq!(world_seed(&[1, 2, 3, 4]).unwrap(), 0x0403_0201);
        assert!(world_seed(&[0; 40]).is_err());
        let packet = world_auth("TEST", 0x0403_0201, &[0x5a; 20], &[]);
        assert_eq!(
            &packet[..13],
            &[0x9e, 0x21, 0, 0, 0, 0, 0, 0, b'T', b'E', b'S', b'T', 0]
        );
        assert_eq!(&packet[13..17], &[1, 2, 3, 4]);
        assert_eq!(&packet[17..], &[0x5a; 20]);
    }

    #[test]
    fn tbc_roster_consumes_two_records_without_wrath_customization_or_extra_bags() {
        let mut bytes = vec![2];
        for (guid, name, level) in [(17u64, &b"First\0"[..], 0), (29, &b"Second\0"[..], 70)] {
            bytes.extend_from_slice(&guid.to_le_bytes());
            bytes.extend_from_slice(name);
            bytes.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0, level]);
            bytes.extend_from_slice(&[0; 41]); // zone through pet family
            bytes.extend_from_slice(&[0; 19 * 9]); // worn gear
            bytes.extend_from_slice(&42u32.to_le_bytes());
            bytes.extend_from_slice(&[0; 5]); // bag inventory type and enchant visual
        }
        let chars = character_list(&bytes).unwrap();
        assert_eq!(chars[0].bags[0].display_id, 42);
        assert_eq!(chars[0].bags[1].display_id, 0);
        assert_eq!(chars[1].guid, 29);
        assert_eq!(chars[1].name, "Second");
        assert_eq!((chars[0].level, chars[1].level), (1, 70));
        assert!(character_list(&bytes[..bytes.len() - 1]).is_err());
        bytes.push(0);
        assert!(character_list(&bytes).is_err());
    }

    #[test]
    fn tbc_world_entry_preserves_map_position_and_facing() {
        let mut bytes = 530u32.to_le_bytes().to_vec();
        for n in [-12.5f32, 23.0, 100.0, 1.5] {
            bytes.extend_from_slice(&n.to_le_bytes());
        }
        assert_eq!(
            world_entry(&bytes).unwrap(),
            WorldEntry {
                map: 530,
                position: [-12.5, 23.0, 100.0],
                facing: 1.5,
            }
        );
        assert!(world_entry(&bytes[..19]).is_err());
    }
}
