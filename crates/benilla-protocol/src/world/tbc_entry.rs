//! The 8606 world-entry exchange after authenticated realm selection.

use std::collections::HashMap;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use benilla_srp::vanilla_header::ProofSeed;
use benilla_srp::{NormalizedString, SESSION_KEY_LENGTH};

use crate::messages::{self, opcode, SecureAddon};
use crate::wire::{read_cstring, read_u64_le};
use crate::{tbc, Character};

const SMSG_GM_MESSAGECHAT_TBC: u16 = 0x03B2;

use super::cipher::{Crypto, Decrypter, Encrypter};
use super::{
    recv_raw, send_packet, TbcImageCheck, TbcWardenProvider, TbcWardenRefused, TbcWardenRequired,
    TbcWardenSession, WorldAuthReject, WorldConnectEvent,
};

mod transport;
use transport::{send_8606, WardenLink};

// Only a real queue update starts another wait. Unrelated traffic cannot
// extend the authentication deadline.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(10);
// World admission and map initialization can queue behind other logins.
// Keep a single deadline per phase, even if unrelated packets arrive.
const WORLD_ENTRY_TIMEOUT: Duration = Duration::from_secs(30);

fn reply_timeout(op: u16) -> Duration {
    match op {
        opcode::SMSG_AUTH_RESPONSE | opcode::SMSG_LOGIN_VERIFY_WORLD => WORLD_ENTRY_TIMEOUT,
        _ => TIMEOUT,
    }
}

/// A world connection for 8606 authentication, roster, spawn and scene updates.
pub struct TbcWorldEntry {
    stream: TcpStream,
    decrypter: Decrypter,
    outbound: Arc<Mutex<Encrypter>>,
    writer_taken: bool,
    warden: WardenLink,
    expansion: u8,
    scene: tbc::SceneUpdates,
    character_guid: u64,
    map_id: u32,
    spell_casts: HashMap<u32, u8>,
    channels: HashMap<u64, ChannelInterrupt>,
    tutorial_flags: Option<Vec<u8>>,
}

// CMaNGOS broadcasts SPELL_FAILURE and SPELL_FAILED_OTHER for a single interrupt.
// An 8606 channel has no cast counter. Scope the latch to one channel start per caster.
struct ChannelInterrupt {
    spell: u32,
    reported: bool,
}

impl ChannelInterrupt {
    fn duplicate(&mut self, spell: u32, reason: u8) -> bool {
        self.spell == spell && reason == 0x25 && std::mem::replace(&mut self.reported, true)
    }
}

impl TbcWorldEntry {
    pub fn authenticate(
        address: impl ToSocketAddrs,
        account: &str,
        session_key: &[u8; SESSION_KEY_LENGTH],
        addons: &[SecureAddon<'_>],
    ) -> Result<Self> {
        Self::authenticate_with_warden(address, account, session_key, addons, None)
    }

    /// Use one trusted provider for this realm connection, from the first
    /// world response through roster refreshes, loading and in-world packets.
    pub fn authenticate_with_warden(
        address: impl ToSocketAddrs,
        account: &str,
        session_key: &[u8; SESSION_KEY_LENGTH],
        addons: &[SecureAddon<'_>],
        provider: Option<&dyn TbcWardenProvider>,
    ) -> Result<Self> {
        Self::connect_queued(
            address,
            account,
            session_key,
            addons,
            provider,
            &mut |_| {},
            &|| false,
        )
    }

    /// Observe admission and cancel without waiting for another queue update.
    /// Cancellation is checked during reads, including fragmented responses.
    pub fn connect_queued(
        address: impl ToSocketAddrs,
        account: &str,
        session_key: &[u8; SESSION_KEY_LENGTH],
        addons: &[SecureAddon<'_>],
        provider: Option<&dyn TbcWardenProvider>,
        on_event: &mut dyn FnMut(WorldConnectEvent),
        canceled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        Self::connect_checked(
            address,
            account,
            session_key,
            addons,
            provider,
            None,
            on_event,
            canceled,
        )
    }

    /// Set a per-connection image check. It runs only on the first Warden
    /// packet, including during admission, before the provider handles it.
    pub fn connect_checked(
        address: impl ToSocketAddrs,
        account: &str,
        session_key: &[u8; SESSION_KEY_LENGTH],
        addons: &[SecureAddon<'_>],
        provider: Option<&dyn TbcWardenProvider>,
        image_check: Option<TbcImageCheck>,
        on_event: &mut dyn FnMut(WorldConnectEvent),
        canceled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        anyhow::ensure!(!canceled(), "8606 world login canceled");
        let account =
            NormalizedString::new(account).map_err(|e| anyhow!("invalid account: {e}"))?;
        let mut stream =
            TcpStream::connect(address).context("connecting to the 8606 world server")?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        on_event(WorldConnectEvent::Connected);
        anyhow::ensure!(!canceled(), "8606 world login canceled");
        let (op, challenge) = recv_raw(&mut stream, None)?;
        if op != opcode::SMSG_AUTH_CHALLENGE {
            bail!("expected 8606 world challenge, received {op:#06x}");
        }
        let server_seed = tbc::world_seed(&challenge)?;
        let seed = ProofSeed::new();
        let (proof, headers) =
            seed.into_tbc_client_header_crypto(&account, session_key, server_seed);
        let auth = tbc::world_auth(account.as_ref(), seed.seed(), &proof, addons);
        if auth.len() > usize::from(u16::MAX) - 4 {
            bail!("8606 world authentication packet is too large");
        }
        anyhow::ensure!(!canceled(), "8606 world login canceled");
        // Only open a provider for a live realm with a valid greeting, before
        // sending the login and before any queued or admitted world messages.
        let warden = WardenLink::open(provider, session_key, image_check)?;
        send_packet(&mut stream, None, opcode::CMSG_AUTH_SESSION, &auth)?;
        let Crypto {
            encrypter,
            decrypter,
        } = headers.into();
        let mut entry = Self {
            stream,
            decrypter,
            outbound: Arc::new(Mutex::new(encrypter)),
            writer_taken: false,
            warden,
            expansion: 1,
            scene: tbc::SceneUpdates::default(),
            character_guid: 0,
            map_id: 0,
            spell_casts: HashMap::new(),
            channels: HashMap::new(),
            tutorial_flags: None,
        };
        let mut timeout = reply_timeout(opcode::SMSG_AUTH_RESPONSE);
        loop {
            let (_, body) = entry
                .receive_matching(
                    timeout,
                    |op| op == opcode::SMSG_AUTH_RESPONSE,
                    Some(canceled),
                )
                .context("waiting for 8606 world admission")?;
            anyhow::ensure!(!canceled(), "8606 world login canceled");
            match body.first().copied() {
                Some(messages::AUTH_OK) => {
                    if let Some(&expansion) = body.get(10) {
                        entry.expansion = expansion;
                    }
                    entry.stream.set_read_timeout(Some(TIMEOUT))?;
                    return Ok(entry);
                }
                Some(messages::AUTH_WAIT_QUEUE) => {
                    // CMaNGOS SendAuthQueued includes billing and expansion.
                    // SendAuthWaitQue sends only status and position thereafter.
                    let position = match body.len() {
                        15 => {
                            entry.expansion = body[10];
                            &body[11..]
                        }
                        5 => &body[1..],
                        _ => bail!("malformed 8606 world queue update"),
                    };
                    let position =
                        u32::from_le_bytes(position.try_into().expect("four-byte position"));
                    on_event(WorldConnectEvent::Queued(Some(position)));
                    timeout = QUEUE_TIMEOUT;
                }
                Some(code) => return Err(WorldAuthReject { code }.into()),
                None => bail!("empty 8606 world authentication response"),
            }
        }
    }

    /// Account expansion from the full admission or initial queue message.
    pub fn expansion(&self) -> u8 {
        self.expansion
    }

    pub fn characters(&mut self) -> Result<Vec<Character>> {
        self.send(opcode::CMSG_CHAR_ENUM, &[])?;
        Ok(tbc::character_list(
            &self.receive_until(opcode::SMSG_CHAR_ENUM)?,
        )?)
    }

    /// Service one unsolicited packet while no character request is outstanding.
    /// Peek first so a short idle timeout can never consume part of a header.
    pub fn poll_roster(&mut self) -> Result<()> {
        anyhow::ensure!(!self.writer_taken, "8606 connection has a split writer");
        self.service_warden()?;
        self.stream
            .set_read_timeout(Some(Duration::from_millis(5)))?;
        match self.stream.peek(&mut [0]) {
            Ok(0) => bail!("8606 connection closed at character selection"),
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return self.service_warden()
            }
            Err(err) => return Err(err.into()),
        }
        let (op, body) = self.read_frame(Some(Instant::now() + TIMEOUT), None)?;
        match op {
            opcode::SMSG_WARDEN_DATA => self.handle_warden(&body)?,
            opcode::SMSG_TUTORIAL_FLAGS => self.tutorial_flags = Some(body),
            opcode::SMSG_CHARACTER_LOGIN_FAILED => {
                bail!("8606 character login refused: {:?}", body.first())
            }
            _ => {}
        }
        Ok(())
    }

    pub fn create_character(&mut self, request: &messages::CharCreateReq) -> Result<u8> {
        self.send(opcode::CMSG_CHAR_CREATE, &messages::char_create(request))?;
        self.receive_until(opcode::SMSG_CHAR_CREATE)?
            .first()
            .copied()
            .ok_or_else(|| anyhow!("empty 8606 character creation reply"))
    }

    pub fn delete_character(&mut self, guid: u64) -> Result<u8> {
        self.send(opcode::CMSG_CHAR_DELETE, &guid.to_le_bytes())?;
        self.receive_until(opcode::SMSG_CHAR_DELETE)?
            .first()
            .copied()
            .ok_or_else(|| anyhow!("empty 8606 character deletion reply"))
    }

    /// Tutorial flags received during authentication or character selection.
    pub fn take_tutorial_flags(&mut self) -> Option<Vec<u8>> {
        self.tutorial_flags.take()
    }

    /// Move gameplay sends to one writer. Warden replies still originate on
    /// the reader, so both paths serialize each header and write together.
    pub fn take_writer(&mut self) -> Result<TbcWorldWriter> {
        anyhow::ensure!(!self.writer_taken, "8606 connection already has a writer");
        let stream = self.stream.try_clone()?;
        self.writer_taken = true;
        Ok(TbcWorldWriter {
            stream,
            outbound: self.outbound.clone(),
        })
    }

    /// Request a character's spawn and return the map and coordinates the server confirms.
    pub fn enter(&mut self, guid: u64) -> Result<tbc::WorldEntry> {
        self.scene = tbc::SceneUpdates::default();
        self.character_guid = guid;
        self.spell_casts.clear();
        self.channels.clear();
        self.send(opcode::CMSG_PLAYER_LOGIN, &guid.to_le_bytes())?;
        let entry = tbc::world_entry(&self.receive_until(opcode::SMSG_LOGIN_VERIFY_WORLD)?)?;
        self.map_id = entry.map;
        Ok(entry)
    }

    /// Read the next object batch after entering the world.
    pub fn next_object_update(&mut self) -> Result<tbc::ObjectUpdateBatch> {
        let (opcode, body) = self.receive_matching(
            TIMEOUT,
            |op| {
                matches!(
                    op,
                    opcode::SMSG_UPDATE_OBJECT
                        | opcode::SMSG_COMPRESSED_UPDATE_OBJECT
                        | opcode::SMSG_DESTROY_OBJECT
                )
            },
            None,
        )?;
        Ok(tbc::object_updates(opcode, &body)?)
    }

    /// Poll a single world packet for scene events. In-world reads have no handshake deadline.
    pub fn poll_scene(&mut self) -> Result<Vec<crate::SessionEvent>> {
        let (op, body) = self.read_frame(None, None)?;
        if op == opcode::SMSG_WARDEN_DATA {
            self.handle_warden(&body)?;
            return Ok(Vec::new());
        }
        let len = body.len();
        self.decode_scene_packet(op, body).with_context(|| {
            let name = tbc::opcode_name(op).unwrap_or("unknown");
            format!("decoding 8606 world opcode {op:#06x} {name} ({len} bytes)")
        })
    }

    fn decode_scene_packet(&mut self, op: u16, body: Vec<u8>) -> Result<Vec<crate::SessionEvent>> {
        if let Some(packet) = messages::parse_tbc_control(op, &body)? {
            return Ok(crate::decode(packet));
        }
        if let Some(packet) = messages::parse_tbc_group(op, &body, self.map_id)? {
            return Ok(crate::decode(packet));
        }
        if let Some(events) = self.scene.aura_timing(op, &body, self.character_guid)? {
            return Ok(events);
        }
        if let Some(packet) = messages::lfg_tbc::read_tbc_lfg(op, &body)? {
            return Ok(vec![crate::SessionEvent::TbcLfg(packet)]);
        }
        if let Some(packet) = messages::parse_tbc_quest(op, &body)? {
            return Ok(crate::decode(packet));
        }
        let reader = &mut body.as_slice();
        use crate::wire::{read_packed_guid, read_u16_le, read_u32_le, read_u8};
        use messages::{spells, ServerPacket};
        let packet = match op {
            opcode::SMSG_SPELLLOGEXECUTE => Some(ServerPacket::SpellLogExecute(
                messages::combat_log::read_spell_log_execute_tbc(&body)?,
            )),
            opcode::SMSG_GMTICKET_GETTICKET => {
                let (status, ticket) = messages::read_gm_ticket_tbc(reader)?;
                Some(ServerPacket::GmTicketAnswer {
                    status,
                    ticket: ticket.map(Box::new),
                })
            }
            opcode::SMSG_TRANSFER_ABORTED => {
                let map = read_u32_le(reader)?;
                let reason = read_u8(reader)?;
                let arg = if matches!(reason, 6 | 7) {
                    Some(read_u8(reader)?)
                } else {
                    None
                };
                let reason = match reason {
                    1..=3 | 5..=7 => reason + 1,
                    _ => 0,
                };
                Some(ServerPacket::TransferAborted { map, reason, arg })
            }
            opcode::MSG_CORPSE_QUERY => Some(ServerPacket::CorpseQuery(
                messages::death::read_corpse_query_tbc(reader)?,
            )),
            opcode::SMSG_MONSTER_MOVE | opcode::SMSG_MONSTER_MOVE_TRANSPORT => {
                Some(messages::monster_move::read_monster_move_tbc(
                    reader,
                    op == opcode::SMSG_MONSTER_MOVE_TRANSPORT,
                )?)
            }
            opcode::SMSG_USERLIST_ADD_TBC
            | opcode::SMSG_USERLIST_REMOVE_TBC
            | opcode::SMSG_USERLIST_UPDATE_TBC => {
                use messages::ChannelUserListKind as Kind;
                let kind = match op {
                    opcode::SMSG_USERLIST_ADD_TBC => Kind::Add,
                    opcode::SMSG_USERLIST_REMOVE_TBC => Kind::Remove,
                    _ => Kind::Update,
                };
                Some(ServerPacket::ChannelUserList(
                    messages::read_channel_user_list(reader, kind)?,
                ))
            }
            opcode::MSG_AUCTION_HELLO => Some(ServerPacket::AuctionHello {
                auctioneer: crate::wire::read_u64_le(reader)?,
                house_id: read_u32_le(reader)?,
                enabled: true,
            }),
            opcode::SMSG_AUCTION_LIST_RESULT => Some(ServerPacket::AuctionListResult(
                messages::read_auction_list_result_tbc(reader)?,
            )),
            opcode::SMSG_AUCTION_OWNER_LIST_RESULT => Some(ServerPacket::AuctionOwnerListResult(
                messages::read_auction_list_result_tbc(reader)?,
            )),
            opcode::SMSG_AUCTION_BIDDER_LIST_RESULT => Some(ServerPacket::AuctionBidderListResult(
                messages::read_auction_list_result_tbc(reader)?,
            )),
            opcode::SMSG_ARENA_TEAM_ROSTER => Some(ServerPacket::ArenaTeamRoster(
                messages::arena_team::read_roster(reader, true)?,
            )),
            opcode::SMSG_PETITION_QUERY_RESPONSE => Some(ServerPacket::PetitionQueryResponse(
                messages::read_petition_query_response_tbc(reader)?,
            )),
            opcode::SMSG_GUILD_QUERY_RESPONSE => Some(ServerPacket::GuildQueryResponse(
                messages::read_guild_query_response_tbc(reader)?,
            )),
            opcode::SMSG_GUILD_INFO => Some(ServerPacket::GuildInfo(
                messages::read_guild_info_tbc(reader)?,
            )),
            opcode::MSG_GUILD_EVENT_LOG_QUERY_TBC => Some(ServerPacket::GuildEventLog(
                messages::read_guild_event_log(reader)?,
            )),
            opcode::SMSG_SET_FACTION_STANDING => Some(messages::read_tbc_faction_standing(reader)?),
            opcode::SMSG_MAIL_LIST_RESULT => Some(ServerPacket::MailList(
                messages::read_mail_list(reader, true)?,
            )),
            opcode::SMSG_ITEM_TEXT_QUERY_RESPONSE => {
                return Ok(vec![crate::SessionEvent::TbcMailBody {
                    text_id: read_u32_le(reader)?,
                    text: crate::wire::read_cstring(reader)?,
                }]);
            }
            opcode::SMSG_LOGIN_SETTIMESPEED => Some(tbc::login_time_speed(reader)?),
            opcode::SMSG_WEATHER => Some(ServerPacket::Weather {
                weather_id: read_u32_le(reader)?,
                grade: crate::wire::read_f32_le(reader)?,
                instant: read_u8(reader)? != 0,
            }),
            opcode::SMSG_INITIAL_SPELLS => {
                let (spell_ids, cooldowns) = messages::spellbook::read_initial_spells_tbc(reader)?;
                Some(ServerPacket::InitialSpells {
                    spell_ids,
                    cooldowns,
                })
            }
            opcode::SMSG_ACTION_BUTTONS => Some(ServerPacket::ActionButtons {
                state: messages::ACTION_BUTTONS_SET,
                buttons: messages::action_bar::read_action_buttons_tbc(reader)?,
            }),
            opcode::SMSG_LEARNED_SPELL => Some(ServerPacket::LearnedSpell {
                spell_id: read_u32_le(reader)?,
            }),
            opcode::SMSG_REMOVED_SPELL => Some(ServerPacket::RemovedSpell {
                spell_id: read_u16_le(reader)?.into(),
            }),
            opcode::SMSG_SUPERCEDED_SPELL => Some(ServerPacket::SupercededSpell {
                old_spell_id: read_u16_le(reader)?.into(),
                new_spell_id: read_u16_le(reader)?.into(),
            }),
            opcode::MSG_CHANNEL_START => {
                let packet = messages::parse_server(op, &body)?;
                if let ServerPacket::ChannelStart {
                    caster, spell_id, ..
                } = &packet
                {
                    self.channels.insert(
                        *caster,
                        ChannelInterrupt {
                            spell: *spell_id,
                            reported: false,
                        },
                    );
                }
                Some(packet)
            }
            opcode::SMSG_SPELL_START => {
                let start = spells::read_spell_start_tbc(reader)?;
                if self
                    .channels
                    .get(&start.caster)
                    .is_some_and(|c| c.spell == start.spell_id)
                {
                    self.channels.remove(&start.caster);
                }
                if start.caster == self.character_guid && start.cast_count != 0 {
                    self.spell_casts.insert(start.spell_id, start.cast_count);
                }
                Some(ServerPacket::SpellStart(start))
            }
            opcode::SMSG_SPELL_GO => {
                let mut go = spells::read_spell_go_tbc(reader)?;
                if go.caster == self.character_guid
                    && go.cast_flags & spells::CAST_FLAG_HIDDEN_COMBATLOG == 0
                {
                    go.cast_count = self.spell_casts.remove(&go.spell_id).unwrap_or_default();
                }
                Some(ServerPacket::SpellGo(go))
            }
            opcode::SMSG_PET_SPELLS => Some(ServerPacket::PetSpells(
                messages::read_pet_spells_tbc(reader)?,
            )),
            opcode::MSG_LIST_STABLED_PETS => {
                let (npc, num_stable_slots, pets) = messages::read_list_stabled_pets_tbc(reader)?;
                Some(ServerPacket::ListStabledPets {
                    npc,
                    num_stable_slots,
                    pets,
                })
            }
            opcode::SMSG_PET_CAST_FAILED => {
                let (cast_count, spell_id, outcome) = spells::read_pet_cast_result_tbc(reader)?;
                Some(ServerPacket::PetCastFailed {
                    cast_count,
                    spell_id,
                    outcome,
                })
            }
            opcode::SMSG_GUILD_BANK_LIST_TBC => Some(ServerPacket::GuildBankList(
                messages::read_guild_bank_list_tbc(reader)?,
            )),
            opcode::MSG_GUILD_BANK_LOG_QUERY_TBC => Some(ServerPacket::GuildBankLog(
                messages::read_guild_bank_log_tbc(reader)?,
            )),
            opcode::MSG_GUILD_BANK_MONEY_WITHDRAWN_TBC => {
                Some(ServerPacket::GuildBankWithdrawMoney {
                    remaining: read_u32_le(reader)? as i32,
                })
            }
            opcode::MSG_QUERY_GUILD_BANK_TEXT_TBC => Some(ServerPacket::GuildBankText {
                tab: read_u8(reader)?,
                text: read_cstring(reader)?,
            }),
            opcode::MSG_PVP_LOG_DATA => Some(ServerPacket::PvpLogData(
                messages::battlefield::read_pvp_log_data_tbc(reader)?,
            )),
            opcode::SMSG_RAID_INSTANCE_INFO => {
                // 8606 SendRaidInfo: four 32-bit words per permanent bind. The last
                // is a list index, not a difficulty or an extension flag.
                let count = read_u32_le(reader)? as usize;
                anyhow::ensure!(
                    count == reader.len() / 16 && reader.len() % 16 == 0,
                    "invalid 8606 raid instance list length"
                );
                let mut entries = Vec::with_capacity(count);
                for _ in 0..count {
                    let map = read_u32_le(reader)?;
                    let reset = read_u32_le(reader)?;
                    let instance = u64::from(read_u32_le(reader)?);
                    let _index = read_u32_le(reader)?;
                    // Only heroic five-player maps have permanent dungeon saves in TBC.
                    // Raids have just one difficulty. No difficulty is sent on the wire.
                    let heroic =
                        matches!(map, 269 | 540 | 542 | 543 | 545..=547 | 552..=558 | 560 | 585);
                    entries.push(messages::RaidInstanceEntry {
                        map,
                        difficulty: u32::from(heroic),
                        instance,
                        locked: true,
                        extended: false,
                        reset,
                    });
                }
                Some(ServerPacket::RaidInstanceInfo { entries })
            }
            opcode::SMSG_BATTLEFIELD_STATUS => Some(ServerPacket::BattlefieldStatus(
                messages::battlefield::read_battlefield_status_tbc(reader)?,
            )),
            opcode::SMSG_BATTLEFIELD_LIST => Some(ServerPacket::BattlefieldList(
                messages::battlefield::read_battlefield_list_tbc(reader)?,
            )),
            opcode::SMSG_GROUP_JOINED_BATTLEGROUND => Some(ServerPacket::GroupJoinedBattleground(
                messages::GroupJoinedBattleground {
                    result: read_u32_le(reader)? as i32,
                    player: None,
                },
            )),
            opcode::SMSG_CAST_RESULT => {
                let (cast_count, spell_id, outcome) = spells::read_cast_result_tbc(reader)?;
                if self.spell_casts.get(&spell_id) == Some(&cast_count) {
                    self.spell_casts.remove(&spell_id);
                }
                Some(ServerPacket::CastResult {
                    cast_count,
                    spell_id,
                    outcome,
                })
            }
            opcode::SMSG_SPELL_FAILURE | opcode::SMSG_SPELL_FAILED_OTHER => {
                let caster = read_packed_guid(reader)?;
                let spell_id = read_u32_le(reader)?;
                let other = op == opcode::SMSG_SPELL_FAILED_OTHER;
                let wire_reason = if other { 0x25 } else { read_u8(reader)? };
                if self
                    .channels
                    .get_mut(&caster)
                    .is_some_and(|c| c.duplicate(spell_id, wire_reason))
                {
                    return Ok(Vec::new());
                }
                let cast_count = if caster == self.character_guid && !other {
                    self.spell_casts.remove(&spell_id).unwrap_or_default()
                } else {
                    0
                };
                Some(ServerPacket::SpellFailed {
                    other,
                    caster,
                    cast_count,
                    spell_id,
                    reason: spells::tbc_cast_fail_shared(wire_reason),
                    wire_reason,
                })
            }
            opcode::SMSG_SPELLNONMELEEDAMAGELOG => Some(ServerPacket::SpellDamageLog(
                messages::combat_log::read_spell_damage_log_tbc(reader)?,
            )),
            opcode::SMSG_INVENTORY_CHANGE_FAILURE => Some(ServerPacket::InventoryChangeFailure(
                messages::read_inventory_change_failure_tbc(reader)?,
            )),
            opcode::SMSG_PERIODICAURALOG => Some(ServerPacket::PeriodicAuraLog(
                messages::combat_log::read_periodic_aura_log_tbc(reader)?,
            )),
            opcode::SMSG_SPELLHEALLOG => Some(ServerPacket::SpellHealLog(
                messages::combat_log::read_spell_heal_log_tbc(reader)?,
            )),
            opcode::SMSG_MESSAGECHAT | SMSG_GM_MESSAGECHAT_TBC => {
                messages::chat::read_message_chat_tbc(reader, op == SMSG_GM_MESSAGECHAT_TBC)?
                    .map(ServerPacket::MessageChat)
            }
            opcode::SMSG_NAME_QUERY_RESPONSE => Some(ServerPacket::NameQueryResponse {
                guid: read_u64_le(reader)?,
                name: read_cstring(reader)?,
                realm: read_cstring(reader)?,
                race: read_u32_le(reader)?,
                gender: read_u32_le(reader)?,
                class: read_u32_le(reader)?,
                declensions: crate::messages::read_declensions(reader)?,
            }),
            opcode::SMSG_GAMEOBJECT_QUERY_RESPONSE => {
                let (entry, info) =
                    messages::gameobject::read_gameobject_query_response_tbc(reader)?;
                Some(ServerPacket::GameObjectQueryResponse { entry, info })
            }
            opcode::SMSG_LOOT_MONEY_NOTIFY => Some(ServerPacket::LootMoneyNotify {
                amount: read_u32_le(reader)?,
                solo: false,
            }),
            _ => None,
        };
        if let Some(packet) = packet {
            return Ok(crate::decode(packet));
        }
        match op {
            opcode::SMSG_UPDATE_OBJECT
            | opcode::SMSG_COMPRESSED_UPDATE_OBJECT
            | opcode::SMSG_DESTROY_OBJECT => {
                let events = self.scene.apply(tbc::object_updates(op, &body)?);
                for event in &events {
                    match event {
                        crate::SessionEvent::ObjectDestroyed(guid) => {
                            self.channels.remove(guid);
                        }
                        crate::SessionEvent::ObjectsRemoved(guids) => {
                            for guid in guids {
                                self.channels.remove(guid);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(events)
            }
            opcode::MSG_MOVE_TELEPORT_ACK => {
                Ok(vec![messages::update_object::tbc::teleport(&body)?])
            }
            opcode::SMSG_NEW_WORLD => {
                self.channels.clear();
                self.scene = tbc::SceneUpdates::default();
                let entry = tbc::world_entry(&body)?;
                self.map_id = entry.map;
                Ok(vec![crate::SessionEvent::Worldport {
                    map_id: entry.map,
                    position: entry.position,
                    orientation: entry.facing,
                    needs_ack: true,
                }])
            }
            opcode::SMSG_LEVELUP_INFO => Ok(vec![crate::SessionEvent::LevelUp(
                messages::read_level_up_tbc(&mut body.as_slice())?,
            )]),
            opcode::SMSG_LOGOUT_COMPLETE => Ok(vec![crate::SessionEvent::LoggedOut]),
            // Build 8606 sends this only to the affected player, with no GUID in the body.
            opcode::SMSG_CANCEL_AUTO_REPEAT if body.is_empty() => {
                Ok(vec![crate::SessionEvent::CancelAutoRepeat {
                    guid: self.character_guid,
                }])
            }
            opcode::SMSG_CREATURE_QUERY_RESPONSE => Ok(crate::decode(
                messages::read_creature_query_response_tbc(&body)?,
            )),
            opcode::SMSG_ITEM_QUERY_SINGLE_RESPONSE => {
                let (entry, info) = messages::read_item_query_response_tbc(&body)?;
                Ok(vec![crate::SessionEvent::ItemTemplate {
                    entry,
                    info: info.map(Box::new),
                }])
            }
            opcode::SMSG_ATTACKERSTATEUPDATE => Ok(vec![crate::SessionEvent::AttackerState(
                messages::attack::read_attacker_state_tbc(&body)?,
            )]),
            opcode::SMSG_GOSSIP_MESSAGE => {
                Ok(crate::decode(messages::ServerPacket::GossipMessage(
                    messages::read_gossip_menu(&mut body.as_slice(), true)?,
                )))
            }
            opcode::MSG_RAID_READY_CHECK_FINISHED_TBC => {
                Ok(crate::decode(messages::ServerPacket::ReadyCheckFinished))
            }
            opcode::MSG_RAID_TARGET_UPDATE => {
                use crate::wire::{read_u64_le, read_u8};
                let r = &mut body.as_slice();
                let snapshot = read_u8(r)? != 0;
                let mut marks = Vec::new();
                while !r.is_empty() {
                    marks.push((read_u8(r)?, read_u64_le(r)?));
                }
                Ok(crate::decode(if snapshot {
                    messages::ServerPacket::RaidTargetList { entries: marks }
                } else {
                    // Build 8606 sends the icon and target without a setter GUID.
                    messages::ServerPacket::RaidTargetSet { setter: 0, marks }
                }))
            }
            _ => Self::decode_scene_fallback(op, &body),
        }
    }

    /// Only hand packets with matching 8606 IDs and payloads to the shared decoder.
    fn decode_scene_fallback(op: u16, body: &[u8]) -> Result<Vec<crate::SessionEvent>> {
        match op {
            opcode::SMSG_ATTACKSTART
            | opcode::SMSG_ATTACKSTOP
            | opcode::SMSG_UPDATE_COMBO_POINTS
            | opcode::SMSG_ATTACKSWING_NOTINRANGE
            | opcode::SMSG_ATTACKSWING_BADFACING
            | opcode::SMSG_ATTACKSWING_DEADTARGET
            | opcode::SMSG_ATTACKSWING_CANT_ATTACK
            | opcode::SMSG_LOGOUT_RESPONSE
            | opcode::SMSG_LOGOUT_CANCEL_ACK
            | opcode::SMSG_GOSSIP_COMPLETE
            | opcode::SMSG_GOSSIP_POI
            | opcode::SMSG_LIST_INVENTORY
            | opcode::SMSG_BUY_ITEM
            | opcode::SMSG_BUY_FAILED
            | opcode::SMSG_SELL_ITEM
            | opcode::SMSG_TRAINER_LIST
            | opcode::SMSG_TRAINER_BUY_SUCCEEDED
            | opcode::SMSG_TRAINER_BUY_FAILED
            | opcode::SMSG_CORPSE_RECLAIM_DELAY
            | opcode::MSG_TALENT_WIPE_CONFIRM
            | opcode::SMSG_LOG_XPGAIN
            | opcode::SMSG_EXPLORATION_EXPERIENCE
            | opcode::SMSG_SUMMON_REQUEST
            | opcode::SMSG_RAID_GROUP_ONLY
            | opcode::SMSG_DEATH_RELEASE_LOC
            | opcode::SMSG_DURABILITY_DAMAGE_DEATH
            | opcode::SMSG_RESURRECT_REQUEST
            | opcode::SMSG_SPIRIT_HEALER_CONFIRM
            | opcode::SMSG_AREA_SPIRIT_HEALER_TIME
            // These observer packets carry a packed GUID and, for speeds, one float.
            // Build-specific flight mode numbers are handled in parse_tbc_control.
            | opcode::SMSG_SPLINE_MOVE_ROOT
            | opcode::SMSG_SPLINE_MOVE_UNROOT
            | opcode::SMSG_SPLINE_MOVE_WATER_WALK
            | opcode::SMSG_SPLINE_MOVE_LAND_WALK
            | opcode::SMSG_SPLINE_MOVE_FEATHER_FALL
            | opcode::SMSG_SPLINE_MOVE_NORMAL_FALL
            | opcode::SMSG_SPLINE_MOVE_SET_HOVER
            | opcode::SMSG_SPLINE_MOVE_UNSET_HOVER
            | opcode::SMSG_SPLINE_MOVE_START_SWIM
            | opcode::SMSG_SPLINE_MOVE_STOP_SWIM
            | opcode::SMSG_SPLINE_MOVE_SET_RUN_MODE
            | opcode::SMSG_SPLINE_MOVE_SET_WALK_MODE
            | opcode::SMSG_SPLINE_SET_WALK_SPEED
            | opcode::SMSG_SPLINE_SET_RUN_SPEED
            | opcode::SMSG_SPLINE_SET_RUN_BACK_SPEED
            | opcode::SMSG_SPLINE_SET_SWIM_SPEED
            | opcode::SMSG_SPLINE_SET_SWIM_BACK_SPEED
            | opcode::SMSG_SPLINE_SET_TURN_RATE
            | opcode::SMSG_SPLINE_SET_FLIGHT_SPEED
            | opcode::SMSG_SPLINE_SET_FLIGHT_BACK_SPEED
            | opcode::SMSG_FORCE_MOVE_ROOT
            | opcode::SMSG_FORCE_MOVE_UNROOT
            | opcode::SMSG_MOVE_SET_HOVER
            | opcode::SMSG_MOVE_UNSET_HOVER
            | opcode::SMSG_MOVE_SET_CAN_FLY
            | opcode::SMSG_MOVE_UNSET_CAN_FLY
            | opcode::SMSG_FORCE_WALK_SPEED_CHANGE
            | opcode::SMSG_FORCE_RUN_SPEED_CHANGE
            | opcode::SMSG_FORCE_RUN_BACK_SPEED_CHANGE
            | opcode::SMSG_FORCE_SWIM_SPEED_CHANGE
            | opcode::SMSG_FORCE_SWIM_BACK_SPEED_CHANGE
            | opcode::SMSG_FORCE_TURN_RATE_CHANGE
            | opcode::SMSG_FORCE_FLIGHT_SPEED_CHANGE
            | opcode::SMSG_FORCE_FLIGHT_BACK_SPEED_CHANGE
            | opcode::SMSG_MOVE_WATER_WALK
            | opcode::SMSG_MOVE_LAND_WALK
            | opcode::SMSG_MOVE_FEATHER_FALL
            | opcode::SMSG_MOVE_NORMAL_FALL
            | opcode::SMSG_CLIENT_CONTROL_UPDATE
            | opcode::SMSG_SHOWTAXINODES
            | opcode::SMSG_TAXINODE_STATUS
            | opcode::SMSG_NEW_TAXI_PATH
            | opcode::SMSG_ACTIVATETAXIREPLY
            | opcode::SMSG_SPELLLOGMISS
            | opcode::SMSG_SEND_MAIL_RESULT
            | opcode::SMSG_RECEIVED_MAIL
            | opcode::MSG_QUERY_NEXT_MAIL_TIME
            | opcode::SMSG_SHOW_BANK
            | opcode::SMSG_BUY_BANK_SLOT_RESULT
            | opcode::SMSG_NPC_TEXT_UPDATE
            | opcode::SMSG_QUESTGIVER_QUEST_INVALID
            | opcode::SMSG_QUESTGIVER_QUEST_FAILED
            | opcode::SMSG_QUESTLOG_FULL
            | opcode::SMSG_QUESTUPDATE_COMPLETE
            | opcode::SMSG_QUESTUPDATE_ADD_KILL
            | opcode::SMSG_TIME_SYNC_REQ
            | opcode::SMSG_BINDPOINTUPDATE
            | opcode::SMSG_BINDER_CONFIRM
            | opcode::SMSG_PLAYERBOUND
            | opcode::SMSG_NOTIFICATION
            | opcode::SMSG_CHAT_PLAYER_NOT_FOUND
            | opcode::SMSG_AREA_TRIGGER_MESSAGE
            | opcode::SMSG_TRANSFER_PENDING
            | opcode::SMSG_STANDSTATE_UPDATE
            | opcode::SMSG_START_MIRROR_TIMER
            | opcode::SMSG_STOP_MIRROR_TIMER
            | opcode::SMSG_ENVIRONMENTALDAMAGELOG
            | opcode::SMSG_SET_FLAT_SPELL_MODIFIER
            | opcode::SMSG_SET_PCT_SPELL_MODIFIER
            | opcode::SMSG_ITEM_NAME_QUERY_RESPONSE
            | opcode::SMSG_ITEM_COOLDOWN
            | opcode::SMSG_COOLDOWN_EVENT
            | opcode::SMSG_CLEAR_COOLDOWN
            | opcode::SMSG_SPELL_COOLDOWN
            | opcode::SMSG_SPELL_DELAYED
            | opcode::MSG_CHANNEL_UPDATE
            | opcode::SMSG_LOOT_RESPONSE
            | opcode::SMSG_LOOT_REMOVED
            | opcode::SMSG_LOOT_RELEASE_RESPONSE
            | opcode::SMSG_GAMEOBJECT_CUSTOM_ANIM
            | opcode::SMSG_FISH_NOT_HOOKED
            | opcode::SMSG_FISH_ESCAPED
            | opcode::SMSG_CONTACT_LIST
            | opcode::SMSG_GMTICKET_CREATE
            | opcode::SMSG_GMTICKET_UPDATETEXT
            | opcode::SMSG_GMTICKET_DELETETICKET
            | opcode::SMSG_GMTICKET_SYSTEMSTATUS
            | opcode::SMSG_TUTORIAL_FLAGS
            | opcode::SMSG_CHANNEL_NOTIFY
            | opcode::SMSG_CHANNEL_LIST
            | opcode::SMSG_TRADE_STATUS
            | opcode::SMSG_PET_MODE
            | opcode::SMSG_PET_NAME_QUERY_RESPONSE
            | opcode::SMSG_PET_NAME_INVALID
            | opcode::SMSG_PET_TAME_FAILURE
            | opcode::SMSG_PET_ACTION_FEEDBACK
            | opcode::SMSG_PET_ACTION_SOUND
            | opcode::SMSG_PET_DISMISS_SOUND
            | opcode::SMSG_PET_BROKEN
            | opcode::SMSG_STABLE_RESULT
            | opcode::SMSG_TRADE_STATUS_EXTENDED
            | opcode::MSG_RAID_READY_CHECK
            | opcode::MSG_RAID_READY_CHECK_CONFIRM
            | opcode::MSG_SET_DUNGEON_DIFFICULTY
            | opcode::SMSG_INSTANCE_DIFFICULTY
            | opcode::SMSG_INSTANCE_SAVE_CREATED
            | opcode::SMSG_UPDATE_INSTANCE_OWNERSHIP
            | opcode::SMSG_UPDATE_LAST_INSTANCE
            | opcode::SMSG_INSTANCE_RESET
            | opcode::SMSG_INSTANCE_RESET_FAILED
            | opcode::SMSG_RESET_FAILED_NOTIFY
            | opcode::SMSG_DUEL_REQUESTED
            | opcode::SMSG_DUEL_OUTOFBOUNDS
            | opcode::SMSG_DUEL_INBOUNDS
            | opcode::SMSG_DUEL_COMPLETE
            | opcode::SMSG_DUEL_WINNER
            | opcode::SMSG_DUEL_COUNTDOWN
            | opcode::SMSG_INIT_WORLD_STATES
            | opcode::SMSG_UPDATE_WORLD_STATE
            | opcode::SMSG_ARENA_ERROR
            | opcode::SMSG_ARENA_TEAM_QUERY_RESPONSE
            | opcode::SMSG_ARENA_TEAM_STATS
            | opcode::SMSG_ARENA_TEAM_INVITE
            | opcode::SMSG_ARENA_TEAM_COMMAND_RESULT
            | opcode::SMSG_ARENA_TEAM_EVENT
            | opcode::SMSG_PETITION_SHOWLIST
            | opcode::SMSG_PETITION_SHOW_SIGNATURES
            | opcode::SMSG_PETITION_SIGN_RESULTS
            | opcode::SMSG_TURN_IN_PETITION_RESULTS
            | opcode::MSG_PETITION_DECLINE
            | opcode::MSG_PETITION_RENAME
            | opcode::MSG_TABARDVENDOR_ACTIVATE
            | opcode::MSG_SAVE_GUILD_EMBLEM
            | opcode::SMSG_GUILD_ROSTER
            | opcode::SMSG_GUILD_EVENT
            | opcode::SMSG_GUILD_COMMAND_RESULT
            | opcode::SMSG_GUILD_INVITE
            | opcode::SMSG_GUILD_DECLINE
            | opcode::SMSG_AUCTION_COMMAND_RESULT
            | opcode::SMSG_AUCTION_BIDDER_NOTIFICATION
            | opcode::SMSG_AUCTION_OWNER_NOTIFICATION
            | opcode::SMSG_AUCTION_REMOVED_NOTIFICATION
            | opcode::SMSG_TRIGGER_CINEMATIC
            | opcode::SMSG_CHAT_WRONG_FACTION
            | opcode::SMSG_EMOTE
            | opcode::SMSG_TEXT_EMOTE
            | opcode::SMSG_WHO
            | opcode::MSG_RANDOM_ROLL
            | opcode::MSG_BATTLEGROUND_PLAYER_POSITIONS
            | opcode::SMSG_QUERY_TIME_RESPONSE
            | opcode::SMSG_SERVER_MESSAGE
            | opcode::SMSG_FRIEND_STATUS
            | opcode::SMSG_GROUP_DECLINE
            | opcode::SMSG_GROUP_UNINVITE
            | opcode::SMSG_GROUP_SET_LEADER
            | opcode::SMSG_GROUP_DESTROYED
            | opcode::SMSG_QUEST_CONFIRM_ACCEPT
            | opcode::MSG_MINIMAP_PING
            | opcode::SMSG_LOOT_MASTER_LIST
            | opcode::SMSG_LOOT_ROLL
            | opcode::SMSG_LOOT_ROLL_WON
            | opcode::SMSG_LOOT_CLEAR_MONEY
            | opcode::SMSG_ITEM_PUSH_RESULT
            | opcode::SMSG_INITIALIZE_FACTIONS
            | opcode::SMSG_SET_FACTION_VISIBLE
            | opcode::SMSG_SET_FACTION_ATWAR
            | opcode::SMSG_PONG => Ok(crate::decode(messages::parse_server(op, body)?)),
            _ => Ok(messages::update_object::tbc::movement_relay(op, body)?
                .into_iter()
                .collect()),
        }
    }

    fn send(&mut self, opcode: u16, body: &[u8]) -> Result<()> {
        anyhow::ensure!(!self.writer_taken, "8606 connection has a split writer");
        send_8606(&mut self.stream, &self.outbound, opcode, body)
    }

    fn receive_until(&mut self, expected: u16) -> Result<Vec<u8>> {
        let timeout = reply_timeout(expected);
        let started = Instant::now();
        self.receive_matching(timeout, |op| op == expected, None)
            .map(|(_, body)| body)
            .with_context(|| {
                format!(
                    "waiting for 8606 opcode {expected:#06x} after {:?} (budget {timeout:?})",
                    started.elapsed()
                )
            })
    }

    fn receive_matching(
        &mut self,
        timeout: Duration,
        accepts: impl Fn(u16) -> bool,
        canceled: Option<&dyn Fn() -> bool>,
    ) -> Result<(u16, Vec<u8>)> {
        let deadline = Instant::now() + timeout;
        loop {
            let (opcode, body) = self.read_frame(Some(deadline), canceled)?;
            match opcode {
                opcode::SMSG_CHARACTER_LOGIN_FAILED => {
                    bail!("8606 character login refused: {:?}", body.first())
                }
                opcode::SMSG_WARDEN_DATA => self.handle_warden(&body)?,
                op if accepts(op) => return Ok((op, body)),
                opcode::SMSG_TUTORIAL_FLAGS => self.tutorial_flags = Some(body),
                _ => {}
            }
        }
    }
}

/// The sending half of an authenticated 8606 session.
pub struct TbcWorldWriter {
    stream: TcpStream,
    outbound: Arc<Mutex<Encrypter>>,
}

impl TbcWorldWriter {
    /// 8606 takes the full player GUID, with no packed prefix.
    pub fn report_pvp_afk(&mut self, guid: u64) -> Result<()> {
        self.send(opcode::CMSG_REPORT_PVP_AFK_TBC, &guid.to_le_bytes())
    }

    pub fn movement(&mut self, op: u16, info: &messages::MovementInfo) -> Result<()> {
        self.movement_with_ack(op, info, &[], &[])
    }

    /// A movement acknowledgement can frame the 8606 MovementInfo with extra words.
    pub fn movement_with_ack(
        &mut self,
        op: u16,
        info: &messages::MovementInfo,
        prefix: &[u8],
        suffix: &[u8],
    ) -> Result<()> {
        let mut body = Vec::with_capacity(prefix.len() + 80 + suffix.len());
        body.extend_from_slice(prefix);
        info.write_tbc_body(&mut body)?;
        body.extend_from_slice(suffix);
        self.send(op, &body)
    }

    pub fn send(&mut self, op: u16, body: &[u8]) -> Result<()> {
        send_8606(&mut self.stream, &self.outbound, op, body)
    }
}

impl Drop for TbcWorldWriter {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    mod warden_transport;

    use std::io::{Read, Write};
    use std::net::TcpListener;

    use benilla_srp::vanilla_header::HeaderCrypto;
    use benilla_srp::{password_verifier, GENERATOR, LARGE_SAFE_PRIME_LITTLE_ENDIAN};
    use num_bigint::BigUint;
    use sha1::{Digest, Sha1};

    use super::*;

    fn send_server(
        stream: &mut TcpStream,
        crypto: Option<&mut HeaderCrypto>,
        op: u16,
        body: &[u8],
    ) {
        let mut header = [0; 4];
        header[..2].copy_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        header[2..].copy_from_slice(&op.to_le_bytes());
        if let Some(crypto) = crypto {
            crypto.encrypter().encrypt(&mut header);
        }
        stream.write_all(&header).unwrap();
        stream.write_all(body).unwrap();
    }

    fn receive_client(stream: &mut TcpStream, crypto: Option<&mut HeaderCrypto>) -> (u32, Vec<u8>) {
        let mut header = [0; 6];
        stream.read_exact(&mut header).unwrap();
        if let Some(crypto) = crypto {
            crypto.decrypter().decrypt(&mut header);
        }
        let len = u16::from_be_bytes(header[..2].try_into().unwrap()) - 4;
        let op = u32::from_le_bytes(header[2..].try_into().unwrap());
        let mut body = vec![0; usize::from(len)];
        stream.read_exact(&mut body).unwrap();
        (op, body)
    }

    fn sha1(parts: &[&[u8]]) -> [u8; 20] {
        let mut h = Sha1::new();
        for part in parts {
            h.update(part);
        }
        h.finalize().into()
    }

    fn le32(value: BigUint) -> [u8; 32] {
        let bytes = value.to_bytes_le();
        let mut result = [0; 32];
        result[..bytes.len()].copy_from_slice(&bytes);
        result
    }

    fn fake_realmd(
        mut stream: TcpStream,
        world_addr: std::net::SocketAddr,
    ) -> [u8; SESSION_KEY_LENGTH] {
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut header = [0; 4];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(&header[..2], &[0, 5]);
        let mut body = vec![0; u16::from_le_bytes([header[2], header[3]]) as usize];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(&body[4..9], &[2, 4, 3, 0x9e, 0x21]);
        assert_eq!(&body[29..], b"\x04TEST");

        let salt = [0x4f; 32];
        let modulus = LARGE_SAFE_PRIME_LITTLE_ENDIAN;
        let n = BigUint::from_bytes_le(&modulus);
        let g = BigUint::from(GENERATOR);
        let verifier = BigUint::from_bytes_le(&password_verifier(
            &NormalizedString::new("test").unwrap(),
            &NormalizedString::new("fixture").unwrap(),
            &salt,
        ));
        let (b, public) = (1000u32..)
            .map(|secret| {
                let b = BigUint::from(secret);
                let public = le32((g.modpow(&b, &n) + &verifier * 3u8) % &n);
                (b, public)
            })
            .find(|(_, public)| public[31] != 0)
            .unwrap();
        let mut challenge = vec![0, 0, 0];
        challenge.extend_from_slice(&public);
        challenge.extend_from_slice(&[1, GENERATOR, 32]);
        challenge.extend_from_slice(&modulus);
        challenge.extend_from_slice(&salt);
        challenge.extend_from_slice(&[0; 17]); // checksum salt and security flags
        stream.write_all(&challenge).unwrap();

        let mut proof = [0; 75];
        stream.read_exact(&mut proof).unwrap();
        assert_eq!(proof[0], 1);
        let a_wire = &proof[1..33];
        let a = BigUint::from_bytes_le(a_wire);
        let u = BigUint::from_bytes_le(&sha1(&[a_wire, &public]));
        let secret = le32((a * verifier.modpow(&u, &n) % &n).modpow(&b, &n));
        let even: Vec<_> = secret.iter().copied().step_by(2).collect();
        let odd: Vec<_> = secret.iter().copied().skip(1).step_by(2).collect();
        let even_hash = sha1(&[&even]);
        let odd_hash = sha1(&[&odd]);
        let key = std::array::from_fn(|i| {
            if i % 2 == 0 {
                even_hash[i / 2]
            } else {
                odd_hash[i / 2]
            }
        });
        let modulus_hash = sha1(&[&modulus]);
        let generator_hash = sha1(&[&[GENERATOR]]);
        let xor: [u8; 20] = std::array::from_fn(|i| modulus_hash[i] ^ generator_hash[i]);
        let m1 = sha1(&[&xor, &sha1(&[b"TEST"]), &salt, a_wire, &public, &key]);
        assert_eq!(&proof[33..53], &m1);
        assert_eq!(&proof[53..73], &[0x77; 20]);
        let mut reply = vec![1, 0];
        reply.extend_from_slice(&sha1(&[a_wire, &m1, &key]));
        reply.extend_from_slice(&[0; 10]);
        stream.write_all(&reply).unwrap();

        let mut request = [0; 5];
        stream.read_exact(&mut request).unwrap();
        assert_eq!(request, [0x10, 0, 0, 0, 0]);
        let mut realm = vec![0, 0, 0, 0, 1, 0, 0, 0, 0];
        realm.extend_from_slice(b"Local 8606\0");
        realm.extend_from_slice(world_addr.to_string().as_bytes());
        realm.extend_from_slice(&[0, 0, 0, 0, 0, 1, 1, 1, 0, 0]);
        let mut list = vec![0x10];
        list.extend_from_slice(&(realm.len() as u16).to_le_bytes());
        list.extend_from_slice(&realm);
        stream.write_all(&list).unwrap();
        key
    }

    #[test]
    fn tbc_hover_grants_keep_the_packed_mover_and_ack_counter() {
        let body = [0x81, 0x2a, 0xab, 0x78, 0x56, 0x34, 0x12];
        for (op, expected) in [(0x00f4, true), (0x00f5, false)] {
            let events = TbcWorldEntry::decode_scene_fallback(op, &body).unwrap();
            assert!(matches!(
                events.as_slice(),
                [crate::SessionEvent::MoveMode {
                    guid: 0xab00_0000_0000_002a,
                    counter: 0x1234_5678,
                    mode: messages::MoveMode::Hover,
                    apply,
                }] if *apply == expected
            ));
            assert!(TbcWorldEntry::decode_scene_fallback(op, &body[..6]).is_err());
        }
    }

    #[test]
    fn tbc_login_budget_does_not_extend_roster_or_character_changes() {
        for op in [
            opcode::SMSG_CHAR_ENUM,
            opcode::SMSG_CHAR_CREATE,
            opcode::SMSG_CHAR_DELETE,
        ] {
            assert_eq!(reply_timeout(op), Duration::from_secs(10));
        }
        for op in [opcode::SMSG_AUTH_RESPONSE, opcode::SMSG_LOGIN_VERIFY_WORLD] {
            assert_eq!(reply_timeout(op), Duration::from_secs(30));
        }
    }

    #[test]
    fn tbc_loopback_world_entry_reads_roster_and_spawn() {
        loopback_entry(Duration::ZERO, Duration::ZERO);
    }

    #[test]
    #[ignore = "wall-clock regression for a slow world authentication response"]
    fn tbc_delayed_world_auth() {
        loopback_entry(Duration::from_secs(11), Duration::ZERO);
    }

    #[test]
    #[ignore = "wall-clock regression for a slow map transfer at login"]
    fn tbc_delayed_world_spawn() {
        loopback_entry(Duration::ZERO, Duration::from_secs(11));
    }

    fn loopback_entry(auth_delay: Duration, spawn_delay: Duration) {
        let peer = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = peer.local_addr().unwrap();
        let realmd = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let realmd_address = realmd.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let key = fake_realmd(realmd.accept().unwrap().0, address);
            let (mut stream, _) = peer.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            send_server(
                &mut stream,
                None,
                opcode::SMSG_AUTH_CHALLENGE,
                &[1, 2, 3, 4],
            );
            let (op, auth) = receive_client(&mut stream, None);
            assert_eq!(op, u32::from(opcode::CMSG_AUTH_SESSION));
            assert_eq!(&auth[..4], &u32::from(tbc::CLIENT_BUILD).to_le_bytes());
            assert_eq!(&auth[8..13], b"TEST\0");

            std::thread::sleep(auth_delay);
            let mut cipher = HeaderCrypto::from_tbc_session_key(&key);
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_AUTH_RESPONSE,
                &[messages::AUTH_OK],
            );
            assert_eq!(
                receive_client(&mut stream, Some(&mut cipher)),
                (u32::from(opcode::CMSG_CHAR_ENUM), vec![])
            );
            let mut tutorial_flags = [0; 32];
            tutorial_flags[2] = 8;
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_TUTORIAL_FLAGS,
                &tutorial_flags,
            );
            let mut roster = vec![1];
            roster.extend_from_slice(&42u64.to_le_bytes());
            roster.extend_from_slice(b"Test\0");
            roster.extend_from_slice(&[0; 9 + 41 + 20 * 9]);
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_CHAR_ENUM,
                &roster,
            );
            assert_eq!(
                receive_client(&mut stream, Some(&mut cipher)),
                (
                    u32::from(opcode::CMSG_PLAYER_LOGIN),
                    42u64.to_le_bytes().to_vec()
                )
            );
            std::thread::sleep(spawn_delay);
            let mut spawn = [0; 20];
            spawn[..4].copy_from_slice(&530u32.to_le_bytes());
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_LOGIN_VERIFY_WORLD,
                &spawn,
            );
            let (op, movement) = receive_client(&mut stream, Some(&mut cipher));
            assert_eq!(op, u32::from(opcode::MSG_MOVE_START_FORWARD));
            assert_eq!(movement.len(), 29);
            assert_eq!(&movement[..9], &[1, 0, 0, 0, 0, 65, 1, 0, 0]);
            assert_eq!(&movement[9..13], &(-8949.0f32).to_le_bytes());
            assert_eq!(
                receive_client(&mut stream, Some(&mut cipher)),
                (
                    u32::from(opcode::CMSG_ATTACKSWING),
                    77u64.to_le_bytes().to_vec()
                )
            );
            assert_eq!(
                receive_client(&mut stream, Some(&mut cipher)),
                (u32::from(opcode::CMSG_ATTACKSTOP), Vec::new())
            );
            assert_eq!(
                receive_client(&mut stream, Some(&mut cipher)),
                (0x03E3, vec![1, 0, 3, 0, 5, 0, 7, 0])
            );
            let mut objects = vec![2, 0, 0, 0, 0];
            objects.extend_from_slice(&[3, 1, 42, 4, 0x21]); // self, living
            objects.extend_from_slice(&[0; 4 + 1 + 4]); // flags, extra flags, time
            for value in [-8949.0f32, -132.0, 83.5, 0.5] {
                objects.extend_from_slice(&value.to_le_bytes());
            }
            objects.extend_from_slice(&[0; 4]); // fall time
            for speed in [2.5f32, 7.0, 4.5, 4.0, 2.5, 7.0, 4.5, 3.14] {
                objects.extend_from_slice(&speed.to_le_bytes());
            }
            objects.extend_from_slice(&[1, 16, 0, 0, 0, 25, 0, 0, 0]); // player field 4
            objects.extend_from_slice(&[2, 1, 77, 5, 0x40]); // stationary game object
            for value in [-8950.0f32, -139.0, 84.0, 1.0] {
                objects.extend_from_slice(&value.to_le_bytes());
            }
            objects.extend_from_slice(&[0]); // empty field delta
            let mut compressed = (objects.len() as u32).to_le_bytes().to_vec();
            let mut encoder =
                flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::fast());
            encoder.write_all(&objects).unwrap();
            encoder.finish().unwrap();
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_COMPRESSED_UPDATE_OBJECT,
                &compressed,
            );
            let mut relay = vec![1, 42]; // packed guid
            relay.extend_from_slice(&1u32.to_le_bytes()); // forward
            relay.push(0); // extra flags
            relay.extend_from_slice(&321u32.to_le_bytes());
            for value in [-8948.0f32, -132.0, 83.5, 0.5] {
                relay.extend_from_slice(&value.to_le_bytes());
            }
            relay.extend_from_slice(&0u32.to_le_bytes()); // fall time
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::MSG_MOVE_HEARTBEAT,
                &relay,
            );
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_DESTROY_OBJECT,
                &77u64.to_le_bytes(),
            );
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_CANCEL_AUTO_REPEAT,
                &[],
            );
            for size in [2, 3, 5] {
                send_server(&mut stream, Some(&mut cipher), 0x0376, &[0, 0, 0, 0, size]);
            }
            // 8606 meeting stone: full GUID, area ID, timeout in milliseconds.
            let mut summon = 1231u64.to_le_bytes().to_vec();
            summon.extend_from_slice(&3483u32.to_le_bytes());
            summon.extend_from_slice(&120_000u32.to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x02AB, &summon);
            let mut boot = 60_000u32.to_le_bytes().to_vec();
            boot.extend_from_slice(&0u32.to_le_bytes());
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_RAID_GROUP_ONLY,
                &boot,
            );
            let saves: Vec<u8> = [2_u32, 547, 900, 42, 0, 249, 7200, 81, 1]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect();
            for body in [&saves[..], &[0; 4][..]] {
                send_server(
                    &mut stream,
                    Some(&mut cipher),
                    opcode::SMSG_RAID_INSTANCE_INFO,
                    body,
                );
            }
            let mut wave = 0xF130_0033_3C00_0010_u64.to_le_bytes().to_vec();
            wave.extend_from_slice(&17_000_u32.to_le_bytes());
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_AREA_SPIRIT_HEALER_TIME,
                &wave,
            );
            let mut init = Vec::new();
            for field in [530u32, 3483, 3563] {
                init.extend_from_slice(&field.to_le_bytes());
            }
            init.extend_from_slice(&1u16.to_le_bytes());
            init.extend_from_slice(&2474u32.to_le_bytes());
            init.extend_from_slice(&50u32.to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x2c2, &init);
            let delta = [2474u32.to_le_bytes(), 51u32.to_le_bytes()].concat();
            send_server(&mut stream, Some(&mut cipher), 0x2c3, &delta);
            let mut entry = 27474u32.to_le_bytes().to_vec();
            entry.extend_from_slice(b"Gloves\0");
            entry.extend_from_slice(&10u32.to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x2c5, &entry);
            let mut modifier = vec![3, 11];
            modifier.extend_from_slice(&(-4000i32).to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x266, &modifier);
            send_server(&mut stream, Some(&mut cipher), 0x267, &modifier);
            // Literal 8606 wire numbers guard against using the later expansion's offsets.
            let light = [1u32, 2, 300].map(u32::to_le_bytes).concat();
            send_server(&mut stream, Some(&mut cipher), 0x411, &light);
            let mut totem = vec![1];
            totem.extend_from_slice(&78u64.to_le_bytes());
            totem.extend_from_slice(&120_000u32.to_le_bytes());
            totem.extend_from_slice(&8075u32.to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x412, &totem);
            // 8606 Counterspell against Pyroblast: packed caster and target GUIDs.
            let mut interrupt = vec![0x03, 0xd2, 0x04];
            for field in [2139u32, 1, 68, 1] {
                interrupt.extend_from_slice(&field.to_le_bytes());
            }
            interrupt.extend_from_slice(&[0x81, 0xa9, 0xf1]);
            interrupt.extend_from_slice(&36819u32.to_le_bytes());
            send_server(&mut stream, Some(&mut cipher), 0x24c, &interrupt);
            send_server(
                &mut stream,
                Some(&mut cipher),
                opcode::SMSG_WARDEN_DATA,
                &[],
            );
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let logon = crate::logon_tbc(
            &realmd_address.to_string(),
            "test",
            "fixture",
            u32::from_be_bytes(*b"zhCN"),
            |salt, _| {
                assert_eq!(salt, &[0; 16]);
                Ok([0x77; 20])
            },
        )
        .unwrap();
        assert_eq!(logon.realms.len(), 1);
        let mut client =
            TbcWorldEntry::authenticate(&logon.realms[0].address, "test", &logon.session_key, &[])
                .unwrap();
        let roster = client.characters().unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].name, "Test");
        assert_eq!(client.enter(roster[0].guid).unwrap().map, 530);
        let flags = client.take_tutorial_flags().expect("flags before roster");
        assert_eq!(flags.len(), 32);
        assert_eq!(flags[2], 8);
        let mut writer = client.take_writer().unwrap();
        writer
            .movement(
                opcode::MSG_MOVE_START_FORWARD,
                &messages::MovementInfo {
                    flags: 1,
                    flags2: 0,
                    timestamp: 321,
                    position: crate::wire::Vector3d {
                        x: -8949.0,
                        y: -132.0,
                        z: 83.5,
                    },
                    orientation: 0.5,
                    transport: None,
                    pitch: 0.0,
                    fall_time: 0,
                    jump: None,
                },
            )
            .unwrap();
        writer
            .send(opcode::CMSG_ATTACKSWING, &77u64.to_le_bytes())
            .unwrap();
        writer.send(opcode::CMSG_ATTACKSTOP, &[]).unwrap();
        writer.report_pvp_afk(0x0007_0005_0003_0001).unwrap();
        let batch = client.poll_scene().unwrap();
        let [crate::SessionEvent::ObjectCreate {
            guid: 42,
            position: player,
            speeds,
            fields,
            ..
        }, crate::SessionEvent::ObjectCreate {
            guid: 77,
            position: object,
            ..
        }] = batch.as_slice()
        else {
            panic!("unexpected initial 8606 scene");
        };
        assert_eq!(*player, [-8949.0, -132.0, 83.5]);
        assert_eq!(speeds.unwrap().run, 7.0);
        assert_eq!(fields.raw_fields().collect::<Vec<_>>(), vec![(4, 25)]);
        assert_eq!(*object, [-8950.0, -139.0, 84.0]);
        let events = client.poll_scene().unwrap();
        assert!(matches!(events.as_slice(), [crate::SessionEvent::UnitMove {
            guid: 42, position, flags: 1, time: 321, verb: crate::RelayVerb::Heartbeat, ..
        }] if *position == [-8948.0, -132.0, 83.5]));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::ObjectDestroyed(77)]
        ));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::CancelAutoRepeat { guid: 42 }]
        ));
        for size in [2, 3, 5] {
            assert!(matches!(
                client.poll_scene().unwrap().as_slice(),
                [crate::SessionEvent::ArenaError {
                    error: 0,
                    team_type: Some(actual),
                }] if *actual == size
            ));
        }
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::SummonRequest {
                summoner: 1231,
                zone: 3483,
                delay_ms: 120_000,
            }]
        ));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::RaidGroupOnly {
                delay_ms: 60_000,
                reason: 0,
            }]
        ));
        let saved = client.poll_scene().unwrap();
        let [crate::SessionEvent::RaidInstanceInfo { entries }] = saved.as_slice() else {
            panic!("missing 8606 lockouts");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (
                entries[0].map,
                entries[0].instance,
                entries[0].reset,
                entries[0].difficulty
            ),
            (547, 42, 900, 1)
        );
        assert_eq!(
            (
                entries[1].map,
                entries[1].instance,
                entries[1].reset,
                entries[1].difficulty
            ),
            (249, 81, 7200, 0)
        );
        assert!(entries.iter().all(|e| e.locked && !e.extended));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::RaidInstanceInfo { entries }] if entries.is_empty()
        ));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::AreaSpiritHealerTime {
                healer: 0xF130_0033_3C00_0010,
                ms: 17_000,
            }]
        ));
        for (expected_scope, progress) in [(Some((530, 3483, 3563)), 50), (None, 51)] {
            assert!(matches!(
                client.poll_scene().unwrap().as_slice(),
                [crate::SessionEvent::WorldStates { scope, states }]
                    if *scope == expected_scope && states.as_slice() == [(2474, progress)]
            ));
        }
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::ItemName { entry: 27474, name: Some((name, 10)) }] if name == "Gloves"
        ));
        for expected in [true, false] {
            assert!(matches!(
                client.poll_scene().unwrap().as_slice(),
                [crate::SessionEvent::SpellModifier { flat, mask_bit: 3, op: 11, value: -4000 }]
                    if *flat == expected
            ));
        }
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::OverrideLight(
                messages::OverrideLight {
                    light: 1,
                    override_id: 2,
                    transition_ms: 300,
                }
            )]
        ));
        assert!(matches!(
            client.poll_scene().unwrap().as_slice(),
            [crate::SessionEvent::TotemCreated(messages::TotemCreated {
                slot: 1,
                guid: 78,
                duration_ms: 120_000,
                spell_id: 8075,
            })]
        ));
        let events = client.poll_scene().unwrap();
        let [crate::SessionEvent::SpellLogExecute(log)] = events.as_slice() else {
            panic!("missing TBC spell execution log");
        };
        assert_eq!((log.caster, log.spell_id), (1234, 2139));
        let [(68, rows)] = log.effects.as_slice() else {
            panic!("missing interrupt effect");
        };
        assert!(matches!(
            rows.as_slice(),
            [messages::ExecuteLog::InterruptCast {
                target: 0xf1000000000000a9,
                spell_id: 36819
            }]
        ));
        assert_eq!(opcode::CMSG_TOTEM_DESTROYED_TBC, 0x413);
        assert!(client.poll_scene().err().unwrap().is::<TbcWardenRequired>());
        server.join().unwrap();
    }
}

#[test]
fn tbc_channel_reports_only_one_interruption_per_start() {
    for _ in 0..2 {
        let mut channel = ChannelInterrupt {
            spell: 689,
            reported: false,
        };
        assert!(!channel.duplicate(172, 0x25));
        assert!(!channel.duplicate(689, 0x24));
        assert!(!channel.duplicate(689, 0x25));
        assert!(channel.duplicate(689, 0x25));
        assert!(!channel.duplicate(689, 0x24));
    }
}
