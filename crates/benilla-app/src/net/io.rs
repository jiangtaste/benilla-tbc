//! The background networking threads, the socket half of the net bridge.
//!
//! [`spawn_net`]'s read thread parks pre-logon for a [`LoginRequest`], logs on to realmd, then
//! holds the realmd link at the logon park, serving realm list queries, until the app names a realm
//! or closes the logon; a world attempt that fails returns there. Past the world handshake it parks
//! at character select until the app picks a guid; a new login supersedes either park. The pick
//! closes the realmd link, sends `CMSG_PLAYER_LOGIN` and announces the connection without waiting
//! for the verdict, as the reference's world is already loading when it sends the login, so the
//! destination's tiles stream a round trip early. A logout or a later `SMSG_CHARACTER_LOGIN_FAILED`
//! ends the world session, announced as a [`SessionEvent::Disconnected`] with
//! [`SessionEnd::LoggedOut`], and parks at character select again on the same link. A stream
//! failure emits it with [`SessionEnd::Lost`] and re-parks for credentials. All policy lives in
//! [`crate::login`] and [`crate::char_select`]; this thread only sequences and never sleeps.
//!
//! One long-lived write thread drains [`ClientCommand`](super::ClientCommand)s; each world entry
//! hands it the [`WorldWriter`] over a swap channel, and a logout takes it back, so there is only
//! ever one writer.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use benilla_assets::LockRecover;
use benilla_protocol::{
    messages, AuthReject, CharAction, LoginStage, Poll, RosterCause, SessionEnd, SessionEvent,
    WardenRefused, WorldReader, WorldSession, WorldWriter,
};
use crossbeam_channel::{Receiver, Sender};

use super::{CharRequest, ClientCommand, ParkRequest, ParkSender, RealmRequest};

mod tbc;
pub(crate) use tbc::{local_tbc_world, LocalTbcLogin};

/// The inbound census: every packet off the world socket, and the unix ms of the latest, which
/// tell a silent server from a dead socket for the runaway watch ([`crate::net::motion`]).
pub(crate) static INBOUND_PACKETS: AtomicU64 = AtomicU64::new(0);
static LAST_INBOUND_UNIX_MS: AtomicU64 = AtomicU64::new(0);

/// The world connection's byte counters, `GetNetStats`' bandwidths: each message read counts its
/// opcode and body (`0x633354`), each send its opcode word and body (`0x632be0`); both wrap as the
/// reference's 32-bit counters and reset as the connection opens (`0x63208b`, `0x632091`).
static WORLD_BYTES_IN: AtomicU32 = AtomicU32::new(0);
static WORLD_BYTES_OUT: AtomicU32 = AtomicU32::new(0);
/// Whether the outbound opcode trace (tag `out`) is armed.
static TRACE_OUT: AtomicBool = AtomicBool::new(false);

/// Counts one packet, parsed or skipped: either proves the socket is alive.
/// One dungeon finder send on the wire.
fn lfg_send(w: &mut WorldWriter, request: benilla_ui::script::LfgRequest) -> anyhow::Result<()> {
    use benilla_ui::script::LfgRequest as R;
    match request {
        R::GetStatus => w.lfg_get_status(),
        R::Tbc(_) | R::TbcAutoJoin(_) | R::TbcAutoFill(_) => Ok(()),
        R::PlayerLockInfo => w.lfg_player_lock_info_request(),
        R::PartyLockInfo => w.lfg_party_lock_info_request(),
        R::Join {
            roles,
            no_partial_clear,
            achievements,
            slots,
            needs,
            comment,
        } => w.lfg_join(&benilla_protocol::messages::LfgJoin {
            roles,
            no_partial_clear,
            achievements,
            slots: &slots,
            needs,
            comment: &comment,
        }),
        R::Leave => w.lfg_leave(),
        R::ProposalResult { id, accept } => w.lfg_proposal_result(id, accept),
        R::SetRoles(roles) => w.lfg_set_roles(roles),
        R::BootVote(vote) => w.lfg_set_boot_vote(vote),
        R::Teleport(out) => w.lfg_teleport(out),
        R::SetComment(comment) => w.lfg_set_comment(&comment),
        R::LfrJoin(key) => w.lfr_join(key),
        R::LfrLeave(key) => w.lfr_leave(key),
    }
}

fn note_inbound() {
    INBOUND_PACKETS.fetch_add(1, Ordering::Relaxed);
    LAST_INBOUND_UNIX_MS.store(unix_ms(), Ordering::Relaxed);
}

/// Wall-clock unix ms, the clock two processes' traces share (the trace header's `t0`).
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `(packets seen, ms since the last one)`.
pub(crate) fn inbound_census() -> (u64, Option<u64>) {
    let last = LAST_INBOUND_UNIX_MS.load(Ordering::Relaxed);
    (
        INBOUND_PACKETS.load(Ordering::Relaxed),
        (last != 0).then(|| unix_ms().saturating_sub(last)),
    )
}

/// One login attempt and the abandon generation at submit time; the thread discards the attempt
/// at its next stage boundary once a Cancel has moved the counter. A counter, since a flag cleared
/// by the next submit would un-cancel the attempt in flight.
#[derive(Clone)]
pub(crate) struct LoginRequest {
    pub(crate) user: String,
    pub(crate) pass: String,
    /// The realmlist to dial, `host[:port]`, per attempt so an edit mid-dial cannot retarget the
    /// connection in flight.
    pub(crate) host: String,
    pub(crate) generation: u64,
}

/// The park-answer receivers: credentials, and the realm and character requests on the one
/// ordered channel ([`ParkRequest`]).
pub(super) struct Parks {
    pub(super) login_rx: Receiver<LoginRequest>,
    pub(super) park_rx: Receiver<ParkRequest>,
    /// The screen asks for the roster itself ([`CharRequest::Enumerate`], the stock glue's
    /// `GetCharacterListUpdate`); false, with no stock glue VM up, the IO thread enumerates on
    /// reaching the character park and after a create or delete. Read as each world park is
    /// entered; the app sets it as it installs the VM that runs ([`super::RosterPolicy`]).
    pub(super) screen_asks_roster: Arc<AtomicBool>,
}

/// World sessions begun this process, each numbered from 1; the events a session sends carry its
/// number, so a reply is told from an older link's.
static WORLD_EPOCH: AtomicU64 = AtomicU64::new(0);

/// How long a realm-list query waits for realmd; the park serving it is deaf that long.
const REALM_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

/// The reference's 30 s ping timer. vmangos kicks a socket whose pings come faster than 27 s apart
/// more than twice (`WorldSocket::_HandlePing`), so this must not shrink.
const PING_INTERVAL: Duration = Duration::from_secs(30);

/// Round trips [`PingClock`] keeps: 15. The reference's ring (`conn+0x2e54`) has 16 slots, but
/// `read == write` means empty and the pong handler advances the read index, so at most 15 are
/// ever averaged.
const RTT_RING: usize = 15;

/// The connection's ping stats, the reference's per-connection block (`conn+0x2e54` ring,
/// `+0x2e94/+0x2e98` head and tail, `+0x2e4c` send stamp, `+0x2e50` expected sequence) under one
/// lock, as `conn+0x2ea8` guards it for the pong handler (`0x6325e5`) and `GetNetStats`
/// (`0x6320d8`).
///
/// The write thread stamps each `CMSG_PING`; the read thread times the `SMSG_PONG` the instant it
/// lands, as the reference's receive path hands it to the pong handler inline, since timing it in
/// the frame drain would add a client frame to every reading; the app reads
/// [`Self::avg_latency_ms`].
#[derive(Default)]
pub(crate) struct PingClock {
    /// Sequence of the latest ping sent, counting from 1 per connection.
    pub(crate) sequence: u32,
    /// When that ping went out; before the first, when the connect completed (`0x6320aa`).
    pub(crate) sent_at: Option<Instant>,
    /// The last round trip (ms), sent as the next ping's `lastRtt` as the reference does.
    pub(crate) last_rtt_ms: Option<u32>,
    /// The latest [`RTT_RING`] round trips (ms), oldest first.
    rtt_ring: std::collections::VecDeque<u32>,
    /// When the world connection's connect completed (stored at `0x632085`); `None` before the first.
    opened_at: Option<Instant>,
}

impl PingClock {
    fn begin_ping(&mut self) -> (u32, u32) {
        self.sequence = self.sequence.wrapping_add(1);
        self.sent_at = Some(Instant::now());
        (self.sequence, self.last_rtt_ms.unwrap_or(0))
    }

    /// The pong handler: times and files one `SMSG_PONG`; a mismatched sequence is dropped, as in
    /// the reference.
    pub(crate) fn record_pong(&mut self, sequence: u32) -> Option<u32> {
        let sent = self.sent_at.filter(|_| self.sequence == sequence)?;
        let rtt = sent.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        self.file_rtt(rtt);
        Some(rtt)
    }

    /// The filing half of [`Self::record_pong`], apart so a test can give exact milliseconds.
    pub(crate) fn file_rtt(&mut self, rtt: u32) {
        self.last_rtt_ms = Some(rtt);
        if self.rtt_ring.len() == RTT_RING {
            self.rtt_ring.pop_front();
        }
        self.rtt_ring.push_back(rtt);
    }

    /// `GetNetStats`' latency: the unsigned truncating mean of the samples present (`div`); `None`
    /// when empty, which the UI shows as the reference's 0.
    pub(crate) fn avg_latency_ms(&self) -> Option<u32> {
        if self.rtt_ring.is_empty() {
            return None;
        }
        let sum: u64 = self.rtt_ring.iter().map(|&ms| u64::from(ms)).sum();
        Some((sum / self.rtt_ring.len() as u64) as u32)
    }

    /// Forgets this connection's measurements; the connect and send stamps stay.
    pub(crate) fn clear(&mut self) {
        *self = Self {
            opened_at: self.opened_at,
            sent_at: self.sent_at,
            ..Self::default()
        };
    }

    /// The connection opens (`0x632060`): the connect stamp (`0x632085`), the byte counters
    /// (`0x63208b`, `0x632091`) and the ring (`0x632097`, `0x63209d`) reset, and the send stamp
    /// set to now (`0x6320a3`-`0x6320aa`).
    pub(crate) fn open(&mut self) {
        self.clear();
        let now = Instant::now();
        self.opened_at = Some(now);
        self.sent_at = Some(now);
        WORLD_BYTES_IN.store(0, Ordering::Relaxed);
        WORLD_BYTES_OUT.store(0, Ordering::Relaxed);
    }

    /// `GetNetStats`' counters (`0x6320d0`); `None` before any connection.
    pub(crate) fn stats(&self) -> Option<benilla_ui::script::NetStats> {
        let opened = self.opened_at?;
        Some(benilla_ui::script::NetStats {
            bytes_in: WORLD_BYTES_IN.load(Ordering::Relaxed),
            bytes_out: WORLD_BYTES_OUT.load(Ordering::Relaxed),
            age_ms: opened.elapsed().as_millis().min(u128::from(u32::MAX)) as u32,
            latency_ms: self.avg_latency_ms().unwrap_or(0),
        })
    }
}

/// A received message's bytes: its 2-byte opcode and its body (`0x633354`).
fn count_received(_opcode: u16, body_len: usize) {
    WORLD_BYTES_IN.fetch_add(received_bytes(body_len), Ordering::Relaxed);
}

/// What [`count_received`] adds: the message store's size, opcode included (`0x63334b`).
fn received_bytes(body_len: usize) -> u32 {
    body_len as u32 + 2
}

/// A sent message's bytes: its 4-byte opcode word and its body (`0x632be0`), and the outbound trace.
fn count_sent<const TBC: bool>(opcode: u16, body_len: usize) {
    WORLD_BYTES_OUT.fetch_add(sent_bytes(body_len), Ordering::Relaxed);
    if TRACE_OUT.load(Ordering::Relaxed) {
        trace_out(opcode, body_len, TBC);
    }
}

/// What [`count_sent`] adds: the store's unread bytes, the opcode word included (`0x632b68`).
fn sent_bytes(body_len: usize) -> u32 {
    body_len as u32 + 4
}

/// Cap on send warnings per connection, so a movement stream during an outage cannot flood the log.
const SEND_WARN_CAP: u32 = 8;

/// What one wake-up at the character park asked for, so every jump out is made outside `select!`.
enum Parked {
    /// `CMSG_PLAYER_LOGIN` with this guid.
    Play(u64),
    /// A create or delete was serviced in place; its result byte still has to go out.
    Acted(CharAction, u8),
    /// `CMSG_CHAR_ENUM` was serviced in place; the roster is re-emitted, with no result.
    Listed,
    /// A Warden exchange benilla cannot answer ended the roster: the login fails for good.
    Refused(String),
    /// Stay parked: a realm-list refresh, or a Cancel over this screen.
    StayPut,
    /// Drop the parked world session and dial this realm under the abandon generation its ask
    /// carried.
    Realm(benilla_protocol::RealmInfo, u64),
    /// Drop the parked world session and return to the logon park.
    Leave,
    /// Select's Back: return to the pre-logon park.
    Repark,
    /// A new login: drop the session and the logon, and run it.
    Login(LoginRequest),
    /// The app dropped a channel end.
    Exit,
}

/// How one connection cycle ended; a stream failure is the `Err` of `Result`. A logout and a
/// refused character login end no cycle: the link goes back to character select.
enum Cycle {
    /// The app dropped a channel end: end the read thread.
    Exit,
    /// Back to the pre-logon park with nothing to announce: a pre-roster failure (already
    /// reported), a canceled attempt, or select's Back ([`CharRequest::Abandon`]).
    Repark,
}

/// What the read thread hands the write thread on the swap channel, in order.
pub(super) enum WriterSwap {
    /// A world entry's writer. `fresh_link` is the connection's first entry, whose ping block
    /// starts empty; a later entry on the same link keeps it, as the reference's lives on the
    /// connection (`conn+0x2e54`).
    Install {
        writer: WorldWriter,
        fresh_link: bool,
    },
    /// The world session is over and the link kept: the writer goes back to the read thread on
    /// this reply, and commands drop until the next install.
    Reclaim(Sender<WorldWriter>),
}

/// Everything [`spawn_net`] hands the app.
pub(super) struct NetHandles {
    pub(super) events: Receiver<SessionEvent>,
    pub(super) commands: Sender<ClientCommand>,
    pub(super) pick: ParkSender<CharRequest>,
    pub(super) realm: ParkSender<RealmRequest>,
    pub(super) screen_asks_roster: Arc<AtomicBool>,
    pub(super) login: Sender<LoginRequest>,
    pub(super) login_abandon: Arc<AtomicU64>,
    pub(super) ping: Arc<Mutex<PingClock>>,
}

/// Spawns the read thread with its park and cycle loop, and the one long-lived write thread.
pub(super) fn spawn_net(
    connect: bool,
    tbc: Option<crate::TbcSceneConnection>,
    tbc_login: bool,
) -> NetHandles {
    // The byte counters and the outbound opcode trace (tag `out`), armed before any thread can send.
    TRACE_OUT.store(benilla_assets::trace::enabled_for("out"), Ordering::Relaxed);
    benilla_protocol::observe_sends(if tbc.is_some() || tbc_login {
        count_sent::<true>
    } else {
        count_sent::<false>
    });
    benilla_protocol::observe_receives(count_received);
    let (events_tx, events_rx) = crossbeam_channel::unbounded();
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (park_tx, park_rx) = crossbeam_channel::unbounded::<ParkRequest>();
    let screen_asks_roster = Arc::new(AtomicBool::new(false));
    let policy = Arc::clone(&screen_asks_roster);
    let (login_tx, login_rx) = crossbeam_channel::unbounded::<LoginRequest>();
    let login_abandon = Arc::new(AtomicU64::new(0));
    let ping_clock = Arc::new(Mutex::new(PingClock::default()));
    if let Some(connection) = tbc {
        let clock = Arc::clone(&ping_clock);
        thread::Builder::new()
            .name("wow-net-8606".into())
            .spawn(move || {
                if let Err(err) = stream_tbc_scene(connection, &events_tx, cmd_rx, &clock) {
                    let _ = events_tx.send(SessionEvent::Disconnected {
                        reason: format!("8606 world scene: {err:#}"),
                        end: SessionEnd::Lost,
                    });
                }
            })
            .expect("spawn 8606 world scene connection");
    } else if tbc_login {
        let clock = Arc::clone(&ping_clock);
        let abandon = Arc::clone(&login_abandon);
        thread::Builder::new()
            .name("wow-net-8606".into())
            .spawn(move || {
                tbc::run(
                    Parks {
                        login_rx,
                        park_rx,
                        screen_asks_roster: policy,
                    },
                    events_tx,
                    cmd_rx,
                    abandon,
                    clock,
                );
            })
            .expect("spawn 8606 login");
    } else if connect {
        // Warden's checks read the install through the app's host from the first connect on.
        crate::warden::install_host();
        // The writer thread outlives connections; the read thread hands it each world entry's
        // WorldWriter and takes it back after a logout.
        let (writer_tx, writer_rx) = crossbeam_channel::unbounded::<WriterSwap>();
        let clock = Arc::clone(&ping_clock);
        // `SMSG_PONG` is timed on the read thread, where it lands ([`PingClock`]).
        let read_clock = Arc::clone(&ping_clock);
        let abandon = Arc::clone(&login_abandon);
        let writer_park = park_tx.clone();
        thread::Builder::new()
            .name("wow-net-write".into())
            .spawn(move || {
                // Latency-sensitive: movement packets queue here (thread QoS).
                benilla_world::thread_qos::promote_current_thread(
                    benilla_world::thread_qos::QosClass::UserInitiated,
                );
                writer_loop(&cmd_rx, writer_rx, &clock, Some(&writer_park))
            })
            .expect("spawn wow-net-write thread");
        thread::Builder::new()
            .name("wow-net".into())
            .spawn(move || {
                benilla_world::thread_qos::promote_current_thread(
                    benilla_world::thread_qos::QosClass::UserInitiated,
                );
                let parks = Parks {
                    login_rx,
                    park_rx,
                    screen_asks_roster: policy,
                };
                // Opcodes already reported for trailing bytes, once per process.
                let mut tails_announced = std::collections::HashSet::new();
                loop {
                    // A cycle starts with no measurements. `writer_loop` clears again on the new
                    // writer, since the keepalive can still fire on the stale one until then.
                    read_clock.lock_recover().clear();
                    match run(
                        &events_tx,
                        &writer_tx,
                        &parks,
                        &abandon,
                        &read_clock,
                        &mut tails_announced,
                    ) {
                        Ok(Cycle::Exit) => return,
                        Ok(Cycle::Repark) => {}
                        Err(e) => {
                            // A stream failure; a displacement kick arrives as a bare EOF. No
                            // sleep: what follows is the app's policy.
                            bevy::log::error!("net: {e:#}");
                            if events_tx
                                .send(SessionEvent::Disconnected {
                                    reason: format!("disconnected: {e:#}"),
                                    end: SessionEnd::Lost,
                                })
                                .is_err()
                            {
                                return; // app exited mid-failure
                            }
                        }
                    }
                }
            })
            .expect("spawn wow-net thread");
    }
    // Not connecting (capture mode): the channel ends drop here, sends become ignored `Err`s and
    // the event stream stays empty.
    NetHandles {
        events: events_rx,
        commands: cmd_tx,
        pick: ParkSender::park(park_tx.clone()),
        realm: ParkSender::park(park_tx),
        screen_asks_roster,
        login: login_tx,
        login_abandon,
        ping: ping_clock,
    }
}

fn stream_tbc_scene(
    connection: crate::TbcSceneConnection,
    events: &Sender<SessionEvent>,
    commands: Receiver<ClientCommand>,
    ping_clock: &Arc<Mutex<PingClock>>,
) -> Result<()> {
    let crate::TbcSceneConnection {
        mut session,
        character,
    } = connection;
    let spawn = session.enter(character.guid)?;
    let tutorial_flags = session.take_tutorial_flags();
    if benilla_assets::trace::enabled_for("tbc-gameplay") {
        benilla_assets::trace::line(
            "tbc-gameplay",
            &format!("login tutorial flags {tutorial_flags:?}"),
        );
    }
    let chat_language = messages::faction_language(character.race);
    let character_guid = character.guid;
    let mut writer = session.take_writer()?;
    ping_clock.lock_recover().open();
    let write_clock = Arc::clone(ping_clock);
    let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(0);
    let writing = thread::Builder::new()
        .name("wow-net-write-8606".into())
        .spawn(move || -> Result<()> {
            let mut keepalive = crossbeam_channel::after(PING_INTERVAL);
            loop {
                crossbeam_channel::select! {
                    recv(stop_rx) -> _ => return Ok(()),
                    recv(commands) -> cmd => match cmd {
                        Ok(cmd) => send_tbc_command(&mut writer, cmd, chat_language, character_guid)?,
                        Err(_) => return Ok(()),
                    },
                    recv(keepalive) -> _ => {
                        let (sequence, last_rtt) = write_clock.lock_recover().begin_ping();
                        let mut ping = [0u8; 8];
                        ping[..4].copy_from_slice(&sequence.to_le_bytes());
                        ping[4..].copy_from_slice(&last_rtt.to_le_bytes());
                        writer.send(messages::opcode::CMSG_PING, &ping)?;
                        keepalive = crossbeam_channel::after(PING_INTERVAL);
                    }
                }
            }
        })?;
    let initial = [
        SessionEvent::Connected {
            self_guid: character.guid,
            name: character.name,
            billing_time_rested: 0,
            expansion: 1,
            tutorial_flags,
            addon_info: None,
        },
        SessionEvent::Worldport {
            map_id: spawn.map,
            position: spawn.position,
            orientation: spawn.facing,
            needs_ack: false,
        },
    ];
    let read_result = (|| -> Result<()> {
        for event in initial {
            if benilla_assets::trace::enabled_for("tbc-gameplay") {
                trace_tbc_gameplay(&event, character.guid);
            }
            if events.send(event).is_err() {
                return Ok(());
            }
        }
        loop {
            let batch = session.poll_scene()?;
            note_inbound();
            for event in batch {
                if let SessionEvent::Pong { sequence } = event {
                    if let Some(rtt) = ping_clock.lock_recover().record_pong(sequence) {
                        benilla_assets::trace::line(
                            "tbc-gameplay",
                            &format!("pong seq={sequence} rtt={rtt}ms"),
                        );
                    }
                    continue;
                }
                if let SessionEvent::AttackerState(ref hit) = event {
                    if hit.attacker == character.guid || hit.victim == character.guid {
                        benilla_assets::trace::line(
                            "melee",
                            &format!(
                                "attacker={:#x} victim={:#x} damage={}",
                                hit.attacker, hit.victim, hit.damage
                            ),
                        );
                    }
                }
                if benilla_assets::trace::enabled_for("tbc-gameplay") {
                    trace_tbc_gameplay(&event, character.guid);
                }
                let logged_out = matches!(event, SessionEvent::LoggedOut);
                if events.send(event).is_err() || logged_out {
                    return Ok(());
                }
            }
        }
    })();
    drop(stop_tx);
    let write_result = writing.join();
    ping_clock.lock_recover().clear();
    write_result.map_err(|_| anyhow!("8606 world writer stopped unexpectedly"))??;
    read_result
}

fn trace_tbc_gameplay(event: &SessionEvent, self_guid: u64) {
    let detail = match event {
        SessionEvent::SpellBook {
            spell_ids,
            cooldowns,
        } => {
            format!("spellbook ids={spell_ids:?} cooldowns={cooldowns:?}")
        }
        SessionEvent::BindPoint { area } => format!("bind area={area}"),
        SessionEvent::TutorialFlags(flags) => format!("world tutorial flags {flags:?}"),
        SessionEvent::TransferPending { map_id, .. } => format!("transfer pending map={map_id}"),
        SessionEvent::Chat(msg) => {
            format!("chat kind={} sender={:#x}", msg.chat_type, msg.sender_guid)
        }
        SessionEvent::Worldport {
            map_id, position, ..
        } => {
            format!("worldport map={map_id} position={position:?}")
        }
        SessionEvent::Teleport {
            guid,
            position,
            counter,
            ..
        } if *guid == self_guid => {
            format!("teleport counter={counter} position={position:?}")
        }
        SessionEvent::ObjectCreate { guid, fields, .. } if *guid == self_guid => {
            format!(
                "player health={:?}/{:?} mana={:?}/{:?}",
                fields.unit_health(),
                fields.unit_max_health(),
                fields.unit_power(0),
                fields.unit_max_power(0)
            )
        }
        SessionEvent::ObjectValues { guid, fields } if *guid == self_guid => {
            let (health, mana) = (fields.unit_health(), fields.unit_power(0));
            if health.is_none() && mana.is_none() {
                return;
            }
            format!("vitals health={health:?} mana={mana:?}")
        }
        SessionEvent::ItemCreate { guid, fields, .. } => format!(
            "item guid={guid:#x} entry={:?} count={:?}",
            fields.object_entry(),
            fields.item_stack_count()
        ),
        SessionEvent::ObjectValues { guid, fields } if benilla_protocol::guid::is_item(*guid) => {
            let Some(count) = fields.item_stack_count() else {
                return;
            };
            format!("item guid={guid:#x} count={count}")
        }
        SessionEvent::PeriodicAuraLog(log) if log.target == self_guid => {
            format!("periodic spell={} ticks={:?}", log.spell_id, log.ticks)
        }
        SessionEvent::InventoryFailure(failure) => format!("inventory failure={failure:?}"),
        SessionEvent::CastResult {
            spell_id,
            cast_count,
            success,
            reason,
            ..
        } => {
            format!(
                "cast result spell={spell_id} count={cast_count} success={success} reason={reason:?}"
            )
        }
        SessionEvent::ActionButtons { buttons, .. } => format!("action buttons={}", buttons.len()),
        SessionEvent::SpellStart {
            caster,
            spell_id,
            cast_count,
            ..
        } if *caster == self_guid => {
            format!("cast start spell={spell_id} count={cast_count}")
        }
        SessionEvent::SpellGo {
            caster,
            spell_id,
            cast_count,
            ..
        } if *caster == self_guid => {
            format!("cast go spell={spell_id} count={cast_count}")
        }
        SessionEvent::SpellHealLog(heal) if heal.caster == self_guid => {
            format!("heal spell={} amount={}", heal.spell_id, heal.amount)
        }
        SessionEvent::LootResponse {
            guid, gold, items, ..
        } => {
            format!("loot guid={guid:#x} copper={gold} items={items:?}")
        }
        SessionEvent::LootError { guid, error } => format!("loot guid={guid:#x} error={error}"),
        SessionEvent::ItemPushResult(item) if item.player_guid == self_guid => {
            format!("item push entry={} count={}", item.item_entry, item.count)
        }
        _ => return,
    };
    benilla_assets::trace::line("tbc-gameplay", &detail);
}

fn send_tbc_command(
    writer: &mut benilla_protocol::world::TbcWorldWriter,
    command: ClientCommand,
    chat_language: u32,
    character_guid: u64,
) -> Result<()> {
    use messages::{opcode as op, UseItemTarget};
    let cast = |writer: &mut benilla_protocol::world::TbcWorldWriter, count, spell_id, target| {
        writer.send(
            op::CMSG_CAST_SPELL,
            &messages::cast_spell_tbc(count, spell_id, target),
        )
    };
    match command {
        ClientCommand::Move {
            kind,
            flags,
            pos: [x, y, z],
            orientation,
            pitch,
            fall_time,
            jump,
            transport,
        } => writer.movement(
            kind.opcode(),
            &messages::MovementInfo {
                flags,
                flags2: 0,
                timestamp: benilla_protocol::client_uptime_ms(),
                position: benilla_protocol::wire::Vector3d { x, y, z },
                orientation,
                transport,
                pitch,
                fall_time,
                jump,
            },
        ),
        ClientCommand::SetSelection { guid } => {
            writer.send(op::CMSG_SET_SELECTION, &guid.to_le_bytes())
        }
        ClientCommand::SetActiveMover { guid } => {
            writer.send(op::CMSG_SET_ACTIVE_MOVER, &guid.to_le_bytes())
        }
        ClientCommand::MoveSplineDone {
            flags,
            pos: [x, y, z],
            orientation,
            spline_id,
        } => writer.movement_with_ack(
            op::CMSG_MOVE_SPLINE_DONE,
            &messages::MovementInfo {
                flags,
                flags2: 0,
                timestamp: benilla_protocol::client_uptime_ms(),
                position: benilla_protocol::wire::Vector3d { x, y, z },
                orientation,
                transport: None,
                pitch: 0.0,
                fall_time: 0,
                jump: None,
            },
            &[],
            &spline_id.to_le_bytes(),
        ),
        ClientCommand::MoveModeAck {
            guid,
            counter,
            mode,
            apply,
            flags,
            pos: [x, y, z],
            orientation,
            pitch,
            fall_time,
            jump,
            transport,
        } => {
            let mut prefix = [0; 12];
            prefix[..8].copy_from_slice(&guid.to_le_bytes());
            prefix[8..].copy_from_slice(&counter.to_le_bytes());
            let applied = u32::from(apply).to_le_bytes();
            writer.movement_with_ack(
                mode.ack_opcode(apply),
                &messages::MovementInfo {
                    flags,
                    flags2: 0,
                    timestamp: benilla_protocol::client_uptime_ms(),
                    position: benilla_protocol::wire::Vector3d { x, y, z },
                    orientation,
                    transport,
                    pitch,
                    fall_time,
                    jump,
                },
                &prefix,
                if mode.ack_carries_apply() {
                    &applied
                } else {
                    &[]
                },
            )
        }
        ClientCommand::ForceSpeedAck {
            kind,
            guid,
            counter,
            speed,
            flags,
            pos: [x, y, z],
            orientation,
            pitch,
            fall_time,
            jump,
            transport,
        } => {
            let mut prefix = [0; 12];
            prefix[..8].copy_from_slice(&guid.to_le_bytes());
            prefix[8..].copy_from_slice(&counter.to_le_bytes());
            writer.movement_with_ack(
                kind.ack_opcode(),
                &messages::MovementInfo {
                    flags,
                    flags2: 0,
                    timestamp: benilla_protocol::client_uptime_ms(),
                    position: benilla_protocol::wire::Vector3d { x, y, z },
                    orientation,
                    transport,
                    pitch,
                    fall_time,
                    jump,
                },
                &prefix,
                &speed.to_le_bytes(),
            )
        }
        ClientCommand::WorldportAck => writer.send(op::MSG_MOVE_WORLDPORT_ACK, &[]),
        ClientCommand::TeleportAck { guid, counter } => {
            let mut body = [0u8; 16];
            body[..8].copy_from_slice(&guid.to_le_bytes());
            body[8..12].copy_from_slice(&counter.to_le_bytes());
            body[12..].copy_from_slice(&benilla_protocol::client_uptime_ms().to_le_bytes());
            writer.send(op::MSG_MOVE_TELEPORT_ACK, &body)
        }
        ClientCommand::StandStateChange { state } => writer.send(
            op::CMSG_STANDSTATECHANGE,
            &messages::stand_state_change(state),
        ),
        ClientCommand::UseItem {
            count,
            bag_index,
            slot,
            spell_index,
            item_guid,
            target,
            ..
        } => writer.send(
            op::CMSG_USE_ITEM,
            &messages::use_item_tbc(count, bag_index, slot, spell_index, item_guid, target),
        ),
        ClientCommand::OpenItem { bag_index, slot } => {
            writer.send(op::CMSG_OPEN_ITEM, &[bag_index, slot])
        }
        ClientCommand::CancelTempEnchantment { slot } => {
            writer.send(op::CMSG_CANCEL_TEMP_ENCHANTMENT, &slot.to_le_bytes())
        }
        ClientCommand::TotemDestroyed { slot } => writer.send(
            op::CMSG_TOTEM_DESTROYED_TBC,
            &messages::totem_destroyed(slot),
        ),
        ClientCommand::SocketGems { item, gems } => {
            writer.send(op::CMSG_SOCKET_GEMS, &messages::socket_gems(item, gems))
        }
        ClientCommand::UnlearnSkill { skill_id } => {
            writer.send(op::CMSG_UNLEARN_SKILL, &messages::unlearn_skill(skill_id))
        }
        ClientCommand::AutoEquipItem { bag_index, slot } => writer.send(
            op::CMSG_AUTOEQUIP_ITEM,
            &messages::auto_equip_item(bag_index, slot),
        ),
        ClientCommand::AutoEquipItemSlot { item, slot } => {
            let mut body = [0; 9];
            body[..8].copy_from_slice(&item.to_le_bytes());
            body[8] = slot;
            writer.send(op::CMSG_AUTOEQUIP_ITEM_SLOT, &body)
        }
        ClientCommand::SetAmmo { entry } => {
            writer.send(op::CMSG_SET_AMMO, &messages::set_ammo(entry))
        }
        ClientCommand::SwapInvItem { src_slot, dst_slot } => {
            writer.send(op::CMSG_SWAP_INV_ITEM, &[src_slot, dst_slot])
        }
        ClientCommand::SwapItem {
            dst_bag,
            dst_slot,
            src_bag,
            src_slot,
        } => writer.send(
            op::CMSG_SWAP_ITEM,
            &messages::swap_item(dst_bag, dst_slot, src_bag, src_slot),
        ),
        ClientCommand::AutoStoreBagItem {
            src_bag,
            src_slot,
            dst_bag,
        } => writer.send(
            op::CMSG_AUTOSTORE_BAG_ITEM,
            &messages::auto_store_bag_item(src_bag, src_slot, dst_bag),
        ),
        ClientCommand::SplitItem {
            src_bag,
            src_slot,
            dst_bag,
            dst_slot,
            count,
        } => {
            let Ok(count) = u8::try_from(count) else {
                bevy::log::warn!("8606 inventory request exceeds 255 items");
                return Ok(());
            };
            writer.send(
                op::CMSG_SPLIT_ITEM,
                &[src_bag, src_slot, dst_bag, dst_slot, count],
            )
        }
        ClientCommand::DestroyItem {
            bag_index,
            slot,
            count,
        } => {
            let Ok(count) = u8::try_from(count) else {
                bevy::log::warn!("8606 inventory request exceeds 255 items");
                return Ok(());
            };
            writer.send(op::CMSG_DESTROYITEM, &[bag_index, slot, count, 0, 0, 0])
        }
        ClientCommand::Chat {
            kind,
            target,
            text,
            language,
        } => {
            // 8606 has no separate party leader lane. The shared UI promotes
            // a leader's /p to 0x33, which the 8606 range check would discard.
            let kind = match kind {
                super::ChatKind::PartyLeader => super::ChatKind::Party,
                other => other,
            };
            let Some(chat_type) = kind.chat_type().filter(|&kind| kind <= 0x2e) else {
                return Ok(());
            };
            let target = target.filter(|_| {
                matches!(
                    chat_type,
                    messages::CHAT_TYPE_WHISPER | messages::CHAT_TYPE_CHANNEL
                )
            });
            writer.send(
                op::CMSG_MESSAGECHAT,
                &messages::messagechat_kind(
                    chat_type,
                    language.unwrap_or(chat_language),
                    target.as_deref(),
                    &text,
                ),
            )
        }
        ClientCommand::AddonMessage {
            distribution,
            target,
            text,
        } => {
            let chat_type = super::addon_wire_chat_type(distribution);
            let target = target
                .as_deref()
                .filter(|_| chat_type == messages::CHAT_TYPE_WHISPER);
            writer.send(
                op::CMSG_MESSAGECHAT,
                &messages::messagechat_kind(chat_type, messages::LANGUAGE_ADDON, target, &text),
            )
        }
        ClientCommand::JoinChannel {
            name,
            password,
            channel_id,
            auto_joined,
            voice,
        } => writer.send(
            op::CMSG_JOIN_CHANNEL,
            &messages::join_channel_wotlk(channel_id, auto_joined, voice, &name, &password),
        ),
        ClientCommand::LeaveChannel { name, channel_id } => writer.send(
            op::CMSG_LEAVE_CHANNEL,
            &messages::leave_channel_wotlk(channel_id, &name),
        ),
        ClientCommand::ChannelList { name } => {
            writer.send(op::CMSG_CHANNEL_LIST, &messages::channel_list(&name))
        }
        ClientCommand::SetChannelWatch { name } => writer.send(
            op::CMSG_SET_CHANNEL_WATCH_TBC,
            &messages::channel_list(&name),
        ),
        ClientCommand::ChannelDisplayList { name } => writer.send(
            op::CMSG_CHANNEL_DISPLAY_LIST_TBC,
            &messages::channel_list(&name),
        ),
        ClientCommand::ChannelOwner { name } => {
            writer.send(op::CMSG_CHANNEL_OWNER, &messages::channel_owner(&name))
        }
        ClientCommand::ChannelSetOwner { name, player } => writer.send(
            op::CMSG_CHANNEL_SET_OWNER,
            &messages::channel_set_owner(&name, &player),
        ),
        ClientCommand::ChannelPassword { name, password } => writer.send(
            op::CMSG_CHANNEL_PASSWORD,
            &messages::channel_password(&name, &password),
        ),
        ClientCommand::ChannelModerator { name, player } => writer.send(
            op::CMSG_CHANNEL_MODERATOR,
            &messages::channel_moderator(&name, &player),
        ),
        ClientCommand::ChannelUnmoderator { name, player } => writer.send(
            op::CMSG_CHANNEL_UNMODERATOR,
            &messages::channel_unmoderator(&name, &player),
        ),
        ClientCommand::ChannelMute { name, player } => writer.send(
            op::CMSG_CHANNEL_MUTE,
            &messages::channel_mute(&name, &player),
        ),
        ClientCommand::ChannelUnmute { name, player } => writer.send(
            op::CMSG_CHANNEL_UNMUTE,
            &messages::channel_unmute(&name, &player),
        ),
        ClientCommand::ChannelInvite { name, player } => writer.send(
            op::CMSG_CHANNEL_INVITE,
            &messages::channel_invite(&name, &player),
        ),
        ClientCommand::ChannelKick { name, player } => writer.send(
            op::CMSG_CHANNEL_KICK,
            &messages::channel_kick(&name, &player),
        ),
        ClientCommand::ChannelBan { name, player } => {
            writer.send(op::CMSG_CHANNEL_BAN, &messages::channel_ban(&name, &player))
        }
        ClientCommand::ChannelUnban { name, player } => writer.send(
            op::CMSG_CHANNEL_UNBAN,
            &messages::channel_unban(&name, &player),
        ),
        ClientCommand::ChannelAnnouncements { name } => writer.send(
            op::CMSG_CHANNEL_ANNOUNCEMENTS,
            &messages::channel_announcements(&name),
        ),
        ClientCommand::ChannelModerate { name } => writer.send(
            op::CMSG_CHANNEL_MODERATE,
            &messages::channel_moderate(&name),
        ),
        ClientCommand::ChatIgnored { guid, reason } => {
            writer.send(op::CMSG_CHAT_IGNORED, &messages::chat_ignored(guid, reason))
        }
        ClientCommand::RandomRoll { min, max } => {
            writer.send(op::MSG_RANDOM_ROLL, &messages::random_roll(min, max))
        }
        ClientCommand::Emote { emote_id } => writer.send(op::CMSG_EMOTE, &emote_id.to_le_bytes()),
        ClientCommand::TextEmote {
            text_id,
            file_index,
            target,
        } => writer.send(
            op::CMSG_TEXT_EMOTE,
            &messages::text_emote(text_id, file_index, target),
        ),
        ClientCommand::Who { request } => writer.send(op::CMSG_WHO, &messages::who(&request)),
        ClientCommand::QueryTime => writer.send(op::CMSG_QUERY_TIME, &[]),
        ClientCommand::GmTicketCreate {
            map,
            pos,
            text,
            need_response,
            ..
        } => writer.send(
            op::CMSG_GMTICKET_CREATE,
            &messages::gm_ticket_create_tbc(map, pos, &text, need_response),
        ),
        ClientCommand::GmTicketUpdate { text } => writer.send(
            op::CMSG_GMTICKET_UPDATETEXT,
            &messages::gm_ticket_updatetext(&text),
        ),
        ClientCommand::GmTicketGet => writer.send(op::CMSG_GMTICKET_GETTICKET, &[]),
        ClientCommand::GmTicketDelete => writer.send(op::CMSG_GMTICKET_DELETETICKET, &[]),
        ClientCommand::GmTicketSystemStatus => writer.send(op::CMSG_GMTICKET_SYSTEMSTATUS, &[]),
        ClientCommand::TutorialFlag { id } => {
            writer.send(op::CMSG_TUTORIAL_FLAG, &id.to_le_bytes())
        }
        ClientCommand::TutorialClear => writer.send(op::CMSG_TUTORIAL_CLEAR, &[]),
        ClientCommand::TutorialReset => writer.send(op::CMSG_TUTORIAL_RESET, &[]),
        ClientCommand::ContactList { mask } => {
            writer.send(op::CMSG_CONTACT_LIST, &messages::contact_list(mask))
        }
        ClientCommand::AddFriend { name, note } => {
            writer.send(op::CMSG_ADD_FRIEND, &messages::add_friend(&name, &note))
        }
        ClientCommand::DelFriend { guid } => writer.send(op::CMSG_DEL_FRIEND, &guid.to_le_bytes()),
        ClientCommand::SetContactNotes { guid, note } => writer.send(
            op::CMSG_SET_CONTACT_NOTES,
            &messages::set_contact_notes(guid, &note),
        ),
        ClientCommand::AddIgnore { name } => {
            writer.send(op::CMSG_ADD_IGNORE, &messages::add_ignore(&name))
        }
        ClientCommand::DelIgnore { guid } => {
            writer.send(op::CMSG_DEL_IGNORE, &messages::del_ignore(guid))
        }
        ClientCommand::GroupInvite { name, .. } => {
            let mut body = name.into_bytes();
            body.push(0);
            writer.send(op::CMSG_GROUP_INVITE, &body)
        }
        ClientCommand::GroupAccept { .. } => writer.send(op::CMSG_GROUP_ACCEPT, &[]),
        ClientCommand::GroupDecline => writer.send(op::CMSG_GROUP_DECLINE, &[]),
        ClientCommand::GroupLeave => writer.send(op::CMSG_GROUP_DISBAND, &[]),
        ClientCommand::GroupUninvite { name } => {
            writer.send(op::CMSG_GROUP_UNINVITE, &messages::group_uninvite(&name))
        }
        ClientCommand::GroupUninviteGuid { guid, .. } => {
            writer.send(op::CMSG_GROUP_UNINVITE_GUID, &guid.to_le_bytes())
        }
        ClientCommand::GroupSetLeader { guid } => {
            writer.send(op::CMSG_GROUP_SET_LEADER, &guid.to_le_bytes())
        }
        ClientCommand::RequestPartyMemberStats { guid } => {
            writer.send(op::CMSG_REQUEST_PARTY_MEMBER_STATS, &guid.to_le_bytes())
        }
        ClientCommand::TalentWipeConfirm { trainer } => writer.send(
            op::MSG_TALENT_WIPE_CONFIRM,
            &messages::talent_wipe_confirm(trainer),
        ),
        ClientCommand::LearnTalent { talent_id, rank } => writer.send(
            op::CMSG_LEARN_TALENT,
            &messages::learn_talent(talent_id, rank),
        ),
        ClientCommand::GetMailList { mailbox } => {
            writer.send(op::CMSG_GET_MAIL_LIST, &mailbox.to_le_bytes())
        }
        ClientCommand::TbcMailBodyQuery { text_id, mail_id } => writer.send(
            op::CMSG_ITEM_TEXT_QUERY,
            &messages::mail_body_query_tbc(text_id, mail_id),
        ),
        ClientCommand::SendMail {
            mailbox,
            receiver,
            subject,
            body,
            stationery,
            package,
            items,
            money,
            cod,
        } => writer.send(
            op::CMSG_SEND_MAIL,
            &messages::send_mail(
                mailbox, &receiver, &subject, &body, stationery, package, &items, money, cod,
            ),
        ),
        ClientCommand::MailMarkAsRead { mailbox, mail_id } => writer.send(
            op::CMSG_MAIL_MARK_AS_READ,
            &messages::mail_mark_as_read(mailbox, mail_id),
        ),
        ClientCommand::MailTakeMoney { mailbox, mail_id } => writer.send(
            op::CMSG_MAIL_TAKE_MONEY,
            &messages::mail_take_money(mailbox, mail_id),
        ),
        ClientCommand::MailTakeItem {
            mailbox,
            mail_id,
            item_guid_low,
        } => writer.send(
            op::CMSG_MAIL_TAKE_ITEM,
            &messages::mail_take_item(mailbox, mail_id, item_guid_low),
        ),
        ClientCommand::MailReturnToSender {
            mailbox,
            mail_id,
            sender,
        } => writer.send(
            op::CMSG_MAIL_RETURN_TO_SENDER,
            &messages::mail_return_to_sender(mailbox, mail_id, sender),
        ),
        ClientCommand::MailDelete {
            mailbox, mail_id, ..
        } => writer.send(
            op::CMSG_MAIL_DELETE,
            &messages::mail_delete(mailbox, mail_id, 0),
        ),
        ClientCommand::MailCreateTextItem { mailbox, mail_id } => writer.send(
            op::CMSG_MAIL_CREATE_TEXT_ITEM,
            &messages::mail_create_text_item_tbc(mailbox, mail_id),
        ),
        ClientCommand::QueryNextMailTime => writer.send(op::MSG_QUERY_NEXT_MAIL_TIME, &[]),
        ClientCommand::MinimapPing { x, y } => {
            writer.send(op::MSG_MINIMAP_PING, &messages::minimap_ping(x, y))
        }
        ClientCommand::LootMethod {
            method,
            master,
            threshold,
        } => writer.send(
            op::CMSG_LOOT_METHOD,
            &messages::loot_method(method, master, threshold),
        ),
        ClientCommand::PushQuestToParty { quest } => {
            writer.send(op::CMSG_PUSHQUESTTOPARTY, &quest.to_le_bytes())
        }
        ClientCommand::QuestConfirmAccept { quest } => {
            writer.send(op::CMSG_QUEST_CONFIRM_ACCEPT, &quest.to_le_bytes())
        }
        ClientCommand::QuestPushResult { msg, .. } => {
            let mut body = [0; 9];
            // The 8606 server relays this guid to the sharer as the respondent.
            body[..8].copy_from_slice(&character_guid.to_le_bytes());
            body[8] = if (4..=7).contains(&msg.0) {
                msg.0 + 1
            } else {
                msg.0
            };
            writer.send(op::MSG_QUEST_PUSH_RESULT, &body)
        }
        ClientCommand::NameQuery { guid } => writer.send(op::CMSG_NAME_QUERY, &guid.to_le_bytes()),
        ClientCommand::GameObjUse { guid } => {
            writer.send(op::CMSG_GAMEOBJ_USE, &messages::gameobj_use(guid))
        }
        ClientCommand::GameObjectQuery { entry, guid } => writer.send(
            op::CMSG_GAMEOBJECT_QUERY,
            &messages::gameobject_query(entry, guid),
        ),
        ClientCommand::AreaTrigger { trigger_id } => {
            writer.send(op::CMSG_AREATRIGGER, &messages::area_trigger(trigger_id))
        }
        ClientCommand::ItemNameQuery { entry } => {
            writer.send(op::CMSG_ITEM_NAME_QUERY, &messages::item_name_query(entry))
        }
        ClientCommand::ItemQuery { entry, .. } => {
            writer.send(op::CMSG_ITEM_QUERY_SINGLE, &entry.to_le_bytes())
        }
        ClientCommand::CreatureQuery { entry, guid } => writer.send(
            op::CMSG_CREATURE_QUERY,
            &messages::creature_query(entry, guid),
        ),
        ClientCommand::AttackSwing { guid } => {
            writer.send(op::CMSG_ATTACKSWING, &guid.to_le_bytes())
        }
        ClientCommand::AttackStop => writer.send(op::CMSG_ATTACKSTOP, &[]),
        ClientCommand::CastSpell {
            count,
            spell_id,
            target,
        } => cast(
            writer,
            count,
            spell_id,
            target.map_or(UseItemTarget::SelfImplicit, UseItemTarget::Unit),
        ),
        ClientCommand::CastSpellCorpse {
            count,
            spell_id,
            target,
            corpse_guid,
        } => cast(
            writer,
            count,
            spell_id,
            UseItemTarget::Corpse(target, corpse_guid),
        ),
        ClientCommand::CastSpellGameObject {
            count,
            spell_id,
            go_guid,
        } => cast(writer, count, spell_id, UseItemTarget::Object(go_guid)),
        ClientCommand::CastSpellItem {
            count,
            spell_id,
            item_guid,
        } => cast(writer, count, spell_id, UseItemTarget::Item(item_guid)),
        ClientCommand::CastSpellTradeItem { count, spell_id } => {
            cast(writer, count, spell_id, UseItemTarget::TradeItem)
        }
        ClientCommand::CastSpellAtSource {
            count,
            spell_id,
            src,
        } if src.transport == 0 => cast(writer, count, spell_id, UseItemTarget::Source(src)),
        ClientCommand::CastSpellAtDest {
            count,
            spell_id,
            dest,
        } if dest.transport == 0 => cast(writer, count, spell_id, UseItemTarget::Dest(dest)),
        ClientCommand::CancelCast { spell_id, .. } => {
            writer.send(op::CMSG_CANCEL_CAST, &spell_id.to_le_bytes())
        }
        ClientCommand::CancelChannelling { spell_id } => {
            writer.send(op::CMSG_CANCEL_CHANNELLING, &spell_id.to_le_bytes())
        }
        ClientCommand::CancelAutoRepeat => writer.send(op::CMSG_CANCEL_AUTO_REPEAT_SPELL, &[]),
        ClientCommand::CancelAura { spell_id } => {
            writer.send(op::CMSG_CANCEL_AURA, &spell_id.to_le_bytes())
        }
        ClientCommand::Loot { guid } => writer.send(op::CMSG_LOOT, &messages::loot(guid)),
        ClientCommand::AutostoreLootItem { slot } => writer.send(
            op::CMSG_AUTOSTORE_LOOT_ITEM,
            &messages::autostore_loot_item(slot),
        ),
        ClientCommand::LootMoney => writer.send(op::CMSG_LOOT_MONEY, &[]),
        ClientCommand::LootRoll {
            looted_target,
            item_slot,
            roll_type,
        } => writer.send(
            op::CMSG_LOOT_ROLL,
            &messages::loot_roll(looted_target, item_slot, roll_type),
        ),
        ClientCommand::LootRelease { guid } => {
            writer.send(op::CMSG_LOOT_RELEASE, &messages::loot_release(guid))
        }
        ClientCommand::LootMasterGive { guid, slot, target } => writer.send(
            op::CMSG_LOOT_MASTER_GIVE,
            &messages::loot_master_give(guid, slot, target),
        ),
        ClientCommand::SetActionButton { button, packed }
            if button < messages::TBC_ACTION_BUTTON_SLOTS =>
        {
            writer.send(
                op::CMSG_SET_ACTION_BUTTON,
                &messages::set_action_button(button, packed),
            )
        }
        ClientCommand::SetActionBarToggles { toggles } => {
            writer.send(op::CMSG_SET_ACTIONBAR_TOGGLES, &[toggles])
        }
        ClientCommand::GossipHello { guid } => {
            writer.send(op::CMSG_GOSSIP_HELLO, &guid.to_le_bytes())
        }
        ClientCommand::GossipSelectOption {
            guid,
            menu_id,
            option,
            code,
        } => writer.send(
            op::CMSG_GOSSIP_SELECT_OPTION,
            &messages::gossip_select_option(guid, menu_id, option, code.as_deref()),
        ),
        ClientCommand::NpcTextQuery { text_id, guid } => writer.send(
            op::CMSG_NPC_TEXT_QUERY,
            &messages::npc_text_query(text_id, guid),
        ),
        ClientCommand::ListInventory { guid } => {
            writer.send(op::CMSG_LIST_INVENTORY, &messages::list_inventory(guid))
        }
        ClientCommand::BuyItem {
            vendor,
            entry,
            count,
            ..
        } => {
            let Ok(count) = u8::try_from(count) else {
                bevy::log::warn!("8606 inventory request exceeds 255 items");
                return Ok(());
            };
            writer.send(
                op::CMSG_BUY_ITEM,
                &messages::buy_item_tbc(vendor, entry, count),
            )
        }
        ClientCommand::BuyItemInSlot {
            vendor,
            entry,
            bag_guid,
            bag_slot,
            count,
            ..
        } => {
            let Ok(count) = u8::try_from(count) else {
                bevy::log::warn!("8606 inventory request exceeds 255 items");
                return Ok(());
            };
            writer.send(
                op::CMSG_BUY_ITEM_IN_SLOT,
                &messages::buy_item_in_slot_tbc(vendor, entry, bag_guid, bag_slot, count),
            )
        }
        ClientCommand::SellItem {
            vendor,
            item_guid,
            count,
        } => {
            let Ok(count) = u8::try_from(count) else {
                bevy::log::warn!("8606 inventory request exceeds 255 items");
                return Ok(());
            };
            writer.send(
                op::CMSG_SELL_ITEM,
                &messages::sell_item_tbc(vendor, item_guid, count),
            )
        }
        ClientCommand::BuybackItem { vendor, slot } => {
            writer.send(op::CMSG_BUYBACK_ITEM, &messages::buyback_item(vendor, slot))
        }
        ClientCommand::RepairItem {
            vendor,
            item_guid,
            guild_bank,
        } => writer.send(
            op::CMSG_REPAIR_ITEM,
            &messages::repair_item(vendor, item_guid, guild_bank),
        ),
        ClientCommand::TrainerList { trainer } => {
            writer.send(op::CMSG_TRAINER_LIST, &messages::trainer_list(trainer))
        }
        ClientCommand::TrainerBuySpell { trainer, spell_id } => writer.send(
            op::CMSG_TRAINER_BUY_SPELL,
            &messages::trainer_buy_spell(trainer, spell_id),
        ),
        ClientCommand::BankerActivate { guid } => {
            writer.send(op::CMSG_BANKER_ACTIVATE, &messages::banker_activate(guid))
        }
        ClientCommand::BuyBankSlot { guid } => {
            writer.send(op::CMSG_BUY_BANK_SLOT, &messages::buy_bank_slot(guid))
        }
        ClientCommand::AutoBankItem { bag, slot } => {
            writer.send(op::CMSG_AUTOBANK_ITEM, &messages::autobank_item(bag, slot))
        }
        ClientCommand::AutoStoreBankItem { bag, slot } => writer.send(
            op::CMSG_AUTOSTORE_BANK_ITEM,
            &messages::autostore_bank_item(bag, slot),
        ),

        ClientCommand::QuestgiverHello { npc } => {
            writer.send(op::CMSG_QUESTGIVER_HELLO, &npc.to_le_bytes())
        }
        ClientCommand::QuestgiverStatusQuery { npc } => {
            writer.send(op::CMSG_QUESTGIVER_STATUS_QUERY, &npc.to_le_bytes())
        }
        ClientCommand::QuestgiverStatusMultipleQuery => writer.send(0x0416, &[]),
        ClientCommand::QuestgiverQuery { npc, quest } => writer.send(
            op::CMSG_QUESTGIVER_QUERY_QUEST,
            &messages::questgiver_complete_quest(npc, quest),
        ),
        ClientCommand::QuestgiverAccept { npc, quest, .. } => writer.send(
            op::CMSG_QUESTGIVER_ACCEPT_QUEST,
            &messages::questgiver_complete_quest(npc, quest),
        ),
        ClientCommand::QuestgiverComplete { npc, quest } => writer.send(
            op::CMSG_QUESTGIVER_COMPLETE_QUEST,
            &messages::questgiver_complete_quest(npc, quest),
        ),
        ClientCommand::QuestgiverRequestReward { npc, quest } => writer.send(
            op::CMSG_QUESTGIVER_REQUEST_REWARD,
            &messages::questgiver_request_reward(npc, quest),
        ),
        ClientCommand::QuestgiverChooseReward { npc, quest, choice } => writer.send(
            op::CMSG_QUESTGIVER_CHOOSE_REWARD,
            &messages::questgiver_choose_reward(npc, quest, choice),
        ),
        ClientCommand::QuestQuery { quest } => {
            writer.send(op::CMSG_QUEST_QUERY, &messages::quest_query(quest))
        }
        ClientCommand::QuestlogRemove { slot } => {
            writer.send(op::CMSG_QUESTLOG_REMOVE_QUEST, &[slot])
        }
        ClientCommand::TimeSyncResp { counter, client_ms } => {
            let mut body = [0u8; 8];
            body[..4].copy_from_slice(&counter.to_le_bytes());
            body[4..].copy_from_slice(&client_ms.to_le_bytes());
            writer.send(op::CMSG_TIME_SYNC_RESP, &body)
        }
        ClientCommand::RepopRequest { automatic } => {
            writer.send(op::CMSG_REPOP_REQUEST, &messages::repop_request(automatic))
        }
        ClientCommand::CorpseQuery => writer.send(op::MSG_CORPSE_QUERY, &[]),
        ClientCommand::ReclaimCorpse { corpse } => {
            writer.send(op::CMSG_RECLAIM_CORPSE, &messages::reclaim_corpse(corpse))
        }
        ClientCommand::SelfRes => writer.send(op::CMSG_SELF_RES, &[]),
        ClientCommand::AreaSpiritHealerQuery { healer } => writer.send(
            op::CMSG_AREA_SPIRIT_HEALER_QUERY,
            &messages::area_spirit_healer(healer),
        ),
        ClientCommand::AreaSpiritHealerQueue { healer } => writer.send(
            op::CMSG_AREA_SPIRIT_HEALER_QUEUE,
            &messages::area_spirit_healer(healer),
        ),
        ClientCommand::SpiritHealerActivate { npc } => writer.send(
            op::CMSG_SPIRIT_HEALER_ACTIVATE,
            &messages::spirit_healer_activate(npc),
        ),
        ClientCommand::SummonResponse { summoner, agree } => writer.send(
            op::CMSG_SUMMON_RESPONSE,
            &messages::summon_response(summoner, agree),
        ),
        ClientCommand::ResurrectResponse { caster, accept } => writer.send(
            op::CMSG_RESURRECT_RESPONSE,
            &messages::resurrect_response(caster, accept),
        ),
        ClientCommand::TaxiNodeStatusQuery { guid } => writer.send(
            op::CMSG_TAXINODE_STATUS_QUERY,
            &messages::taxi_node_status_query(guid),
        ),
        ClientCommand::TaxiQueryNodes { guid } => writer.send(
            op::CMSG_TAXIQUERYAVAILABLENODES,
            &messages::taxi_query_available_nodes(guid),
        ),
        ClientCommand::ActivateTaxi {
            guid,
            source_node,
            dest_node,
        } => writer.send(
            op::CMSG_ACTIVATETAXI,
            &messages::activate_taxi(guid, source_node, dest_node),
        ),
        ClientCommand::ActivateTaxiExpress { guid, nodes, fare } => writer.send(
            op::CMSG_ACTIVATETAXIEXPRESS,
            &messages::activate_taxi_express_tbc(guid, fare, &nodes),
        ),
        ClientCommand::BinderActivate { binder } => {
            writer.send(op::CMSG_BINDER_ACTIVATE, &messages::binder_activate(binder))
        }
        ClientCommand::SetDungeonDifficulty { difficulty } => writer.send(
            op::MSG_SET_DUNGEON_DIFFICULTY,
            &messages::set_difficulty(difficulty),
        ),
        ClientCommand::RequestRaidInfo => {
            writer.send(op::CMSG_REQUEST_RAID_INFO, &messages::request_raid_info())
        }
        ClientCommand::ResetInstances => {
            writer.send(op::CMSG_RESET_INSTANCES, &messages::reset_instances())
        }
        ClientCommand::TabardVendorActivate { npc } => writer.send(
            op::MSG_TABARDVENDOR_ACTIVATE,
            &messages::tabard_vendor_activate(npc),
        ),
        ClientCommand::SaveGuildEmblem { vendor, design } => writer.send(
            op::MSG_SAVE_GUILD_EMBLEM,
            &messages::save_guild_emblem(vendor, design),
        ),
        ClientCommand::ArenaTeam(command) => {
            use super::ArenaTeamCommand as A;
            match command {
                A::Query { team_id } => {
                    writer.send(op::CMSG_ARENA_TEAM_QUERY, &team_id.to_le_bytes())
                }
                A::Roster { team_id } => {
                    writer.send(op::CMSG_ARENA_TEAM_ROSTER, &team_id.to_le_bytes())
                }
                A::Invite { team_id, name } => writer.send(
                    op::CMSG_ARENA_TEAM_INVITE,
                    &messages::arena_team_named(team_id, &name),
                ),
                A::Remove { team_id, name } => writer.send(
                    op::CMSG_ARENA_TEAM_REMOVE,
                    &messages::arena_team_named(team_id, &name),
                ),
                A::Leader { team_id, name } => writer.send(
                    op::CMSG_ARENA_TEAM_LEADER,
                    &messages::arena_team_named(team_id, &name),
                ),
                A::Leave { team_id } => {
                    writer.send(op::CMSG_ARENA_TEAM_LEAVE, &team_id.to_le_bytes())
                }
                A::Disband { team_id } => {
                    writer.send(op::CMSG_ARENA_TEAM_DISBAND, &team_id.to_le_bytes())
                }
                A::Accept => writer.send(op::CMSG_ARENA_TEAM_ACCEPT, &[]),
                A::Decline => writer.send(op::CMSG_ARENA_TEAM_DECLINE, &[]),
            }
        }
        ClientCommand::PetitionShowList { npc } => writer.send(
            op::CMSG_PETITION_SHOWLIST,
            &messages::petition_show_list(npc),
        ),
        ClientCommand::PetitionBuy { npc, name, index } => writer.send(
            op::CMSG_PETITION_BUY,
            &messages::petition_buy_tbc(npc, &name, index),
        ),
        ClientCommand::PetitionShowSignatures { item } => writer.send(
            op::CMSG_PETITION_SHOW_SIGNATURES,
            &messages::petition_show_signatures(item),
        ),
        ClientCommand::PetitionSign { item, byte } => {
            writer.send(op::CMSG_PETITION_SIGN, &messages::petition_sign(item, byte))
        }
        ClientCommand::OfferPetition {
            team_size,
            item,
            player,
        } => writer.send(
            op::CMSG_OFFER_PETITION,
            &messages::offer_petition(team_size, item, player),
        ),
        ClientCommand::TurnInPetition { item } => {
            writer.send(op::CMSG_TURN_IN_PETITION, &messages::turn_in_petition(item))
        }
        ClientCommand::TurnInArenaPetition { item, banner } => writer.send(
            op::CMSG_TURN_IN_PETITION,
            &messages::turn_in_arena_petition(item, banner),
        ),
        ClientCommand::PetitionQuery { petition_id, item } => writer.send(
            op::CMSG_PETITION_QUERY,
            &messages::petition_query(petition_id, item),
        ),
        ClientCommand::PetitionRename { item, name } => writer.send(
            op::MSG_PETITION_RENAME,
            &messages::petition_rename(item, &name),
        ),
        ClientCommand::PetitionDecline { item } => {
            writer.send(op::MSG_PETITION_DECLINE, &messages::petition_decline(item))
        }
        ClientCommand::GuildQuery { guild_id } => {
            writer.send(op::CMSG_GUILD_QUERY, &messages::guild_query(guild_id))
        }
        ClientCommand::GuildCreate { name } => {
            writer.send(op::CMSG_GUILD_CREATE, &messages::guild_create(&name))
        }
        ClientCommand::GuildInvite { name } => {
            writer.send(op::CMSG_GUILD_INVITE, &messages::guild_invite(&name))
        }
        ClientCommand::GuildPromote { name } => {
            writer.send(op::CMSG_GUILD_PROMOTE, &messages::guild_promote(&name))
        }
        ClientCommand::GuildDemote { name } => {
            writer.send(op::CMSG_GUILD_DEMOTE, &messages::guild_demote(&name))
        }
        ClientCommand::GuildRemove { name } => {
            writer.send(op::CMSG_GUILD_REMOVE, &messages::guild_remove(&name))
        }
        ClientCommand::GuildLeader { name } => {
            writer.send(op::CMSG_GUILD_LEADER, &messages::guild_leader(&name))
        }
        ClientCommand::GuildMotd { motd } => {
            writer.send(op::CMSG_GUILD_MOTD, &messages::guild_motd(&motd))
        }
        ClientCommand::GuildAddRank { name } => {
            writer.send(op::CMSG_GUILD_ADD_RANK, &messages::guild_add_rank(&name))
        }
        ClientCommand::GuildInfoText { text } => {
            writer.send(op::CMSG_GUILD_INFO_TEXT, &messages::guild_info_text(&text))
        }
        ClientCommand::GuildAccept => writer.send(op::CMSG_GUILD_ACCEPT, &[]),
        ClientCommand::GuildDecline => writer.send(op::CMSG_GUILD_DECLINE, &[]),
        ClientCommand::GuildInfoRequest => writer.send(op::CMSG_GUILD_INFO, &[]),
        ClientCommand::PetNameQuery { pet_number, guid } => writer.send(
            op::CMSG_PET_NAME_QUERY,
            &messages::pet_name_query(pet_number, guid),
        ),
        ClientCommand::PetAction {
            pet_guid,
            packed,
            target_guid,
        } => writer.send(
            op::CMSG_PET_ACTION,
            &messages::pet_action(pet_guid, packed, target_guid),
        ),
        ClientCommand::PetCastSpell {
            pet_guid,
            spell_id,
            target,
            ..
        } => writer.send(
            op::CMSG_PET_CAST_SPELL,
            &messages::pet_cast_spell_tbc(pet_guid, spell_id, target),
        ),
        ClientCommand::PetSetAction { pet_guid, entries } => writer.send(
            op::CMSG_PET_SET_ACTION,
            &messages::pet_set_action(pet_guid, &entries),
        ),
        ClientCommand::PetStopAttack { pet_guid } => writer.send(
            op::CMSG_PET_STOP_ATTACK,
            &messages::pet_stop_attack(pet_guid),
        ),
        ClientCommand::PetCancelAura { pet_guid, spell_id } => writer.send(
            op::CMSG_PET_CANCEL_AURA,
            &messages::pet_cancel_aura(pet_guid, spell_id),
        ),
        ClientCommand::PetSpellAutocast {
            pet_guid,
            spell_id,
            enabled,
        } => writer.send(
            op::CMSG_PET_SPELL_AUTOCAST,
            &messages::pet_spell_autocast(pet_guid, spell_id, enabled),
        ),
        ClientCommand::PetAbandon { pet_guid } => {
            writer.send(op::CMSG_PET_ABANDON, &messages::pet_abandon(pet_guid))
        }
        ClientCommand::PetRename { pet_guid, name } => {
            writer.send(op::CMSG_PET_RENAME, &messages::pet_rename(pet_guid, &name))
        }
        ClientCommand::RequestPetInfo => writer.send(op::CMSG_REQUEST_PET_INFO, &[]),
        ClientCommand::ListStabledPets { npc } => {
            writer.send(op::MSG_LIST_STABLED_PETS, &messages::list_stabled_pets(npc))
        }
        ClientCommand::StablePet { npc } => {
            writer.send(op::CMSG_STABLE_PET, &messages::stable_pet(npc))
        }
        ClientCommand::UnstablePet { npc, pet_number } => writer.send(
            op::CMSG_UNSTABLE_PET,
            &messages::unstable_pet(npc, pet_number),
        ),
        ClientCommand::StableSwapPet { npc, pet_number } => writer.send(
            op::CMSG_STABLE_SWAP_PET,
            &messages::stable_swap_pet(npc, pet_number),
        ),
        ClientCommand::BuyStableSlot { npc } => {
            writer.send(op::CMSG_BUY_STABLE_SLOT, &messages::buy_stable_slot(npc))
        }
        ClientCommand::BattlefieldList { bg_type, .. } => {
            writer.send(op::CMSG_BATTLEFIELD_LIST, &bg_type.to_le_bytes())
        }
        ClientCommand::ReportPvpAfk { guid } => writer.report_pvp_afk(guid),
        ClientCommand::BattlefieldStatusRequest => writer.send(op::CMSG_BATTLEFIELD_STATUS, &[]),
        ClientCommand::RequestBattlefieldScoreData => writer.send(op::MSG_PVP_LOG_DATA, &[]),
        ClientCommand::RequestBattlefieldPositions => {
            writer.send(op::MSG_BATTLEGROUND_PLAYER_POSITIONS, &[])
        }
        ClientCommand::BattlefieldPort { queue, accept } => writer.send(
            op::CMSG_BATTLEFIELD_PORT,
            &messages::battlefield_port_tbc(queue, accept),
        ),
        ClientCommand::LeaveBattlefield { queue } => writer.send(
            op::CMSG_LEAVE_BATTLEFIELD,
            &messages::leave_battlefield(queue),
        ),
        ClientCommand::BattlemasterHello { npc } => {
            writer.send(op::CMSG_BATTLEMASTER_HELLO, &npc.to_le_bytes())
        }
        ClientCommand::BattlemasterJoin {
            battlemaster,
            bg_type,
            instance_id,
            as_group,
        } => writer.send(
            op::CMSG_BATTLEMASTER_JOIN,
            &messages::battlemaster_join(battlemaster, bg_type, instance_id, as_group),
        ),
        ClientCommand::BattlemasterJoinArena {
            battlemaster,
            slot,
            as_group,
            rated,
        } => writer.send(
            op::CMSG_BATTLEMASTER_JOIN_ARENA,
            &messages::battlemaster_join_arena(battlemaster, slot, as_group, rated),
        ),
        ClientCommand::GroupRaidConvert => writer.send(op::CMSG_GROUP_RAID_CONVERT, &[]),
        ClientCommand::SetRaidTarget { icon, guid } => writer.send(
            op::MSG_RAID_TARGET_UPDATE,
            &messages::raid_target_set(icon, guid),
        ),
        ClientCommand::RequestRaidTargets => {
            writer.send(op::MSG_RAID_TARGET_UPDATE, &messages::raid_target_request())
        }
        ClientCommand::GroupChangeSubGroup { name, group } => writer.send(
            op::CMSG_GROUP_CHANGE_SUB_GROUP,
            &messages::group_change_sub_group(&name, group),
        ),
        ClientCommand::GroupSwapSubGroup { name, other } => writer.send(
            op::CMSG_GROUP_SWAP_SUB_GROUP,
            &messages::group_swap_sub_group(&name, &other),
        ),
        ClientCommand::GroupAssistantLeader { guid, grant } => writer.send(
            op::CMSG_GROUP_ASSISTANT_LEADER,
            &messages::group_assistant_leader(guid, grant),
        ),
        ClientCommand::PartyAssignment {
            assignment,
            set,
            guid,
        } => writer.send(
            op::MSG_PARTY_ASSIGNMENT,
            &messages::party_assignment(assignment, set, guid),
        ),
        ClientCommand::ReadyCheckStart => writer.send(op::MSG_RAID_READY_CHECK, &[]),
        ClientCommand::ReadyCheckFinish => writer.send(op::MSG_RAID_READY_CHECK_FINISHED_TBC, &[]),
        ClientCommand::ReadyCheckAnswer { ready } => writer.send(
            op::MSG_RAID_READY_CHECK,
            &messages::ready_check_answer(ready),
        ),
        ClientCommand::DuelAccepted { arbiter } => {
            writer.send(op::CMSG_DUEL_ACCEPTED, &messages::duel_accepted(arbiter))
        }
        ClientCommand::DuelCancelled { arbiter } => {
            writer.send(op::CMSG_DUEL_CANCELLED, &messages::duel_cancelled(arbiter))
        }
        ClientCommand::GuildBankMoneyWithdrawnRequest => {
            writer.send(op::MSG_GUILD_BANK_MONEY_WITHDRAWN_TBC, &[])
        }
        ClientCommand::GuildPermissionsRequest => writer.send(op::MSG_GUILD_PERMISSIONS_TBC, &[]),
        ClientCommand::GuildBank(send) => {
            let (opcode, body) = send.encode_tbc();
            writer.send(opcode, &body)
        }
        ClientCommand::GuildEventLogQuery => writer.send(op::MSG_GUILD_EVENT_LOG_QUERY_TBC, &[]),
        ClientCommand::GuildRosterRequest => writer.send(op::CMSG_GUILD_ROSTER, &[]),
        ClientCommand::GuildLeave => writer.send(op::CMSG_GUILD_LEAVE, &[]),
        ClientCommand::GuildDisband => writer.send(op::CMSG_GUILD_DISBAND, &[]),
        ClientCommand::GuildDelRank => writer.send(op::CMSG_GUILD_DEL_RANK, &[]),
        ClientCommand::GuildSetPublicNote { name, note } => writer.send(
            op::CMSG_GUILD_SET_PUBLIC_NOTE,
            &messages::guild_set_public_note(&name, &note),
        ),
        ClientCommand::GuildSetOfficerNote { name, note } => writer.send(
            op::CMSG_GUILD_SET_OFFICER_NOTE,
            &messages::guild_set_officer_note(&name, &note),
        ),
        ClientCommand::GuildRank {
            rank_id,
            rights,
            name,
            gold_per_day,
            tabs,
        } => writer.send(
            op::CMSG_GUILD_RANK,
            &messages::guild_rank(rank_id, rights, &name, gold_per_day, &tabs),
        ),
        ClientCommand::AuctionHello { auctioneer } => {
            writer.send(op::MSG_AUCTION_HELLO, &messages::auction_hello(auctioneer))
        }
        ClientCommand::AuctionListItems { auctioneer, query } => writer.send(
            op::CMSG_AUCTION_LIST_ITEMS,
            &messages::auction_list_items(auctioneer, &query),
        ),
        ClientCommand::AuctionListOwnerItems {
            auctioneer,
            list_from,
        } => writer.send(
            op::CMSG_AUCTION_LIST_OWNER_ITEMS,
            &messages::auction_list_owner_items(auctioneer, list_from),
        ),
        ClientCommand::AuctionListBidderItems {
            auctioneer,
            list_from,
            auction_ids,
        } => writer.send(
            op::CMSG_AUCTION_LIST_BIDDER_ITEMS,
            &messages::auction_list_bidder_items(auctioneer, list_from, &auction_ids),
        ),
        ClientCommand::AuctionSellItem {
            auctioneer,
            items,
            bid,
            buyout,
            etime_minutes,
        } => {
            let [(item, _)] = items.as_slice() else {
                return Ok(());
            };
            writer.send(
                op::CMSG_AUCTION_SELL_ITEM,
                &messages::auction_sell_item_tbc(auctioneer, *item, bid, buyout, etime_minutes),
            )
        }
        ClientCommand::AuctionPlaceBid {
            auctioneer,
            auction_id,
            price,
        } => writer.send(
            op::CMSG_AUCTION_PLACE_BID,
            &messages::auction_place_bid(auctioneer, auction_id, price),
        ),
        ClientCommand::AuctionRemoveItem {
            auctioneer,
            auction_id,
        } => writer.send(
            op::CMSG_AUCTION_REMOVE_ITEM,
            &messages::auction_remove_item(auctioneer, auction_id),
        ),
        ClientCommand::CompleteCinematic => writer.send(op::CMSG_COMPLETE_CINEMATIC, &[]),
        ClientCommand::NextCinematicCamera => writer.send(op::CMSG_NEXT_CINEMATIC_CAMERA, &[]),
        ClientCommand::InitiateTrade { target } => {
            writer.send(op::CMSG_INITIATE_TRADE, &messages::initiate_trade(target))
        }
        ClientCommand::BeginTrade => writer.send(op::CMSG_BEGIN_TRADE, &[]),
        ClientCommand::BusyTrade => writer.send(op::CMSG_BUSY_TRADE, &[]),
        ClientCommand::IgnoreTrade => writer.send(op::CMSG_IGNORE_TRADE, &[]),
        ClientCommand::AcceptTrade { their_state } => {
            writer.send(op::CMSG_ACCEPT_TRADE, &messages::accept_trade(their_state))
        }
        ClientCommand::UnacceptTrade => writer.send(op::CMSG_UNACCEPT_TRADE, &[]),
        ClientCommand::CancelTrade => writer.send(op::CMSG_CANCEL_TRADE, &[]),
        ClientCommand::SetTradeGold { copper } => {
            writer.send(op::CMSG_SET_TRADE_GOLD, &messages::set_trade_gold(copper))
        }
        ClientCommand::SetTradeItem {
            trade_slot,
            bag,
            slot,
        } => writer.send(
            op::CMSG_SET_TRADE_ITEM,
            &messages::set_trade_item(trade_slot, bag, slot),
        ),
        ClientCommand::ClearTradeItem { trade_slot } => writer.send(
            op::CMSG_CLEAR_TRADE_ITEM,
            &messages::clear_trade_item(trade_slot),
        ),
        ClientCommand::SetSheathed { state } => {
            writer.send(op::CMSG_SETSHEATHED, &messages::set_sheathed(state))
        }
        ClientCommand::SetTitle { mask_id } => {
            writer.send(op::CMSG_SET_TITLE, &mask_id.to_le_bytes())
        }
        ClientCommand::CancelMountAura => writer.send(op::CMSG_CANCEL_MOUNT_AURA, &[]),
        // 8606 toggles the flag with an empty packet. ShowHelm/ShowCloak already
        // compare the requested state with PLAYER_FLAGS before queuing a change.
        ClientCommand::ShowingHelm { .. } => writer.send(op::CMSG_SHOWING_HELM, &[]),
        ClientCommand::ShowingCloak { .. } => writer.send(op::CMSG_SHOWING_CLOAK, &[]),
        ClientCommand::TogglePvp => writer.send(op::CMSG_TOGGLE_PVP, &[]),
        ClientCommand::SetPvp { state } => writer.send(op::CMSG_TOGGLE_PVP, &[state]),
        ClientCommand::SetFactionAtWar {
            rep_list_id,
            at_war,
        } => writer.send(
            op::CMSG_SET_FACTION_ATWAR,
            &messages::set_faction_at_war(rep_list_id, at_war),
        ),
        ClientCommand::SetFactionInactive {
            rep_list_id,
            inactive,
        } => writer.send(
            op::CMSG_SET_FACTION_INACTIVE,
            &messages::set_faction_inactive(rep_list_id, inactive),
        ),
        ClientCommand::SetWatchedFaction { rep_list_id } => writer.send(
            op::CMSG_SET_WATCHED_FACTION,
            &messages::set_watched_faction(rep_list_id),
        ),
        ClientCommand::Lfg(benilla_ui::script::LfgRequest::Tbc(request)) => {
            let (opcode, body) = request.encode();
            writer.send(opcode, &body)
        }
        ClientCommand::Lfg(benilla_ui::script::LfgRequest::TbcAutoJoin(enabled)) => {
            writer.send(if enabled { 0x035c } else { 0x035d }, &[])
        }
        ClientCommand::Lfg(benilla_ui::script::LfgRequest::TbcAutoFill(enabled)) => {
            writer.send(if enabled { 0x035e } else { 0x035f }, &[])
        }
        ClientCommand::Logout => writer.send(op::CMSG_LOGOUT_REQUEST, &[]),
        ClientCommand::LogoutCancel => writer.send(op::CMSG_LOGOUT_CANCEL, &[]),
        _ => Ok(()),
    }
}

/// What the logon park's wait ended with.
enum LogonAnswer {
    /// `ChangeRealm` (`0x4defb0`): dial this realm with the logon's session key, under the abandon
    /// generation the ask carried.
    Enter(benilla_protocol::RealmInfo, u64),
    /// A new login supersedes the logon, as the glue screen's login starts the next logon whatever
    /// link the last one left.
    Login(LoginRequest),
    /// The login manager's cancel: the realmd link closes and the thread parks for credentials.
    Close,
    /// The app dropped a channel end.
    Exit,
}

/// How one world attempt ended.
enum WorldEnd {
    /// The cycle is over.
    Cycle(Cycle),
    /// It failed before the roster, reported, or was cancelled, or Change Realm left the session at
    /// character select: the logon park resumes with the realmd link as it stands, as the
    /// reference's state-2 failure arm and the realm connect's disconnect drop only the world
    /// socket. Closed since a world entry, it is dialled again by the next query ([`query`]).
    Failed,
    /// A new login superseded the session at character select.
    Login(LoginRequest),
}

/// Publish a realm list: a fresh one, or with `failed` the last one held, after a query that got
/// no answer (`REALM_LIST_FAILED`). False once the app is gone.
fn publish(
    events_tx: &Sender<SessionEvent>,
    realms: &[benilla_protocol::RealmInfo],
    failed: bool,
) -> bool {
    events_tx
        .send(SessionEvent::RealmList {
            realms: realms.to_vec(),
            failed,
        })
        .is_ok()
}

/// A realm list query on the realmd link, `RequestRealmList`'s (`0x5ab840`) and the connect's own,
/// then the answer published. A request that fails for any reason (the link realmd closed, the 5 s
/// timeout, a reply that does not parse) dials realmd again and asks once more; vmangos closes
/// every link after `MaxSessionDuration`, 300 s by default, while a list may stand longer. False
/// once the app is gone.
///
/// Deviation: the reference re-dials only from `RequestRealmList`, and only when the link is down
/// (the login manager's `+5` clear), with the reconnect challenge (the logon's `+0xc`); the
/// connect's query sends only on a link in state 6 and otherwise nothing, leaving the screen on its
/// connecting dialog for good. Here both queries re-dial on any failure, with a full logon from the
/// cycle's credentials, because benilla's logon has no reconnect exchange and a connect that can
/// never complete is a dead end, not a behaviour; the new session key serves the next world dial as
/// the reconnect's would.
fn query(
    logon: &mut benilla_protocol::Logon,
    req: &LoginRequest,
    events_tx: &Sender<SessionEvent>,
) -> bool {
    let mut ok = logon.refresh_realms(REALM_REFRESH_TIMEOUT);
    if !ok {
        match benilla_protocol::logon_locale(
            &req.host,
            &req.user,
            &req.pass,
            benilla_formats::client_locale().code,
        ) {
            Ok(fresh) => {
                *logon = fresh;
                ok = true;
            }
            Err(e) => bevy::log::warn!("net: realm list re-dial failed: {e:#}"),
        }
    }
    publish(events_tx, &logon.realms, !ok)
}

/// The pre-logon park: waits for credentials. With no realmd link, a realm list query fails at
/// once and a dial or a close has nothing to act on. `None` once the app is gone.
fn login_park(parks: &Parks, events_tx: &Sender<SessionEvent>) -> Option<LoginRequest> {
    bevy::log::info!("net: parked at the login screen — waiting for credentials");
    let Parks {
        login_rx, park_rx, ..
    } = parks;
    loop {
        // No `break` or `continue` inside the `select!` arms: the macro expands into a loop of its
        // own, which they would bind to.
        let answer = crossbeam_channel::select! {
            recv(login_rx) -> req => Some(req.ok()),
            recv(park_rx) -> msg => match msg {
                Err(_) => Some(None),
                Ok(ParkRequest::Realm(RealmRequest::Refresh)) => {
                    (!publish(events_tx, &[], true)).then_some(None)
                }
                Ok(_) => None,
            },
        };
        if let Some(req) = answer {
            return req;
        }
    }
}

/// The logon park: the realmd link is up, or closed since a world entry, and the list published.
/// Waits for the app's realm, answering list queries on the link (`RequestRealmList`, `0x5ab840`);
/// a new login supersedes it and a close ends it.
fn logon_park(
    logon: &mut benilla_protocol::Logon,
    parks: &Parks,
    mut refresh: impl FnMut(&mut benilla_protocol::Logon) -> bool,
) -> LogonAnswer {
    bevy::log::info!(
        "net: parked at the realm list — {} realm(s) published",
        logon.realms.len()
    );
    let Parks {
        login_rx, park_rx, ..
    } = parks;
    loop {
        let answer = crossbeam_channel::select! {
            recv(park_rx) -> msg => match msg {
                Err(_) => Some(LogonAnswer::Exit),
                Ok(ParkRequest::Realm(RealmRequest::Refresh)) => {
                    (!refresh(logon)).then_some(LogonAnswer::Exit)
                }
                Ok(ParkRequest::Realm(RealmRequest::Enter { realm, generation })) => {
                    Some(LogonAnswer::Enter(realm, generation))
                }
                Ok(ParkRequest::Realm(RealmRequest::Close)) => Some(LogonAnswer::Close),
                // No world session here to leave, and no character screen to ask.
                Ok(ParkRequest::Realm(RealmRequest::Leave) | ParkRequest::Char(_)) => None,
            },
            recv(login_rx) -> msg => Some(msg.map_or(LogonAnswer::Exit, LogonAnswer::Login)),
        };
        if let Some(answer) = answer {
            return answer;
        }
    }
}

/// One connection cycle: park for credentials, logon, the logon park over the realm list, world
/// handshake, roster, park at character select, enter the world and stream [`SessionEvent`]s
/// until the socket dies, the character logs out or the app exits. A logon failure emits
/// [`SessionEvent::LoginFailed`] and re-parks for credentials; a world attempt's failure emits it
/// and returns to the logon park; any retry is the app's.
fn run(
    events_tx: &Sender<SessionEvent>,
    writer_tx: &Sender<WriterSwap>,
    parks: &Parks,
    abandon: &AtomicU64,
    ping_clock: &Mutex<PingClock>,
    tails_announced: &mut std::collections::HashSet<u16>,
) -> Result<Cycle> {
    let Some(mut req) = login_park(parks, events_tx) else {
        return Ok(Cycle::Exit);
    };
    'logon: loop {
        // Checked at every stage boundary; a blocking dial's result is discarded.
        let generation = req.generation;
        let canceled = || abandon.load(Ordering::SeqCst) != generation;
        let stage = |s: LoginStage| {
            let _ = events_tx.send(SessionEvent::LoginStage { stage: s });
        };

        // Logon: the dial and the SRP6 exchange against realmd.
        stage(LoginStage::Connecting);
        let mut logon = match benilla_protocol::logon_locale(
            &req.host,
            &req.user,
            &req.pass,
            benilla_formats::client_locale().code,
        ) {
            Ok(l) => l,
            Err(e) => {
                if canceled() {
                    return Ok(Cycle::Repark);
                }
                // A dial that never opened a socket, the one failure the screen can advise on.
                let dial = e.downcast_ref::<benilla_protocol::DialFailure>().cloned();
                // A server refusal carries its auth result byte for the `AUTH_*` string; a
                // transport failure carries none.
                let refusal = e.downcast_ref::<AuthReject>().map(|r| match r.reply {
                    benilla_protocol::LogonReply::Challenge => {
                        benilla_protocol::LoginRefusal::Logon(r.code)
                    }
                    benilla_protocol::LogonReply::Proof => {
                        benilla_protocol::LoginRefusal::LogonProof(r.code)
                    }
                });
                let _ = events_tx.send(SessionEvent::LoginFailed {
                    refusal: if dial.is_some() { None } else { refusal },
                    reason: format!("{e:#}"),
                    terminal: false,
                    dial,
                });
                return Ok(Cycle::Repark);
            }
        };
        if canceled() {
            return Ok(Cycle::Repark);
        }

        // ── The logon park ─────────────────────────────────────────────────────────────────────
        //
        // The login-side list, an empty one included: `RealmList` is a `frameStrata="DIALOG"`
        // frame over the current glue screen. Change Realm is served at the character park.
        //
        // An answer queued during a dead cycle must not answer this list.
        while parks.park_rx.try_recv().is_ok() {}
        if !publish(events_tx, &logon.realms, false) {
            return Ok(Cycle::Exit);
        }
        let mut pick = match logon_park(&mut logon, parks, |l| query(l, &req, events_tx)) {
            LogonAnswer::Enter(realm, generation) => (realm, generation),
            LogonAnswer::Login(next) => {
                req = next;
                continue 'logon;
            }
            LogonAnswer::Close => return Ok(Cycle::Repark),
            LogonAnswer::Exit => return Ok(Cycle::Exit),
        };
        loop {
            let ended = world(
                &req,
                &mut logon,
                pick.clone(),
                events_tx,
                writer_tx,
                parks,
                abandon,
                ping_clock,
                tails_announced,
            )?;
            match ended {
                WorldEnd::Cycle(cycle) => return Ok(cycle),
                WorldEnd::Login(next) => {
                    req = next;
                    continue 'logon;
                }
                WorldEnd::Failed => {
                    match logon_park(&mut logon, parks, |l| query(l, &req, events_tx)) {
                        LogonAnswer::Enter(realm, generation) => pick = (realm, generation),
                        LogonAnswer::Login(next) => {
                            req = next;
                            continue 'logon;
                        }
                        LogonAnswer::Close => return Ok(Cycle::Repark),
                        LogonAnswer::Exit => return Ok(Cycle::Exit),
                    }
                }
            }
        }
    }
}

/// One world attempt and, past the roster, its session: the dial to `pick`'s realm, the roster,
/// the character park, then the world stream. Change Realm at the character park dials again from here with the same
/// session key. A cancel is an abandon generation past the one the pick carried.
#[allow(clippy::too_many_arguments)]
fn world(
    req: &LoginRequest,
    logon: &mut benilla_protocol::Logon,
    pick: (benilla_protocol::RealmInfo, u64),
    events_tx: &Sender<SessionEvent>,
    writer_tx: &Sender<WriterSwap>,
    parks: &Parks,
    abandon: &AtomicU64,
    ping_clock: &Mutex<PingClock>,
    tails_announced: &mut std::collections::HashSet<u16>,
) -> Result<WorldEnd> {
    let Parks {
        login_rx,
        park_rx,
        screen_asks_roster,
    } = parks;
    let stage = |s: LoginStage| {
        let _ = events_tx.send(SessionEvent::LoginStage { stage: s });
    };
    let fail = |refusal: Option<benilla_protocol::LoginRefusal>, reason: String| {
        let _ = events_tx.send(SessionEvent::LoginFailed {
            refusal,
            reason,
            terminal: false,
            dial: None,
        });
        Ok(WorldEnd::Failed)
    };
    // A failure resubmitting cannot fix: the app shows it and does not retry.
    let fail_terminal = |reason: String| {
        let _ = events_tx.send(SessionEvent::LoginFailed {
            refusal: None,
            reason,
            terminal: true,
            dial: None,
        });
        Ok(WorldEnd::Failed)
    };

    // ── The world half, once per realm ─────────────────────────────────────────────────────────
    //
    // Change Realm re-enters this loop: the SRP6 session key authenticates against any world
    // server on the account's list, so a switch costs one world dial and no re-authentication.
    let (mut realm, mut generation) = pick;
    'realm: loop {
        // The generation the app held when it asked for this dial: a Cancel after the ask ends
        // the attempt, however early it lands, and an earlier attempt's cannot.
        let canceled = || abandon.load(Ordering::SeqCst) != generation;
        if canceled() {
            return Ok(WorldEnd::Failed);
        }
        bevy::log::info!(
            "net: realm {:?} ({} of {})",
            realm.name,
            realm.address,
            logon.realms.len()
        );
        let world_addr = realm.address.clone();

        stage(LoginStage::Handshaking);
        // For the queue dialog to name; the roster that carries it comes after the queue.
        let realm_name = Some(realm.name.clone());
        // A queue can last minutes, so it tests the abandon generation itself; otherwise a Cancel
        // would close the dialog while this thread held its place and entered the world anyway.
        let mut on_queue = |event: benilla_protocol::WorldConnectEvent| {
            match event {
                benilla_protocol::WorldConnectEvent::Connected => {
                    // The connect completes: stamped at `0x46851e`, the connected callback
                    // (`0x632060`, called at `0x468530`) takes that stamp and resets the counters.
                    ping_clock.lock_recover().open();
                    stage(LoginStage::WorldConnected);
                }
                benilla_protocol::WorldConnectEvent::Queued(position) => {
                    let _ = events_tx.send(SessionEvent::LoginQueued {
                        position,
                        realm: realm_name.clone(),
                    });
                }
            }
            !canceled()
        };
        let mut session = match WorldSession::connect_queued(
            &world_addr,
            &req.user,
            logon.session_key,
            // The realm list's id, which `CMSG_AUTH_SESSION` names; the server refuses another.
            realm.id,
            &mut on_queue,
        ) {
            Ok(s) => s,
            Err(e) => {
                if canceled() {
                    return Ok(WorldEnd::Failed);
                }
                // A Warden exchange benilla cannot answer is final, not a transport fault.
                if let Some(w) = e.downcast_ref::<WardenRefused>() {
                    return fail_terminal(w.to_string());
                }
                // The world server's refusal code, for the screen's `AUTH_*` string.
                if let Some(r) = e.downcast_ref::<benilla_protocol::WorldAuthReject>() {
                    return fail(
                        Some(benilla_protocol::LoginRefusal::World(r.code)),
                        format!("{e:#}"),
                    );
                }
                return fail(None, format!("world handshake with {world_addr}: {e:#}"));
            }
        };
        // A cancel during the queue must not be overtaken by the roster.
        if canceled() {
            return Ok(WorldEnd::Failed);
        }

        // The roster as the account holds it, an empty one included: the reference builds
        // `CMSG_CHAR_CREATE` in one place, reached only from the create screen. Failures here are
        // still pre-roster.
        //
        // Only a run with no stock glue VM enumerates here and after a create or delete. The stock
        // screen asks for its roster when it shows and after each action it makes
        // (`GetCharacterListUpdate`, [`CharRequest::Enumerate`]), as the reference does: the world
        // connect completes with the authentication response, and the `CMSG_CHAR_ENUM` is the
        // screen's.
        let mut asks = screen_asks_roster.load(Ordering::SeqCst);
        let mut characters = if asks {
            Vec::new()
        } else {
            match session.char_enum() {
                Ok(c) => c,
                Err(e) => {
                    if canceled() {
                        return Ok(WorldEnd::Failed);
                    }
                    if let Some(w) = e.downcast_ref::<WardenRefused>() {
                        return fail_terminal(w.to_string());
                    }
                    return fail(None, format!("character roster: {e:#}"));
                }
            }
        };
        if canceled() {
            return Ok(WorldEnd::Failed);
        }
        // A request or realm answer queued during a dead cycle must not answer this roster: a
        // reconnect must land on the list, not bounce back in off a stale pick. The app re-sends
        // its wants.
        while park_rx.try_recv().is_ok() {}
        let epoch = WORLD_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
        if events_tx
            .send(SessionEvent::WorldAuthenticated {
                realm: realm.clone(),
                epoch,
                generation,
                expansion: session.expansion(),
            })
            .is_err()
        {
            return Ok(WorldEnd::Cycle(Cycle::Exit));
        }
        if !asks
            && events_tx
                .send(SessionEvent::CharacterList {
                    characters: characters.clone(),
                    realm: Some(realm.clone()),
                    cause: RosterCause::Park,
                    epoch,
                    generation,
                })
                .is_err()
        {
            return Ok(WorldEnd::Cycle(Cycle::Exit));
        }

        if !forward_glue(&mut session, events_tx) {
            return Ok(WorldEnd::Cycle(Cycle::Exit));
        }

        // The link: the character park, the world, and back to the park on the same link after a
        // logout or a refused character login (the reference tears the world down and closes
        // nothing). Its first world entry starts the connection's ping block.
        let mut fresh_link = true;
        // The character screens read the AddOn index space before any world entry: the reply is
        // announced once the park has read it.
        let mut reply_announced = false;
        loop {
            // Park at character select until the app answers. Create and delete are serviced in place.
            // If the server kicked the parked socket meanwhile, the login below fails, the cycle
            // restarts and the app re-sends its pick, so the park needs no keepalive.
            bevy::log::info!("net: parked at character select");
            let guid = loop {
                // The realm list's requests and the character screen's share one channel, in the
                // order they were made: `RealmList.xml` is a `frameStrata="DIALOG"` frame, so
                // Change Realm raises it over character select and both must be served while it is
                // open, and a roster ask made before a realm change goes out on this link before
                // the change drops it (the reference sends at the verb, and the realm connect only
                // then closes the link).
                //
                // No `break` or `continue` inside the `select!` arms: the macro expands into a loop of
                // its own, which they would bind to. The arms answer with a [`Parked`].
                let answer = crossbeam_channel::select! {
                    recv(park_rx) -> msg => match msg {
                        Err(_) => Parked::Exit,
                        // `RequestRealmList`: a query on the realmd link, dialled again once Enter
                        // World has closed it, then the list; also Change Realm's first list.
                        Ok(ParkRequest::Realm(RealmRequest::Refresh)) => {
                            if query(logon, req, events_tx) {
                                Parked::StayPut
                            } else {
                                Parked::Exit
                            }
                        }
                        // `RealmListDialogCancelled` over character select is a no-op.
                        Ok(ParkRequest::Realm(RealmRequest::Close)) => Parked::StayPut,
                        // `ChangeRealm(category, index)`: dial the chosen realm with the session key
                        // we hold.
                        Ok(ParkRequest::Realm(RealmRequest::Enter { realm, generation })) => {
                            Parked::Realm(realm, generation)
                        }
                        // The realm connect with the world up drops it first.
                        Ok(ParkRequest::Realm(RealmRequest::Leave)) => Parked::Leave,
                        Ok(ParkRequest::Char(CharRequest::Enter(guid))) => Parked::Play(guid),
                        // Select's Back: drop the parked session, return to the login park.
                        Ok(ParkRequest::Char(CharRequest::Abandon)) => Parked::Repark,
                        Ok(ParkRequest::Char(CharRequest::Create(create))) => {
                            Parked::Acted(CharAction::Create, session.create_character(&create)?)
                        }
                        Ok(ParkRequest::Char(CharRequest::Delete(target))) => {
                            Parked::Acted(CharAction::Delete, session.delete_character(target)?)
                        }
                        // `GetCharacterListUpdate`: the reference asks the world server again
                        // whenever the glue screen wants the list. A Warden refusal is the server's
                        // answer, as at the park entry. The account's account-data times, and a
                        // slot's request or upload: the answers are kept by the next read and
                        // handed on below.
                        Ok(ParkRequest::Char(CharRequest::AccountDataReady)) => {
                            session.ready_for_account_data_times()?;
                            Parked::StayPut
                        }
                        // A success renames the roster row the world entry logs in under.
                        Ok(ParkRequest::Char(CharRequest::Service { opcode, body })) => {
                            if let Some((guid, name)) = session.char_service(opcode, &body)? {
                                if let Some(c) = characters.iter_mut().find(|c| c.guid == guid) {
                                    c.name = name;
                                }
                            }
                            Parked::StayPut
                        }
                        Ok(ParkRequest::Char(CharRequest::RealmSplit(state))) => {
                            session.realm_split(state)?;
                            Parked::StayPut
                        }
                        Ok(ParkRequest::Char(CharRequest::AccountData(wire))) => {
                            match wire {
                                crate::account_data::Wire::Request { slot } => {
                                    session.request_account_data(slot)?
                                }
                                crate::account_data::Wire::Upload { slot, time, bytes } => {
                                    bevy::log::info!(
                                        "net: account data slot {slot} up from the park ({} \
                                         bytes, time {time})",
                                        bytes.len()
                                    );
                                    session.update_account_data(slot, time, &bytes)?
                                }
                            }
                            Parked::StayPut
                        }
                        Ok(ParkRequest::Char(CharRequest::Flush(done))) => {
                            let _ = done.send(());
                            Parked::StayPut
                        }
                        Ok(ParkRequest::Char(CharRequest::Enumerate)) => match session.char_enum() {
                            Ok(c) => {
                                characters = c;
                                Parked::Listed
                            }
                            Err(e) => match e.downcast_ref::<WardenRefused>() {
                                Some(w) => Parked::Refused(w.to_string()),
                                // The stream failed under the ask: the screen's query fails, and
                                // the session ends as a dropped socket does.
                                None => {
                                    let _ = events_tx.send(SessionEvent::RosterFailed { epoch });
                                    return Err(e);
                                }
                            },
                        },
                    },
                    recv(login_rx) -> msg => msg.map_or(Parked::Exit, Parked::Login),
                };
                if !forward_glue(&mut session, events_tx) {
                    return Ok(WorldEnd::Cycle(Cycle::Exit));
                }
                let (action, code) = match answer {
                    Parked::Exit => return Ok(WorldEnd::Cycle(Cycle::Exit)),
                    Parked::Repark => return Ok(WorldEnd::Cycle(Cycle::Repark)),
                    Parked::Login(next) => return Ok(WorldEnd::Login(next)),
                    Parked::StayPut => continue,
                    Parked::Play(guid) => break guid,
                    Parked::Realm(chosen, asked) => {
                        (realm, generation) = (chosen, asked);
                        continue 'realm;
                    }
                    Parked::Leave => return Ok(WorldEnd::Failed),
                    Parked::Refused(reason) => return fail_terminal(reason),
                    Parked::Acted(action, code) => (action, code),
                    Parked::Listed => {
                        if !reply_announced {
                            if let Some(hidden) = hidden_addons(&session) {
                                reply_announced = true;
                                persist_addon_info_files(session.addon_records());
                                bevy::log::info!(
                                    "net: SMSG_ADDON_INFO at the park — {} hidden from the AddOn index space",
                                    hidden.len()
                                );
                                let _ = events_tx.send(SessionEvent::AddonReply { hidden });
                            }
                        }
                        if events_tx
                            .send(SessionEvent::CharacterList {
                                characters: characters.clone(),
                                realm: Some(realm.clone()),
                                cause: RosterCause::Asked,
                                epoch,
                                generation,
                            })
                            .is_err()
                        {
                            return Ok(WorldEnd::Cycle(Cycle::Exit));
                        }
                        continue;
                    }
                };
                // A success changed the roster: under the native policy re-emit it before the
                // result, so the screen has the fresh list when it reacts. The stock screen asks
                // again itself.
                let changed = match action {
                    CharAction::Create => code == messages::CHAR_CREATE_SUCCESS,
                    CharAction::Delete => code == messages::CHAR_DELETE_SUCCESS,
                };
                if changed && !asks {
                    characters = session.char_enum()?;
                    if events_tx
                        .send(SessionEvent::CharacterList {
                            characters: characters.clone(),
                            realm: Some(realm.clone()),
                            cause: RosterCause::Changed,
                            epoch,
                            generation,
                        })
                        .is_err()
                    {
                        return Ok(WorldEnd::Cycle(Cycle::Exit));
                    }
                }
                if events_tx
                    .send(SessionEvent::CharActionResult { action, code })
                    .is_err()
                {
                    return Ok(WorldEnd::Cycle(Cycle::Exit));
                }
            };
            let name = characters
                .iter()
                .find(|c| c.guid == guid)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            // `EnterWorld` closes the realmd link (the login manager's cancel) and nothing in the
            // world reopens it; back at the park, a realm list query dials it again ([`query`]).
            logon.close();
            // No `CMSG_SET_ACTIVE_MOVER` here: it waits for our own player's create, as the
            // reference's does (`super::enter_world_at_create`); a server may drop it before then.
            session.player_login(refuse_once(guid))?;

            let billing_time_rested = session.billing_time_rested();
            let expansion = session.expansion();
            let tutorial_flags = session.take_tutorial_flags();
            // `SMSG_ADDON_INFO` carries no names, so it is paired back against the block we sent. No
            // reply means no AddOn index space at all, carried as `None`. The link's one reply
            // answers every login on it.
            let statuses = session.addon_info().map(<[u8]>::to_vec);
            let addon_info = hidden_addons(&session);
            if !reply_announced {
                persist_addon_info_files(session.addon_records());
            }
            match (&statuses, &addon_info) {
                (Some(statuses), Some(hidden)) => bevy::log::info!(
                    "net: SMSG_ADDON_INFO — {} record(s), {} hidden from the AddOn index space",
                    statuses.len(),
                    hidden.len()
                ),
                _ => bevy::log::warn!(
                    "net: no SMSG_ADDON_INFO — GetNumAddOns() stays 0, as the reference's would"
                ),
            }
            if !forward_glue(&mut session, events_tx) {
                return Ok(WorldEnd::Cycle(Cycle::Exit));
            }
            let (mut reader, writer) = session.into_split()?;
            // The audit starts over here, on the read thread before its first packet, so an ask
            // read before the write thread takes the writer stays owed.
            super::wire_audit::reset(writer.mover());
            // Installed before the entry is announced, so the app's first command finds it.
            let install = WriterSwap::Install {
                writer,
                fresh_link: std::mem::take(&mut fresh_link),
            };
            if writer_tx.send(install).is_err() {
                // The writer thread ends only on app exit.
                return Ok(WorldEnd::Cycle(Cycle::Exit));
            }
            if events_tx
                .send(SessionEvent::Connected {
                    self_guid: guid,
                    name,
                    billing_time_rested,
                    expansion,
                    tutorial_flags,
                    addon_info,
                })
                .is_err()
            {
                return Ok(WorldEnd::Cycle(Cycle::Exit));
            }
            bevy::log::info!("net: connected to {world_addr}");

            let reason = match stream(&mut reader, park_rx, events_tx, ping_clock, tails_announced)?
            {
                StreamEnd::Exit => return Ok(WorldEnd::Cycle(Cycle::Exit)),
                StreamEnd::Back(reason) => reason,
            };
            // The world is torn down and the link kept: the app's teardown edge, then the session
            // joined again at the character park.
            if events_tx
                .send(SessionEvent::Disconnected {
                    reason: reason.into(),
                    end: SessionEnd::LoggedOut,
                })
                .is_err()
            {
                return Ok(WorldEnd::Cycle(Cycle::Exit));
            }
            let Some(writer) = reclaim(writer_tx)? else {
                return Ok(WorldEnd::Cycle(Cycle::Exit));
            };
            session = WorldSession::rejoin(reader, writer)?;
            bevy::log::info!("net: {reason} — back at character select on the same link");
            // With no stock glue VM the park enumerates itself, as on the dial; the stock screen's
            // `CharacterSelect_OnShow` asks for its roster itself.
            asks = screen_asks_roster.load(Ordering::SeqCst);
            if !asks {
                characters = match session.char_enum() {
                    Ok(c) => c,
                    Err(e) => match e.downcast_ref::<WardenRefused>() {
                        Some(w) => return fail_terminal(w.to_string()),
                        None => return Err(e),
                    },
                };
                if events_tx
                    .send(SessionEvent::CharacterList {
                        characters: characters.clone(),
                        realm: Some(realm.clone()),
                        cause: RosterCause::Park,
                        epoch,
                        generation,
                    })
                    .is_err()
                {
                    return Ok(WorldEnd::Cycle(Cycle::Exit));
                }
            }
        }
    } // 'realm
}

/// The packets a glue-time read kept ([`benilla_protocol::world::WorldSession::take_glue_events`]),
/// on to the app in arrival order; `false` once the app is gone.
fn forward_glue(session: &mut WorldSession, events_tx: &Sender<SessionEvent>) -> bool {
    session
        .take_glue_events()
        .into_iter()
        .all(|ev| events_tx.send(ev).is_ok())
}

/// How the world stream ended, short of a socket failure.
enum StreamEnd {
    /// The app dropped a channel end.
    Exit,
    /// `SMSG_LOGOUT_COMPLETE` or `SMSG_CHARACTER_LOGIN_FAILED`, already announced: the world session
    /// is over and the link goes back to character select. The reason names which.
    Back(&'static str),
}

/// The world stream: every packet off the socket into [`SessionEvent`]s until a logout or a refused
/// character login ends the world session, the socket fails or the app exits.
fn stream(
    reader: &mut WorldReader,
    park_rx: &Receiver<ParkRequest>,
    events_tx: &Sender<SessionEvent>,
    ping_clock: &Mutex<PingClock>,
    tails_announced: &mut std::collections::HashSet<u16>,
) -> Result<StreamEnd> {
    // `poll` skips packets it cannot parse; a long run of skips means the stream desynced.
    let (mut skip_run, mut skip_logged) = (0u32, 0u32);
    loop {
        let polled = reader.poll()?;
        note_inbound(); // parsed or not, the census counts liveness
        match polled {
            Poll::Events {
                opcode,
                events,
                tail,
            } => {
                skip_run = 0;
                // A body is length-framed, so a decoder shorter than the server's layout succeeds
                // silently; report it once per opcode, and never skip the packet.
                if tail > 0 && tails_announced.insert(opcode) {
                    bevy::log::info!(
                        "net: opcode {} ({opcode:#06x}) left {tail} trailing byte(s) after \
                         decode (first occurrence; announced once per opcode)",
                        benilla_protocol::messages::opcode_name(opcode).unwrap_or("?"),
                    );
                }
                // Every inbound opcode by name (tag `in`), including one that parsed into no
                // event.
                if benilla_assets::trace::enabled() {
                    benilla_assets::trace::line(
                        "in",
                        &format!(
                            "{opcode:#06x} {} ev={}",
                            benilla_protocol::messages::opcode_name(opcode).unwrap_or("?"),
                            events.len()
                        ),
                    );
                }
                for ev in events {
                    super::wire_audit::inbound(&ev);
                    // The pong bypass: the reference's receive path hands `SMSG_PONG` to its pong
                    // handler inline, not onto the game thread's queue, so it is timed and consumed
                    // here.
                    if let SessionEvent::Pong { sequence } = ev {
                        if let Some(rtt) = ping_clock.lock_recover().record_pong(sequence) {
                            bevy::log::debug!("net: pong seq={sequence} rtt={rtt}ms");
                        }
                        continue;
                    }
                    // A logout or a refused login ends the world session after the app hears it,
                    // so the screen has the reason before the teardown.
                    let back = match ev {
                        SessionEvent::LoggedOut => Some("logged out"),
                        SessionEvent::CharacterLoginFailed { .. } => {
                            Some("character login refused")
                        }
                        _ => None,
                    };
                    // An ask queued in the world must not answer the park this returns to: a
                    // logout must land on the list, not bounce back in off a stale pick. Dropped
                    // before the app hears of the return, so every ask it makes after is served.
                    if back.is_some() {
                        while park_rx.try_recv().is_ok() {}
                    }
                    // Receiver dropped: the app exited.
                    if events_tx.send(ev).is_err() {
                        return Ok(StreamEnd::Exit);
                    }
                    if let Some(reason) = back {
                        return Ok(StreamEnd::Back(reason));
                    }
                }
            }
            Poll::Skipped { opcode, reason } => {
                skip_run += 1;
                // Every skip, uncapped, into the trace (tag `skip`): otherwise a packet that
                // failed to parse looks like one that never arrived.
                if benilla_assets::trace::enabled() {
                    benilla_assets::trace::line("skip", &format!("opcode={opcode:#06x} {reason}"));
                }
                // Capped, but enough for a post-teleport burst of unparseable object updates.
                if skip_logged < 40 {
                    bevy::log::warn!("net: skipping unparseable packet — {reason}");
                    skip_logged += 1;
                }
                // A parse error feeds the dropped-packet tally like an unknown opcode.
                if events_tx
                    .send(SessionEvent::PacketDropped {
                        opcode,
                        unparseable: true,
                    })
                    .is_err()
                {
                    return Ok(StreamEnd::Exit);
                }
                if skip_run > 1024 {
                    return Err(anyhow!("world stream desynced after 1024 skipped packets"));
                }
            }
        }
    }
}

/// Takes the world writer back from the write thread, the world session over and the link kept.
/// `None` once the write thread is gone (app exit).
fn reclaim(writer_tx: &Sender<WriterSwap>) -> Result<Option<WorldWriter>> {
    let (reply, returned) = crossbeam_channel::bounded(1);
    if writer_tx.send(WriterSwap::Reclaim(reply)).is_err() {
        return Ok(None);
    }
    // The install went ahead of this on the same channel, so the writer is there to return.
    returned
        .recv()
        .map(Some)
        .map_err(|_| anyhow!("the write thread held no world writer to return"))
}

/// `WOW_REFUSE_LOGIN=1` makes the server refuse the run's first character login, which cannot be
/// staged by hand. Only the wire guid changes, to one vmangos's `!packet.guid.IsPlayer()` guard
/// refuses; the app still sees the real character. Once only, so the run reaches the recovery
/// instead of looping on the `WOW_CHAR` fast path.
fn refuse_once(guid: u64) -> u64 {
    /// `HIGHGUID_UNIT | 1`: no player's guid. Shared with `benilla-protocol`'s
    /// `login_refusal_probe`.
    const NOT_A_PLAYER: u64 = 0xF130_0000_0000_0001;
    static ARMED: std::sync::OnceLock<AtomicU64> = std::sync::OnceLock::new();
    let armed = ARMED
        .get_or_init(|| AtomicU64::new(u64::from(std::env::var_os("WOW_REFUSE_LOGIN").is_some())));
    if armed.swap(0, Ordering::SeqCst) == 1 {
        bevy::log::warn!("net: WOW_REFUSE_LOGIN — sending this pick with a non-player guid");
        NOT_A_PLAYER
    } else {
        guid
    }
}

/// One [`WriterSwap`] applied to the write thread's writer, its warning count and its keepalive.
fn apply_swap(
    swap: WriterSwap,
    writer: &mut Option<WorldWriter>,
    warned: &mut u32,
    ping_tick: &mut Receiver<Instant>,
    ping_clock: &Mutex<PingClock>,
) {
    match swap {
        WriterSwap::Install {
            writer: w,
            fresh_link,
        } => {
            *writer = Some(w);
            *warned = 0;
            // Sequence 1 is the new socket's first ping, so an old socket's pong cannot match.
            if fresh_link {
                ping_clock.lock_recover().clear();
            }
            // The first keepalive is a full interval after connect.
            *ping_tick = crossbeam_channel::after(PING_INTERVAL);
        }
        WriterSwap::Reclaim(reply) => {
            *ping_tick = crossbeam_channel::never();
            if let Some(w) = writer.take() {
                let _ = reply.send(w);
            }
        }
    }
}

/// The write thread: app commands, writer swaps and the [`PING_INTERVAL`] keepalive. With no live
/// writer, commands drop with a capped warning. Ends when the app drops every command sender.
pub(super) fn writer_loop(
    cmd_rx: &Receiver<ClientCommand>,
    mut writer_rx: Receiver<WriterSwap>,
    ping_clock: &Mutex<PingClock>,
    park: Option<&Sender<ParkRequest>>,
) {
    let mut writer: Option<WorldWriter> = None;
    let mut warned = 0u32;
    // Armed at connect and re-armed by each send, never free-running: the reference pings when
    // `now - lastSent - 30000 >= 0`, with `lastSent` stamped at connect.
    let mut ping_tick = crossbeam_channel::never();
    loop {
        crossbeam_channel::select! {
            recv(writer_rx) -> w => match w {
                Ok(swap) => apply_swap(swap, &mut writer, &mut warned, &mut ping_tick, ping_clock),
                // The read thread ended (app exit). A disconnected receiver is always ready and
                // would spin the select, so stop selecting it.
                Err(_) => writer_rx = crossbeam_channel::never(),
            },
            recv(ping_tick) -> _ => {
                // Sent only with a live writer; the parked character-select socket goes without.
                // Disarmed unless a send is attempted, so a dead connection stops pinging.
                ping_tick = crossbeam_channel::never();
                if let Some(w) = writer.as_mut() {
                    // Re-armed from the send, as the reference measures it; a failed write counts.
                    ping_tick = crossbeam_channel::after(PING_INTERVAL);
                    let (sequence, last_rtt) = ping_clock.lock_recover().begin_ping();
                    if let Err(e) = w.ping(sequence, last_rtt) {
                        if warned < SEND_WARN_CAP {
                            bevy::log::warn!("net: ping send failed: {e:#}");
                            warned += 1;
                        }
                    }
                }
            },
            recv(cmd_rx) -> cmd => {
                let Ok(cmd) = cmd else { return }; // all app senders dropped → app exit
                // The read thread installs a writer before it announces the entry, so a command
                // the app sends on that announcement finds it here even when this wake-up took
                // the command first, whether no writer is held or a lost link's dead one is.
                while let Ok(swap) = writer_rx.try_recv() {
                    apply_swap(swap, &mut writer, &mut warned, &mut ping_tick, ping_clock);
                }
                let Some(w) = writer.as_mut() else {
                    // No world writer: account data and the barrier go to the parked session,
                    // which reads them once the read thread reaches its park.
                    let cmd = match (cmd, park) {
                        (ClientCommand::AccountData(wire), Some(park)) => {
                            let _ = park.send(ParkRequest::Char(CharRequest::AccountData(wire)));
                            continue;
                        }
                        (ClientCommand::Flush(done), Some(park)) => {
                            let _ = park.send(ParkRequest::Char(CharRequest::Flush(done)));
                            continue;
                        }
                        (cmd, _) => cmd,
                    };
                    // Any other command is dropped, and both lines name it.
                    if benilla_assets::trace::enabled() {
                        benilla_assets::trace::line(
                            "wire",
                            &format!("DROPPED — no live session: {cmd:?}"),
                        );
                    }
                    if warned < SEND_WARN_CAP {
                        bevy::log::warn!("net: dropping command — not connected: {cmd:?}");
                        warned += 1;
                    }
                    continue;
                };
                super::wire_audit::outbound(&cmd, w.mover());
                let result = match cmd {
                    ClientCommand::Move {
                        kind,
                        flags,
                        pos,
                        orientation,
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    } => w.send_movement(
                        kind.opcode(),
                        flags,
                        pos,
                        orientation,
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    ),
                    ClientCommand::MoveSplineDone {
                        flags,
                        pos,
                        orientation,
                        spline_id,
                    } => w.move_spline_done(flags, pos, orientation, spline_id),
                    ClientCommand::MoveTimeSkipped { guid, lag_ms } => {
                        w.move_time_skipped(guid, lag_ms)
                    }
                    ClientCommand::TimeSyncResp { counter, client_ms } => {
                        w.time_sync_resp(counter, client_ms)
                    }
                    ClientCommand::WardenReplies => w.warden_replies(),
                    ClientCommand::ForceSpeedAck {
                        kind,
                        guid,
                        counter,
                        speed,
                        flags,
                        pos,
                        orientation,
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    } => w.force_speed_change_ack(
                        kind,
                        guid,
                        counter,
                        speed,
                        flags,
                        pos,
                        orientation,
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    ),
                    ClientCommand::Vehicle(v) => match v {
                        super::VehicleCommand::Empty(opcode) => w.request_vehicle(opcode),
                        super::VehicleCommand::Pitch {
                            opcode,
                            mover,
                            flags,
                            flags2,
                            pos,
                            orientation,
                            pitch,
                        } => w.move_pitch(opcode, mover, flags, flags2, pos, orientation, pitch),
                        super::VehicleCommand::SwitchSeat { vehicle, seat } => {
                            w.request_vehicle_switch_seat(vehicle, seat)
                        }
                        super::VehicleCommand::ByGuid { opcode, guid } => {
                            w.vehicle_guid(opcode, guid)
                        }
                        super::VehicleCommand::Controlled {
                            mover,
                            flags,
                            pos,
                            orientation,
                            seat,
                        } => w.controlled_vehicle(mover, flags, (pos, orientation), seat),
                        super::VehicleCommand::ProjectileHit {
                            caster,
                            spell,
                            cast_id,
                            at,
                        } => w.update_projectile_position(caster, spell, cast_id, at),
                    },
                    ClientCommand::SetActiveMover { guid } => w.set_active_mover(guid),
                    ClientCommand::NotActiveMover {
                        guid,
                        flags,
                        pos,
                        orientation,
                        fall_time,
                    } => w.move_not_active_mover(guid, flags, pos, orientation, fall_time),
                    ClientCommand::FarSight { engage } => w.far_sight(engage),
                    ClientCommand::TeleportAck { guid, counter } => w.teleport_ack(guid, counter),
                    ClientCommand::WorldportAck => w.worldport_ack(),
                    ClientCommand::SetSelection { guid } => w.set_selection(guid),
                    ClientCommand::GetMirrorImageData { guid } => w.get_mirror_image_data(guid),
                    ClientCommand::CancelAutoRepeat => w.cancel_auto_repeat(),
                    ClientCommand::CancelCast { spell_id, count } => w.cancel_cast(count, spell_id),
                    ClientCommand::CancelChannelling { spell_id } => w.cancel_channelling(spell_id),
                    ClientCommand::Chat {
                        kind,
                        target,
                        text,
                        language,
                    } => match kind.chat_type() {
                        Some(chat_type) => {
                            w.send_message_chat(chat_type, language, target.as_deref(), &text)
                        }
                        None => {
                            bevy::log::warn!(
                                "net: {kind:?} chat has no wire type on this client; not sent"
                            );
                            Ok(())
                        }
                    },
                    // The distribution is an enum, so its map to a chat type is total.
                    ClientCommand::AddonMessage {
                        distribution,
                        target,
                        text,
                    } => w.send_addon_message(
                        super::addon_wire_chat_type(distribution),
                        target.as_deref(),
                        &text,
                    ),
                    ClientCommand::JoinChannel {
                        name,
                        password,
                        channel_id,
                        auto_joined,
                        voice,
                    } => w.join_channel(&name, &password, channel_id, auto_joined, voice),
                    ClientCommand::LeaveChannel { name, channel_id } => {
                        w.leave_channel(&name, channel_id)
                    }
                    ClientCommand::ChannelList { name } => w.channel_list(&name),
                    ClientCommand::SetChannelWatch { name } => w.set_channel_watch(&name),
                    ClientCommand::ChannelDisplayList { name } => w.channel_display_list(&name),
                    ClientCommand::RandomRoll { min, max } => w.random_roll(min, max),
                    ClientCommand::ChannelOwner { name } => w.channel_owner(&name),
                    ClientCommand::ChannelSetOwner { name, player } => {
                        w.channel_set_owner(&name, &player)
                    }
                    ClientCommand::ChannelPassword { name, password } => {
                        w.channel_password(&name, &password)
                    }
                    ClientCommand::ChannelModerator { name, player } => {
                        w.channel_moderator(&name, &player)
                    }
                    ClientCommand::ChannelUnmoderator { name, player } => {
                        w.channel_unmoderator(&name, &player)
                    }
                    ClientCommand::ChannelMute { name, player } => w.channel_mute(&name, &player),
                    ClientCommand::ChannelUnmute { name, player } => {
                        w.channel_unmute(&name, &player)
                    }
                    ClientCommand::ChannelInvite { name, player } => {
                        w.channel_invite(&name, &player)
                    }
                    ClientCommand::ChannelKick { name, player } => w.channel_kick(&name, &player),
                    ClientCommand::ChannelBan { name, player } => w.channel_ban(&name, &player),
                    ClientCommand::ChannelUnban { name, player } => {
                        w.channel_unban(&name, &player)
                    }
                    ClientCommand::ChannelAnnouncements { name } => w.channel_announcements(&name),
                    ClientCommand::ChannelModerate { name } => w.channel_moderate(&name),
                    ClientCommand::PlayedTime { show } => w.played_time(show),
                    ClientCommand::SocketGems { item, gems } => w.socket_gems(item, gems),
                    ClientCommand::ItemRefundInfo { item } => w.item_refund_info(item),
                    ClientCommand::ItemRefund { item } => w.item_refund(item),
                    ClientCommand::ReadItem { bag, slot } => w.read_item(bag, slot),
                    ClientCommand::ItemNameQuery { entry } => w.item_name_query(entry),
                    // Commands are written in order, so everything before it is out.
                    ClientCommand::Flush(done) => {
                        let _ = done.send(());
                        Ok(())
                    }
                    ClientCommand::AccountData(crate::account_data::Wire::Request { slot }) => {
                        w.request_account_data(slot)
                    }
                    ClientCommand::AccountData(crate::account_data::Wire::Upload {
                        slot,
                        time,
                        bytes,
                    }) => {
                        bevy::log::info!(
                            "net: account data slot {slot} up ({} bytes, time {time})",
                            bytes.len()
                        );
                        w.update_account_data(slot, time, &bytes)
                    }
                    ClientCommand::NameQuery { guid } => w.name_query(guid),
                    ClientCommand::CreatureQuery { entry, guid } => w.creature_query(entry, guid),
                    ClientCommand::PetNameQuery { pet_number, guid } => {
                        w.pet_name_query(pet_number, guid)
                    }
                    ClientCommand::ItemQuery { entry, guid } => w.item_query(entry, guid),
                    ClientCommand::UseItem {
                        count,
                        bag_index,
                        slot,
                        spell_id,
                        item_guid,
                        target,
                        ..
                    } => w.use_item(count, bag_index, slot, spell_id, item_guid, target),
                    ClientCommand::OpenItem { bag_index, slot } => w.open_item(bag_index, slot),
                    ClientCommand::WrapItem {
                        gift_bag,
                        gift_slot,
                        item_bag,
                        item_slot,
                    } => w.wrap_item(gift_bag, gift_slot, item_bag, item_slot),
                    ClientCommand::AutoEquipItem { bag_index, slot } => {
                        w.auto_equip_item(bag_index, slot)
                    }
                    ClientCommand::SetAmmo { entry } => w.set_ammo(entry),
                    ClientCommand::SwapInvItem { src_slot, dst_slot } => {
                        w.swap_inv_item(src_slot, dst_slot)
                    }
                    ClientCommand::SwapItem {
                        dst_bag,
                        dst_slot,
                        src_bag,
                        src_slot,
                    } => w.swap_item(dst_bag, dst_slot, src_bag, src_slot),
                    ClientCommand::AutoStoreBagItem {
                        src_bag,
                        src_slot,
                        dst_bag,
                    } => w.auto_store_bag_item(src_bag, src_slot, dst_bag),
                    ClientCommand::SplitItem {
                        src_bag,
                        src_slot,
                        dst_bag,
                        dst_slot,
                        count,
                    } => w.split_item(src_bag, src_slot, dst_bag, dst_slot, count),
                    ClientCommand::DestroyItem {
                        bag_index,
                        slot,
                        count,
                    } => w.destroy_item(bag_index, slot, count),
                    ClientCommand::CastSpell {
                        count,
                        spell_id,
                        target,
                    } => w.cast_spell(count, spell_id, target),
                    ClientCommand::CastSpellCorpse {
                        count,
                        spell_id,
                        target,
                        corpse_guid,
                    } => w.cast_spell_corpse(count, spell_id, target, corpse_guid),
                    ClientCommand::CastSpellAtDest {
                        count,
                        spell_id,
                        dest,
                    } => w.cast_spell_at_dest(count, spell_id, dest),
                    ClientCommand::CastSpellAtSource {
                        count,
                        spell_id,
                        src,
                    } => w.cast_spell_at_source(count, spell_id, src),
                    ClientCommand::CancelAura { spell_id } => w.cancel_aura(spell_id),
                    ClientCommand::CancelMountAura => w.cancel_mount_aura(),
                    ClientCommand::DismissCritter { guid } => w.dismiss_critter(guid),
                    ClientCommand::SetActionButton { button, packed } => {
                        w.set_action_button(button, packed)
                    }
                    ClientCommand::TotemDestroyed { slot } => w.totem_destroyed(slot),
                    ClientCommand::SetActionBarToggles { toggles } => {
                        w.set_actionbar_toggles(toggles)
                    }
                    ClientCommand::PetAction {
                        pet_guid,
                        packed,
                        target_guid,
                    } => w.pet_action(pet_guid, packed, target_guid),
                    ClientCommand::PetCastSpell {
                        count,
                        pet_guid,
                        spell_id,
                        target,
                    } => w.pet_cast_spell(count, pet_guid, spell_id, target),
                    ClientCommand::PetCastTrajectory {
                        count,
                        pet_guid,
                        spell_id,
                        shot,
                        flags,
                        flags2,
                        pos,
                        orientation,
                    } => w.pet_cast_trajectory(
                        count,
                        pet_guid,
                        spell_id,
                        &shot,
                        flags,
                        flags2,
                        pos,
                        orientation,
                    ),
                    ClientCommand::UpdateMissileTrajectory {
                        caster,
                        spell_id,
                        shot,
                        flags,
                        flags2,
                        pos,
                        orientation,
                    } => w.update_missile_trajectory(
                        caster,
                        spell_id,
                        &shot,
                        flags,
                        flags2,
                        pos,
                        orientation,
                    ),
                    ClientCommand::PetSetAction { pet_guid, entries } => {
                        w.pet_set_action(pet_guid, &entries)
                    }
                    ClientCommand::PetStopAttack { pet_guid } => w.pet_stop_attack(pet_guid),
                    ClientCommand::PetCancelAura { pet_guid, spell_id } => {
                        w.pet_cancel_aura(pet_guid, spell_id)
                    }
                    ClientCommand::PetSpellAutocast {
                        pet_guid,
                        spell_id,
                        enabled,
                    } => w.pet_spell_autocast(pet_guid, spell_id, enabled),
                    ClientCommand::PetAbandon { pet_guid } => w.pet_abandon(pet_guid),
                    ClientCommand::PetRename { pet_guid, name } => w.pet_rename(pet_guid, &name),
                    ClientCommand::RequestPetInfo => w.request_pet_info(),
                    ClientCommand::AttackSwing { guid } => w.attack_swing(guid),
                    ClientCommand::AttackStop => w.attack_stop(),
                    ClientCommand::SetSheathed { state } => w.set_sheathed(state),
                    ClientCommand::StandStateChange { state } => w.stand_state_change(state),
                    ClientCommand::MountSpecial => w.mount_special(),
                    ClientCommand::Emote { emote_id } => w.emote(emote_id),
                    ClientCommand::TextEmote {
                        text_id,
                        file_index,
                        target,
                    } => w.text_emote(text_id, file_index, target),
                    ClientCommand::GossipHello { guid } => w.gossip_hello(guid),
                    ClientCommand::GossipSelectOption {
                        guid,
                        menu_id,
                        option,
                        code,
                    } => w.gossip_select_option(guid, menu_id, option, code.as_deref()),
                    ClientCommand::NpcTextQuery { text_id, guid } => w.npc_text_query(text_id, guid),
                    ClientCommand::ListInventory { guid } => w.list_inventory(guid),
                    ClientCommand::BuyItem {
                        vendor,
                        entry,
                        slot,
                        count,
                    } => w.buy_item(vendor, entry, slot, count),
                    ClientCommand::BuyItemInSlot {
                        vendor,
                        entry,
                        slot,
                        bag_guid,
                        bag_slot,
                        count,
                    } => w.buy_item_in_slot(vendor, entry, slot, bag_guid, bag_slot, count),
                    ClientCommand::SellItem {
                        vendor,
                        item_guid,
                        count,
                    } => w.sell_item(vendor, item_guid, count),
                    ClientCommand::BuybackItem { vendor, slot } => w.buyback_item(vendor, slot),
                    ClientCommand::RepairItem {
                        vendor,
                        item_guid,
                        guild_bank,
                    } => w.repair_item(vendor, item_guid, guild_bank),
                    ClientCommand::GmTicketCreate {
                        map,
                        pos,
                        text,
                        need_response,
                        more_help,
                    } => w.gm_ticket_create(map, pos, &text, need_response, more_help),
                    ClientCommand::GmTicketUpdate { text } => w.gm_ticket_updatetext(&text),
                    ClientCommand::GmResponseResolve => w.gm_response_resolve(),
                    ClientCommand::GmTicketGet => w.gm_ticket_get(),
                    ClientCommand::GmTicketDelete => w.gm_ticket_delete(),
                    ClientCommand::GmTicketSystemStatus => w.gm_ticket_system_status(),
                    ClientCommand::GmReportLag { kind, map, pos } => {
                        w.gm_report_lag(kind, map, pos)
                    }
                    ClientCommand::GmSurveySubmit {
                        survey,
                        answers,
                        comment,
                    } => w.gm_survey_submit(survey, &answers, &comment),
                    ClientCommand::BinderActivate { binder } => w.binder_activate(binder),
                    ClientCommand::SummonResponse { summoner, agree } => {
                        w.summon_response(summoner, agree)
                    }
                    ClientCommand::TalentWipeConfirm { trainer } => w.talent_wipe_confirm(trainer),
                    ClientCommand::ForceLogout => w.player_logout(),
                    ClientCommand::AreaSpiritHealerQueue { healer } => {
                        w.area_spirit_healer_queue(healer)
                    }
                    ClientCommand::AreaSpiritHealerQuery { healer } => {
                        w.area_spirit_healer_query(healer)
                    }
                    ClientCommand::BattlefieldPort { queue, accept } => {
                        w.battlefield_port(queue, accept)
                    }
                    ClientCommand::RequestBattlefieldScoreData => {
                        w.request_battlefield_score_data()
                    }
                    ClientCommand::LeaveBattlefield { queue } => w.leave_battlefield(queue),
                    ClientCommand::HearthAndResurrect => w.hearth_and_resurrect(),
                    ClientCommand::BattlefieldMgr(r) => {
                        use benilla_ui::script::BattlefieldMgrRequest as R;
                        match r {
                            R::EntryInviteResponse { queue_id, accept } => {
                                w.bf_mgr_entry_invite_response(queue_id as u32, accept)
                            }
                            R::QueueInviteResponse { queue_id, accept } => {
                                w.bf_mgr_queue_invite_response(queue_id as u32, accept)
                            }
                            R::QueueRequest { queue_id } => w.bf_mgr_queue_request(queue_id as u32),
                            R::ExitRequest { queue_id } => w.bf_mgr_exit_request(queue_id as u32),
                        }
                    }
                    ClientCommand::ArenaTeam(c) => {
                        use crate::net::ArenaTeamCommand as A;
                        match c {
                            A::Query { team_id } => w.arena_team_query(team_id),
                            A::Roster { team_id } => w.arena_team_roster(team_id),
                            A::Invite { team_id, name } => w.arena_team_invite(team_id, &name),
                            A::Remove { team_id, name } => w.arena_team_remove(team_id, &name),
                            A::Leader { team_id, name } => w.arena_team_leader(team_id, &name),
                            A::Leave { team_id } => w.arena_team_leave(team_id),
                            A::Disband { team_id } => w.arena_team_disband(team_id),
                            A::Accept => w.arena_team_accept(),
                            A::Decline => w.arena_team_decline(),
                        }
                    }
                    ClientCommand::Lfg(request) => lfg_send(w, request),
                    ClientCommand::Calendar(command) => w.calendar(&command),
                    ClientCommand::TutorialFlag { id } => w.tutorial_flag(id),
                    ClientCommand::TutorialClear => w.tutorial_clear(),
                    ClientCommand::TutorialReset => w.tutorial_reset(),
                    ClientCommand::BattlefieldList {
                        bg_type,
                        xp_disabled,
                    } => w.battlefield_list(bg_type, xp_disabled),
                    ClientCommand::RequestBattlefieldPositions => {
                        w.request_battlefield_positions()
                    }
                    ClientCommand::TabardVendorActivate { npc } => w.tabard_vendor_activate(npc),
                    ClientCommand::SaveGuildEmblem { vendor, design } => {
                        w.save_guild_emblem(vendor, design)
                    }
                    ClientCommand::AlterAppearance { styles } => w.alter_appearance(styles),
                    ClientCommand::BattlemasterHello { npc } => w.battlemaster_hello(npc),
                    ClientCommand::BattlemasterJoin {
                        battlemaster,
                        bg_type,
                        instance_id,
                        as_group,
                    } => w.battlemaster_join(battlemaster, bg_type, instance_id, as_group),
                    ClientCommand::BattlemasterJoinArena {
                        battlemaster,
                        slot,
                        as_group,
                        rated,
                    } => w.battlemaster_join_arena(battlemaster, slot, as_group, rated),
                    ClientCommand::BattlefieldStatusRequest => w.battlefield_status(),
                    ClientCommand::BankerActivate { guid } => w.banker_activate(guid),
                    ClientCommand::SpellClick { guid } => w.spell_click(guid),
                    ClientCommand::BuyBankSlot { guid } => w.buy_bank_slot(guid),
                    ClientCommand::AutoBankItem { bag, slot } => w.autobank_item(bag, slot),
                    ClientCommand::AutoStoreBankItem { bag, slot } => {
                        w.autostore_bank_item(bag, slot)
                    }
                    ClientCommand::TrainerList { trainer } => w.trainer_list(trainer),
                    ClientCommand::TrainerBuySpell { trainer, spell_id } => {
                        w.trainer_buy_spell(trainer, spell_id)
                    }
                    ClientCommand::ListStabledPets { npc } => w.list_stabled_pets(npc),
                    ClientCommand::StablePet { npc } => w.stable_pet(npc),
                    ClientCommand::UnstablePet { npc, pet_number } => {
                        w.unstable_pet(npc, pet_number)
                    }
                    ClientCommand::StableSwapPet { npc, pet_number } => {
                        w.stable_swap_pet(npc, pet_number)
                    }
                    ClientCommand::BuyStableSlot { npc } => w.buy_stable_slot(npc),
                    ClientCommand::LearnTalent { talent_id, rank } => {
                        w.learn_talent(talent_id, rank)
                    }
                    ClientCommand::RemoveGlyph { socket } => w.remove_glyph(socket),
                    ClientCommand::SetTitle { mask_id } => w.set_title(mask_id),
                    ClientCommand::EquipmentSetSave(set) => {
                        w.equipment_set_save(set.guid, set.id, &set.name, &set.icon, &set.items)
                    }
                    ClientCommand::EquipmentSetDelete { guid } => w.equipment_set_delete(guid),
                    ClientCommand::EquipmentSetUse { slots } => w.equipment_set_use(&slots),
                    ClientCommand::LearnPreviewTalents { talents } => {
                        w.learn_preview_talents(&talents)
                    }
                    ClientCommand::PetLearnTalent {
                        pet_guid,
                        talent_id,
                        rank,
                    } => w.pet_learn_talent(pet_guid, talent_id, rank),
                    ClientCommand::LearnPreviewTalentsPet { pet_guid, talents } => {
                        w.learn_preview_talents_pet(pet_guid, &talents)
                    }
                    ClientCommand::UnlearnSkill { skill_id } => w.unlearn_skill(skill_id),
                    ClientCommand::SetFactionAtWar {
                        rep_list_id,
                        at_war,
                    } => w.set_faction_at_war(rep_list_id, at_war),
                    ClientCommand::SetFactionInactive {
                        rep_list_id,
                        inactive,
                    } => w.set_faction_inactive(rep_list_id, inactive),
                    ClientCommand::SetWatchedFaction { rep_list_id } => {
                        w.set_watched_faction(rep_list_id)
                    }
                    ClientCommand::GameObjUse { guid } => w.gameobj_use(guid),
                    ClientCommand::AreaTrigger { trigger_id } => w.area_trigger(trigger_id),
                    ClientCommand::GameObjectQuery { entry, guid } => w.gameobject_query(entry, guid),
                    ClientCommand::PageTextQuery { page_id, guid } => {
                        w.page_text_query(page_id, guid)
                    }
                    ClientCommand::CastSpellGameObject {
                        count,
                        spell_id,
                        go_guid,
                    } => w.cast_spell_gameobject(count, spell_id, go_guid),
                    ClientCommand::CastSpellItem {
                        count,
                        spell_id,
                        item_guid,
                    } => w.cast_spell_item(count, spell_id, item_guid),
                    ClientCommand::CastSpellTradeItem { count, spell_id } => {
                        w.cast_spell_trade_item(count, spell_id)
                    }
                    ClientCommand::CastSpellGlyph { count, spell_id } => {
                        w.cast_spell_glyph(count, spell_id)
                    }
                    ClientCommand::LootMasterGive { guid, slot, target } => {
                        w.loot_master_give(guid, slot, target)
                    }
                    ClientCommand::Loot { guid } => w.loot(guid),
                    ClientCommand::AutostoreLootItem { slot } => w.autostore_loot_item(slot),
                    ClientCommand::LootMoney => w.loot_money(),
                    ClientCommand::LootRelease { guid } => w.loot_release(guid),
                    ClientCommand::LootRoll {
                        looted_target,
                        item_slot,
                        roll_type,
                    } => w.loot_roll(looted_target, item_slot, roll_type),
                    ClientCommand::QuestgiverQuery { npc, quest } => {
                        w.questgiver_query_quest(npc, quest)
                    }
                    ClientCommand::QuestgiverAccept {
                        npc,
                        quest,
                        start_cheat,
                    } => w.questgiver_accept_quest(npc, quest, start_cheat),
                    ClientCommand::QuestgiverComplete { npc, quest } => {
                        w.questgiver_complete_quest(npc, quest)
                    }
                    ClientCommand::QuestgiverRequestReward { npc, quest } => {
                        w.questgiver_request_reward(npc, quest)
                    }
                    ClientCommand::QuestgiverChooseReward { npc, quest, choice } => {
                        w.questgiver_choose_reward(npc, quest, choice)
                    }
                    ClientCommand::QuestQuery { quest } => w.quest_query(quest),
                    ClientCommand::QueryQuestsCompleted => w.query_quests_completed(),
                    ClientCommand::QuestgiverStatusMultipleQuery => {
                        w.questgiver_status_multiple_query()
                    }
                    ClientCommand::QuestPoiQuery { quests } => w.quest_poi_query(&quests),
                    ClientCommand::QuestgiverStatusQuery { npc } => w.questgiver_status_query(npc),
                    ClientCommand::QuestgiverHello { npc } => w.questgiver_hello(npc),
                    ClientCommand::QuestlogRemove { slot } => w.questlog_remove_quest(slot),
                    ClientCommand::PushQuestToParty { quest } => w.push_quest_to_party(quest),
                    ClientCommand::QuestConfirmAccept { quest } => w.quest_confirm_accept(quest),
                    ClientCommand::QuestPushResult { sharer, quest, msg } => {
                        w.quest_push_result(sharer, quest, msg)
                    }
                    ClientCommand::GetMailList { mailbox } => w.get_mail_list(mailbox),
                    ClientCommand::SendMail {
                        mailbox,
                        receiver,
                        subject,
                        body,
                        stationery,
                        package,
                        items,
                        money,
                        cod,
                    } => w.send_mail(
                        mailbox, &receiver, &subject, &body, stationery, package, &items, money,
                        cod,
                    ),
                    ClientCommand::MailTakeMoney { mailbox, mail_id } => {
                        w.mail_take_money(mailbox, mail_id)
                    }
                    ClientCommand::MailTakeItem {
                        mailbox,
                        mail_id,
                        item_guid_low,
                    } => w.mail_take_item(mailbox, mail_id, item_guid_low),
                    ClientCommand::MailMarkAsRead { mailbox, mail_id } => {
                        w.mail_mark_as_read(mailbox, mail_id)
                    }
                    ClientCommand::MailReturnToSender {
                        mailbox,
                        mail_id,
                        sender,
                    } => w.mail_return_to_sender(mailbox, mail_id, sender),
                    ClientCommand::SetTaxiBenchmarkMode { on } => w.set_taxi_benchmark_mode(on),
                    ClientCommand::SkillBuyRank { lines } => w.skill_buy_rank(&lines),
                    ClientCommand::SkillBuyStep { line } => w.skill_buy_step(line),
                    ClientCommand::CancelTempEnchantment { slot } => {
                        w.cancel_temp_enchantment(slot)
                    }
                    ClientCommand::AutoEquipItemSlot { item, slot } => {
                        w.auto_equip_item_slot(item, slot)
                    }
                    ClientCommand::GrantLevel { friend } => w.grant_level(friend),
                    ClientCommand::DeclineChannelInvite { name } => {
                        w.decline_channel_invite(&name)
                    }
                    ClientCommand::OptOutOfLoot { on } => w.opt_out_of_loot(on),
                    ClientCommand::ReportPvpAfk { guid } => w.report_pvp_afk(guid),
                    ClientCommand::ComplainChat {
                        sender,
                        sender_word,
                        chat_type,
                        zone_channel,
                        age_secs,
                        description,
                    } => w.complaint_chat(
                        sender,
                        sender_word,
                        chat_type,
                        zone_channel,
                        age_secs,
                        &description,
                    ),
                    ClientCommand::ComplainMail { sender, mail_id } => {
                        w.complaint_mail(sender, mail_id)
                    }
                    ClientCommand::MailDelete {
                        mailbox,
                        mail_id,
                        reason,
                    } => w.mail_delete(mailbox, mail_id, reason),
                    ClientCommand::MailCreateTextItem { mailbox, mail_id } => {
                        w.mail_create_text_item(mailbox, mail_id)
                    }
                    ClientCommand::ItemTextQuery { item_guid } => w.item_text_query(item_guid),
                    ClientCommand::TbcMailBodyQuery { .. } => Ok(()),
                    ClientCommand::QueryNextMailTime => w.query_next_mail_time(),
                    // The auction house: the auctioneer guid rides on every verb.
                    ClientCommand::AuctionHello { auctioneer } => w.auction_hello(auctioneer),
                    ClientCommand::AuctionListItems { auctioneer, query } => {
                        w.auction_list_items(auctioneer, &query)
                    }
                    ClientCommand::AuctionListOwnerItems {
                        auctioneer,
                        list_from,
                    } => w.auction_list_owner_items(auctioneer, list_from),
                    ClientCommand::AuctionListPendingSales { auctioneer } => {
                        w.auction_list_pending_sales(auctioneer)
                    }
                    ClientCommand::AuctionListBidderItems {
                        auctioneer,
                        list_from,
                        auction_ids,
                    } => w.auction_list_bidder_items(auctioneer, list_from, &auction_ids),
                    ClientCommand::AuctionSellItem {
                        auctioneer,
                        items,
                        bid,
                        buyout,
                        etime_minutes,
                    } => w.auction_sell_item(auctioneer, &items, bid, buyout, etime_minutes),
                    ClientCommand::AuctionPlaceBid {
                        auctioneer,
                        auction_id,
                        price,
                    } => w.auction_place_bid(auctioneer, auction_id, price),
                    ClientCommand::AuctionRemoveItem {
                        auctioneer,
                        auction_id,
                    } => w.auction_remove_item(auctioneer, auction_id),
                    ClientCommand::QueryTime => w.query_time(),
                    // No reply is awaited.
                    ClientCommand::Inspect { target } => w.inspect(target),
                    // Answered on the same opcode.
                    ClientCommand::InspectHonorStats { target } => w
                        .inspect_honor_stats(target)
                        .and_then(|()| w.inspect_arena_teams(target)),
                    ClientCommand::QueryInspectAchievements { target } => {
                        w.query_inspect_achievements(target)
                    }
                    ClientCommand::InitiateTrade { target } => w.initiate_trade(target),
                    ClientCommand::BeginTrade => w.begin_trade(),
                    ClientCommand::BusyTrade => w.busy_trade(),
                    ClientCommand::IgnoreTrade => w.ignore_trade(),
                    ClientCommand::AcceptTrade { their_state } => w.accept_trade(their_state),
                    ClientCommand::UnacceptTrade => w.unaccept_trade(),
                    ClientCommand::CancelTrade => w.cancel_trade(),
                    ClientCommand::SetTradeGold { copper } => w.set_trade_gold(copper),
                    ClientCommand::SetTradeItem {
                        trade_slot,
                        bag,
                        slot,
                    } => w.set_trade_item(trade_slot, bag, slot),
                    ClientCommand::ClearTradeItem { trade_slot } => w.clear_trade_item(trade_slot),
                    ClientCommand::Logout => w.logout_request(),
                    ClientCommand::LogoutCancel => w.logout_cancel(),
                    ClientCommand::OpeningCinematic => w.opening_cinematic(),
                    ClientCommand::CompleteMovie => w.complete_movie(),
                    ClientCommand::CompleteCinematic => w.complete_cinematic(),
                    ClientCommand::NextCinematicCamera => w.next_cinematic_camera(),
                    ClientCommand::MoveModeAck {
                        guid,
                        counter,
                        mode,
                        apply,
                        flags,
                        pos,
                        orientation,
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    } => w.move_mode_ack(
                        guid,
                        counter,
                        mode,
                        apply,
                        flags,
                        (pos, orientation),
                        pitch,
                        fall_time,
                        jump,
                        transport,
                    ),
                    ClientCommand::CollisionHeightAck {
                        guid,
                        counter,
                        height,
                        flags,
                        pos,
                        orientation,
                    } => w.collision_height_ack(guid, counter, height, flags, (pos, orientation)),
                    ClientCommand::KnockBackAck {
                        guid,
                        counter,
                        launch,
                        flags,
                        pos,
                        orientation,
                        transport,
                    } => {
                        w.knock_back_ack(guid, counter, launch, flags, (pos, orientation), transport)
                    }
                    ClientCommand::RepopRequest { automatic } => w.repop_request(automatic),
                    ClientCommand::CorpseQuery => w.corpse_query(),
                    ClientCommand::UiTimeRequest => w.ui_time_request(),
                    ClientCommand::AcceptLevelGrant { granter } => w.accept_level_grant(granter),
                    ClientCommand::CorpseMapPositionQuery { transport } => {
                        w.corpse_map_position_query(transport)
                    }
                    ClientCommand::ReclaimCorpse { corpse } => w.reclaim_corpse(corpse),
                    ClientCommand::SelfRes => w.self_res(),
                    ClientCommand::SpiritHealerActivate { npc } => w.spirit_healer_activate(npc),
                    ClientCommand::ResurrectResponse { caster, accept } => {
                        w.resurrect_response(caster, accept)
                    }
                    ClientCommand::GroupInvite { name, flags } => w.group_invite(&name, flags),
                    ClientCommand::GroupAccept { roles } => w.group_accept(roles),
                    ClientCommand::GroupDecline => w.group_decline(),
                    ClientCommand::GroupUninvite { name } => w.group_uninvite(&name),
                    ClientCommand::GroupUninviteGuid { guid, reason } => {
                        w.group_uninvite_guid(guid, &reason)
                    }
                    ClientCommand::GroupSetLeader { guid } => w.group_set_leader(guid),
                    ClientCommand::GroupLeave => w.group_disband(),
                    ClientCommand::GroupRaidConvert => w.group_raid_convert(),
                    ClientCommand::RequestPartyMemberStats { guid } => {
                        w.request_party_member_stats(guid)
                    }
                    ClientCommand::LootMethod {
                        method,
                        master,
                        threshold,
                    } => w.loot_method(method, master, threshold),
                    ClientCommand::SetRaidTarget { icon, guid } => w.raid_target_set(icon, guid),
                    ClientCommand::RequestRaidTargets => w.raid_target_request(),
                    ClientCommand::MinimapPing { x, y } => w.minimap_ping(x, y),
                    ClientCommand::GroupChangeSubGroup { name, group } => {
                        w.group_change_sub_group(&name, group)
                    }
                    ClientCommand::GroupSwapSubGroup { name, other } => {
                        w.group_swap_sub_group(&name, &other)
                    }
                    ClientCommand::PartyAssignment {
                        assignment,
                        set,
                        guid,
                    } => w.party_assignment(assignment, set, guid),
                    ClientCommand::SavedInstanceExtend {
                        map,
                        difficulty,
                        extend,
                    } => w.set_saved_instance_extend(map, difficulty, extend),
                    ClientCommand::GroupAssistantLeader { guid, grant } => {
                        w.group_assistant_leader(guid, grant)
                    }
                    ClientCommand::ReadyCheckStart => w.ready_check_start(),
                    ClientCommand::ReadyCheckFinish => w.ready_check_finish(),
                    ClientCommand::ReadyCheckAnswer { ready } => w.ready_check_answer(ready),
                    ClientCommand::RequestRaidInfo => w.request_raid_info(),
                    ClientCommand::ResetInstances => w.reset_instances(),
                    ClientCommand::InstanceLockResponse { accept } => {
                        w.instance_lock_response(accept)
                    }
                    ClientCommand::SetDungeonDifficulty { difficulty } => {
                        w.set_dungeon_difficulty(difficulty)
                    }
                    ClientCommand::SetRaidDifficulty { difficulty } => {
                        w.set_raid_difficulty(difficulty)
                    }
                    ClientCommand::DuelAccepted { arbiter } => w.duel_accepted(arbiter),
                    ClientCommand::DuelCancelled { arbiter } => w.duel_cancelled(arbiter),
                    ClientCommand::TogglePvp => w.toggle_pvp(),
                    ClientCommand::SetPvp { state } => w.set_pvp(state),
                    ClientCommand::ShowingHelm { show } => w.showing_helm(show),
                    ClientCommand::ShowingCloak { show } => w.showing_cloak(show),
                    ClientCommand::ContactList { mask } => w.contact_list(mask),
                    ClientCommand::AddFriend { name, note } => w.add_friend(&name, &note),
                    ClientCommand::DelFriend { guid } => w.del_friend(guid),
                    ClientCommand::SetContactNotes { guid, note } => {
                        w.set_contact_notes(guid, &note)
                    }
                    ClientCommand::AddIgnore { name } => w.add_ignore(&name),
                    ClientCommand::DelIgnore { guid } => w.del_ignore(guid),
                    ClientCommand::AddMute { name } => w.add_mute(&name),
                    ClientCommand::DelMute { guid } => w.del_mute(guid),
                    ClientCommand::Who { request } => w.who(&request),
                    ClientCommand::ChatIgnored { guid, reason } => w.chat_ignored(guid, reason),
                    ClientCommand::ChatFiltered { guid } => w.chat_filtered(guid),
                    ClientCommand::GuildQuery { guild_id } => w.guild_query(guild_id),
                    ClientCommand::GuildCreate { name } => w.guild_create(&name),
                    ClientCommand::GuildInvite { name } => w.guild_invite(&name),
                    ClientCommand::GuildAccept => w.guild_accept(),
                    ClientCommand::GuildDecline => w.guild_decline(),
                    ClientCommand::GuildInfoRequest => w.guild_info(),
                    ClientCommand::GuildEventLogQuery => w.guild_event_log_query(),
                    ClientCommand::GuildBankMoneyWithdrawnRequest => w.guild_bank_money_withdrawn(),
                    ClientCommand::GuildBank(send) => w.guild_bank(&send),
                    ClientCommand::GuildPermissionsRequest => w.guild_permissions(),
                    ClientCommand::GuildRosterRequest => w.guild_roster(),
                    ClientCommand::GuildPromote { name } => w.guild_promote(&name),
                    ClientCommand::GuildDemote { name } => w.guild_demote(&name),
                    ClientCommand::GuildLeave => w.guild_leave(),
                    ClientCommand::GuildRemove { name } => w.guild_remove(&name),
                    ClientCommand::GuildDisband => w.guild_disband(),
                    ClientCommand::GuildLeader { name } => w.guild_leader(&name),
                    ClientCommand::GuildMotd { motd } => w.guild_motd(&motd),
                    ClientCommand::GuildRank {
                        rank_id,
                        rights,
                        name,
                        gold_per_day,
                        tabs,
                    } => w.guild_rank(rank_id, rights, &name, gold_per_day, &tabs),
                    ClientCommand::GuildAddRank { name } => w.guild_add_rank(&name),
                    ClientCommand::GuildDelRank => w.guild_del_rank(),
                    ClientCommand::GuildSetPublicNote { name, note } => {
                        w.guild_set_public_note(&name, &note)
                    }
                    ClientCommand::GuildSetOfficerNote { name, note } => {
                        w.guild_set_officer_note(&name, &note)
                    }
                    ClientCommand::GuildInfoText { text } => w.guild_info_text(&text),
                    // Petitions: founding a guild.
                    ClientCommand::PetitionShowList { npc } => w.petition_show_list(npc),
                    ClientCommand::PetitionBuy { npc, name, index } => {
                        w.petition_buy(npc, &name, index)
                    }
                    ClientCommand::PetitionShowSignatures { item } => {
                        w.petition_show_signatures(item)
                    }
                    ClientCommand::PetitionSign { item, byte } => w.petition_sign(item, byte),
                    ClientCommand::OfferPetition {
                        team_size,
                        item,
                        player,
                    } => w.offer_petition(team_size, item, player),
                    ClientCommand::TurnInPetition { item } => w.turn_in_petition(item),
                    ClientCommand::TurnInArenaPetition { item, banner } => {
                        w.turn_in_arena_petition(item, banner)
                    }
                    ClientCommand::PetitionQuery { petition_id, item } => {
                        w.petition_query(petition_id, item)
                    }
                    ClientCommand::PetitionRename { item, name } => w.petition_rename(item, &name),
                    ClientCommand::PetitionDecline { item } => w.petition_decline(item),
                    ClientCommand::TaxiNodeStatusQuery { guid } => w.taxi_node_status_query(guid),
                    ClientCommand::TaxiQueryNodes { guid } => w.taxi_query_available_nodes(guid),
                    ClientCommand::ActivateTaxi {
                        guid,
                        source_node,
                        dest_node,
                    } => w.activate_taxi(guid, source_node, dest_node),
                    ClientCommand::ActivateTaxiExpress { guid, nodes, .. } => {
                        w.activate_taxi_express(guid, &nodes)
                    }
                };
                // Send failures (tag `wire`): the controller's `snd` line records a decision, not a
                // transmission, so a silent `wire` log beside a busy `snd` log means all went out.
                if let Err(e) = result {
                    if benilla_assets::trace::enabled() {
                        benilla_assets::trace::line("wire", &format!("SEND FAILED: {e:#}"));
                    }
                    if warned < SEND_WARN_CAP {
                        bevy::log::warn!("net: send failed: {e:#}");
                        warned += 1;
                    }
                }
            },
        }
    }
}

// The common diagnostic table uses 12340 names. The 8606 writer sends
// these commands at different numbers, including two server-only collisions.
fn sent_opcode_name(opcode: u16, tbc: bool) -> &'static str {
    use benilla_protocol::messages::opcode as op;
    if tbc {
        match opcode {
            op::CMSG_CHANNEL_DISPLAY_LIST_TBC => return "CMSG_CHANNEL_DISPLAY_LIST",
            op::CMSG_SET_CHANNEL_WATCH_TBC => return "CMSG_SET_CHANNEL_WATCH",
            op::CMSG_TOTEM_DESTROYED_TBC => return "CMSG_TOTEM_DESTROYED",
            op::CMSG_REPORT_PVP_AFK_TBC => return "CMSG_REPORT_PVP_AFK",
            _ => {}
        }
    }
    benilla_protocol::messages::opcode_name(opcode).unwrap_or("?")
}

/// One `out` trace line per client packet written to the world socket, whichever session or writer
/// sent it: the hook [`spawn_net`] installs when the `out` tag is on.
fn trace_out(opcode: u16, len: usize, tbc: bool) {
    benilla_assets::trace::line(
        "out",
        &format!("{opcode:#06x} {} len={len}", sent_opcode_name(opcode, tbc)),
    );
}

/// The addons the link's `SMSG_ADDON_INFO` hides from the Lua index space, paired back against
/// the block we sent; `None` with no reply, which leaves no index space at all.
fn hidden_addons(session: &benilla_protocol::world::WorldSession) -> Option<Vec<String>> {
    session.addon_info().map(|statuses| {
        benilla_protocol::messages::hidden_from_reply(
            statuses,
            &benilla_protocol::messages::STOCK_SECURE_ADDONS_WOTLK,
        )
    })
}

/// Persist `.pub` (`0x5f4aa0`, `0x5f4f10`) and `.url` (`0x5f4b80`, `0x5f7a9c`) files under
/// `Interface\AddOns\<n>\` from the server's `SMSG_ADDON_INFO` reply.
fn persist_addon_info_files(records: Option<&[benilla_protocol::messages::AddonInfoRecord]>) {
    let (Some(records), Some(root)) = (records, crate::local_state::addons_dir()) else {
        return;
    };
    persist_addon_info_under(
        &root,
        records,
        &benilla_protocol::messages::STOCK_SECURE_ADDONS_WOTLK,
    );
}

fn persist_addon_info_under(
    addons_root: &std::path::Path,
    records: &[benilla_protocol::messages::AddonInfoRecord],
    sent: &[benilla_protocol::messages::SecureAddon<'_>],
) {
    for (rec, addon) in records.iter().zip(sent) {
        let dir = addons_root.join(addon.name);
        if let Some(key) = &rec.public_key {
            let mut bytes = Vec::with_capacity(257);
            // `0x5f4f10` writes the info byte, not the key flag that gated this key.
            bytes.push(rec.info_provided);
            bytes.extend_from_slice(key);
            let path = dir.join(format!("{}.pub", addon.name));
            if let Err(e) = crate::local_state::write_atomic_bytes(&path, &bytes) {
                bevy::log::warn!("addon info: cannot write {}: {e}", path.display());
            }
        }
        if let Some(url) = &rec.url {
            let path = dir.join(format!("{}.url", addon.name));
            if url.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                let body = format!("[InternetShortcut]\r\nURL={url}\r\n");
                if let Err(e) = crate::local_state::write_atomic(&path, &body) {
                    bevy::log::warn!("addon info: cannot write {}: {e}", path.display());
                }
            }
        }
    }
}

#[cfg(test)]
mod cycle_tests;

#[cfg(test)]
pub(crate) mod fake;

#[cfg(test)]
mod rtt_tests {
    use super::{PingClock, RTT_RING};
    use std::time::Instant;

    /// Arms the clock as the write thread does.
    fn sent(clock: &mut PingClock, sequence: u32) {
        clock.sequence = sequence;
        clock.sent_at = Some(Instant::now());
    }

    /// At a 30 s cadence one spike moves the meter by a fifteenth, not the whole way.
    #[test]
    fn the_reported_latency_is_the_mean_of_a_bounded_ring() {
        let mut clock = PingClock::default();
        assert_eq!(clock.avg_latency_ms(), None, "no pong yet");

        clock.file_rtt(40);
        assert_eq!(clock.avg_latency_ms(), Some(40));
        clock.file_rtt(60);
        assert_eq!(clock.avg_latency_ms(), Some(50), "the mean, not the last");
        assert_eq!(
            clock.last_rtt_ms,
            Some(60),
            "the last sample stays separate"
        );

        // Fill past the ring: only the newest RTT_RING samples count, so the two above age out.
        for _ in 0..RTT_RING {
            clock.file_rtt(100);
        }
        assert_eq!(clock.rtt_ring.len(), RTT_RING);
        assert_eq!(clock.avg_latency_ms(), Some(100));

        clock.clear();
        assert_eq!(clock.avg_latency_ms(), None, "a disconnect forgets it all");
        assert_eq!(clock.last_rtt_ms, None);
    }

    /// A pong from a dead socket (straddling a reconnect, after `clear`) must not enter the ring.
    #[test]
    fn only_the_pong_we_are_waiting_for_is_recorded() {
        let mut clock = PingClock::default();
        assert_eq!(clock.record_pong(1), None, "no ping is in flight");

        sent(&mut clock, 7);
        assert_eq!(
            clock.record_pong(6),
            None,
            "a stale sequence is not our ping"
        );
        assert_eq!(clock.record_pong(8), None, "nor is one we never sent");
        assert!(clock.rtt_ring.is_empty(), "neither entered the ring");

        assert!(clock.record_pong(7).is_some(), "the one we are timing");
        assert_eq!(clock.rtt_ring.len(), 1);
        assert!(clock.avg_latency_ms().is_some());

        // The reconnect edge: cleared, so the old socket's echo has nothing to match.
        clock.clear();
        assert_eq!(
            clock.record_pong(7),
            None,
            "the dead socket's echo is dropped"
        );
        assert_eq!(clock.avg_latency_ms(), None);
    }

    /// The connect's callback stamps the send clock (`0x6320a3`-`0x6320aa`): before any ping, a
    /// pong for sequence 0 times from the connect; the ring stays empty until one lands.
    #[test]
    fn the_open_stamps_the_send_clock() {
        let mut clock = PingClock::default();
        clock.file_rtt(80);
        clock.open();
        assert!(clock.sent_at.is_some(), "stamped at the connect");
        assert_eq!(clock.avg_latency_ms(), None, "the ring reset (`0x632097`)");
        clock.clear();
        assert!(
            clock.sent_at.is_some(),
            "a fresh link's clear keeps the stamp"
        );
        assert!(
            clock.record_pong(0).is_some(),
            "sequence 0 against the stamp"
        );
        assert!(clock.record_pong(1).is_none());
    }

    #[test]
    fn outbound_trace_uses_the_session_build() {
        for (number, name) in [
            (0x03d1, "CMSG_CHANNEL_DISPLAY_LIST"),
            (0x03e3, "CMSG_REPORT_PVP_AFK"),
            (0x03ee, "CMSG_SET_CHANNEL_WATCH"),
            (0x0413, "CMSG_TOTEM_DESTROYED"),
        ] {
            assert_eq!(super::sent_opcode_name(number, true), name);
            assert_ne!(super::sent_opcode_name(number, false), name);
        }
        assert_eq!(
            super::sent_opcode_name(0x03e4, false),
            "CMSG_REPORT_PVP_AFK"
        );
        assert_eq!(super::sent_opcode_name(0xffff, true), "?");
    }

    /// `GetNetStats`' counters: a receipt adds its opcode and body (`0x633354`), a send its 4-byte
    /// opcode word and body (`0x632be0`).
    #[test]
    fn the_byte_counters_count_opcode_and_body() {
        assert_eq!(super::received_bytes(0), 2);
        assert_eq!(super::received_bytes(37), 39);
        assert_eq!(super::sent_bytes(0), 4);
        assert_eq!(super::sent_bytes(37), 41);
    }

    /// The connect zeroes both counters (`0x63208b`, `0x632091`). Other tests' sessions may count
    /// concurrently, so the check is that the large value is gone.
    #[test]
    fn the_open_resets_the_byte_counters() {
        use std::sync::atomic::Ordering;
        super::WORLD_BYTES_IN.store(u32::MAX / 2, Ordering::Relaxed);
        super::WORLD_BYTES_OUT.store(u32::MAX / 2, Ordering::Relaxed);
        let mut clock = PingClock::default();
        assert!(clock.stats().is_none(), "no connection yet");
        clock.open();
        let stats = clock.stats().expect("open");
        assert!(stats.bytes_in < u32::MAX / 4, "{}", stats.bytes_in);
        assert!(stats.bytes_out < u32::MAX / 4, "{}", stats.bytes_out);
        assert_eq!(stats.latency_ms, 0);
    }

    #[test]
    fn addon_info_writes_pub_and_url_and_deletes_empty_url() {
        let tmp = std::env::temp_dir().join(format!("benilla-addon-pub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let sent = &benilla_protocol::messages::STOCK_SECURE_ADDONS_WOTLK[..2];
        let records = vec![
            benilla_protocol::messages::AddonInfoRecord {
                status: 1,
                info_provided: 1,
                public_key: Some([0xAB; 256]),
                revision: Some(0),
                url: Some("https://example.invalid/addon".to_owned()),
            },
            benilla_protocol::messages::AddonInfoRecord {
                status: 2,
                info_provided: 0,
                public_key: None,
                revision: None,
                url: Some(String::new()),
            },
        ];
        // Pre-seed a stale .url on the second addon to verify empty URL deletes it (`0x5f4b80`).
        let second_dir = tmp.join(sent[1].name);
        std::fs::create_dir_all(&second_dir).unwrap();
        let second_url = second_dir.join(format!("{}.url", sent[1].name));
        std::fs::write(&second_url, "[InternetShortcut]\r\nURL=old\r\n").unwrap();

        super::persist_addon_info_under(&tmp, &records, sent);

        let pub_bytes =
            std::fs::read(tmp.join(sent[0].name).join(format!("{}.pub", sent[0].name))).unwrap();
        assert_eq!(pub_bytes.len(), 257);
        assert_eq!(pub_bytes[0], 1);
        assert_eq!(&pub_bytes[1..], &[0xAB; 256]);
        let url_text =
            std::fs::read_to_string(tmp.join(sent[0].name).join(format!("{}.url", sent[0].name)))
                .unwrap();
        assert_eq!(
            url_text,
            "[InternetShortcut]\r\nURL=https://example.invalid/addon\r\n"
        );
        assert!(!second_url.exists(), "empty URL removes existing .url file");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
