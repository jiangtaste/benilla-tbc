//! The manual Looking For Group protocol used by build 8606.

use std::io;

use crate::wire::{read_cstring, read_packed_guid, read_u32_le, read_u8};

const LOOKING_FOR_GROUP: u16 = 0x01ff;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TbcActivity {
    pub kind: u32,
    pub entry: u32,
}

impl TbcActivity {
    fn from_packed(data: u32) -> Self {
        Self {
            kind: data >> 24,
            entry: data & 0xffff,
        }
    }

    fn packed(self) -> u32 {
        (self.kind << 24) | (self.entry & 0xffff)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TbcLfgRequest {
    Query(TbcActivity),
    Group(u32, TbcActivity),
    More(TbcActivity),
    ClearGroup,
    ClearMore,
    Comment(String),
}

impl TbcLfgRequest {
    pub fn encode(&self) -> (u16, Vec<u8>) {
        let mut body = Vec::new();
        let opcode = match self {
            Self::Query(activity) => {
                for word in [activity.kind, activity.entry, 0] {
                    body.extend(word.to_le_bytes());
                }
                LOOKING_FOR_GROUP
            }
            Self::Group(slot, activity) => {
                body.extend(slot.to_le_bytes());
                body.extend(activity.packed().to_le_bytes());
                0x0200
            }
            Self::More(activity) => {
                body.extend(activity.packed().to_le_bytes());
                0x0365
            }
            Self::ClearGroup => 0x0363,
            Self::ClearMore => 0x0364,
            Self::Comment(comment) => {
                body.extend(comment.split('\0').next().unwrap_or_default().as_bytes());
                body.push(0);
                0x0366
            }
        };
        (opcode, body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TbcLfgPlayer {
    pub guid: u64,
    pub level: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TbcLfgRow {
    pub player: TbcLfgPlayer,
    pub zone: u32,
    pub looking_for_more: bool,
    pub criteria: [TbcActivity; 3],
    pub comment: String,
    pub members: Vec<TbcLfgPlayer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TbcLfgPacket {
    Results {
        activity: TbcActivity,
        rows: Vec<TbcLfgRow>,
        total: u32,
    },
    Status {
        queued: bool,
        group: bool,
        more: Option<TbcActivity>,
    },
    More(Option<TbcActivity>),
    Group([TbcActivity; 3]),
    Queued(bool),
}

fn read_activity(body: &mut &[u8]) -> io::Result<TbcActivity> {
    Ok(TbcActivity::from_packed(read_u32_le(body)?))
}

fn read_activities(body: &mut &[u8]) -> io::Result<[TbcActivity; 3]> {
    Ok([
        read_activity(body)?,
        read_activity(body)?,
        read_activity(body)?,
    ])
}

fn read_more(body: &mut &[u8]) -> io::Result<Option<TbcActivity>> {
    if read_u8(body)? != 0 {
        Ok(Some(read_activity(body)?))
    } else {
        Ok(None)
    }
}

fn read_player(body: &mut &[u8]) -> io::Result<TbcLfgPlayer> {
    Ok(TbcLfgPlayer {
        guid: read_packed_guid(body)?,
        level: read_u32_le(body)?,
    })
}

pub(crate) fn read_tbc_lfg(opcode: u16, mut body: &[u8]) -> io::Result<Option<TbcLfgPacket>> {
    let packet = match opcode {
        LOOKING_FOR_GROUP => {
            let activity = TbcActivity {
                kind: read_u32_le(&mut body)?,
                entry: read_u32_le(&mut body)?,
            };
            let displayed = read_u32_le(&mut body)?;
            let total = read_u32_le(&mut body)?;
            let mut rows = Vec::new();
            for _ in 0..displayed {
                let player = read_player(&mut body)?;
                let zone = read_u32_le(&mut body)?;
                let looking_for_more = read_u8(&mut body)? != 0;
                let criteria = read_activities(&mut body)?;
                let comment = read_cstring(&mut body)?;
                let count = read_u32_le(&mut body)?;
                let mut members = Vec::new();
                for _ in 0..count {
                    members.push(read_player(&mut body)?);
                }
                rows.push(TbcLfgRow {
                    player,
                    zone,
                    looking_for_more,
                    criteria,
                    comment,
                    members,
                });
            }
            TbcLfgPacket::Results {
                activity,
                rows,
                total,
            }
        }
        0x036c => TbcLfgPacket::Status {
            queued: read_u8(&mut body)? != 0,
            group: read_u8(&mut body)? != 0,
            more: read_more(&mut body)?,
        },
        0x036d => TbcLfgPacket::More(read_more(&mut body)?),
        0x036e => TbcLfgPacket::Group(read_activities(&mut body)?),
        0x036f => TbcLfgPacket::Queued(read_u8(&mut body)? != 0),
        _ => return Ok(None),
    };
    Ok(Some(packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_uses_activity_id_and_group_uses_packed_criterion() {
        let activity = TbcActivity {
            kind: 5,
            entry: 0x1234,
        };
        assert_eq!(
            TbcLfgRequest::Query(activity).encode(),
            (0x01ff, vec![5, 0, 0, 0, 0x34, 0x12, 0, 0, 0, 0, 0, 0])
        );
        assert_eq!(
            TbcLfgRequest::Group(2, activity).encode(),
            (0x0200, vec![2, 0, 0, 0, 0x34, 0x12, 0, 5])
        );
    }

    #[test]
    fn result_preserves_utf8_comment_and_party_members() {
        let mut body = Vec::new();
        for word in [1u32, 7, 1, 2] {
            body.extend(word.to_le_bytes());
        }
        body.extend([0x01, 42]); // packed leader GUID
        body.extend(24u32.to_le_bytes());
        body.extend(12u32.to_le_bytes());
        body.push(1);
        body.extend([7, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        body.extend("招募".as_bytes());
        body.push(0);
        body.extend(1u32.to_le_bytes());
        body.extend([0x01, 43]); // packed member GUID
        body.extend(23u32.to_le_bytes());

        let TbcLfgPacket::Results {
            activity,
            rows,
            total,
        } = read_tbc_lfg(0x01ff, &body).unwrap().unwrap()
        else {
            panic!("expected the 8606 search result");
        };
        assert_eq!(activity, TbcActivity { kind: 1, entry: 7 });
        assert_eq!(total, 2);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.player,
            TbcLfgPlayer {
                guid: 42,
                level: 24
            }
        );
        assert_eq!(row.zone, 12);
        assert!(row.looking_for_more);
        assert_eq!(row.criteria[0], activity);
        assert_eq!(row.comment, "招募");
        assert_eq!(
            row.members,
            [TbcLfgPlayer {
                guid: 43,
                level: 23
            }]
        );
        assert!(read_tbc_lfg(0x01ff, &body[..body.len() - 1]).is_err());
    }
}
