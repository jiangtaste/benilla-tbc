//! Local 8606 login, realm selection and character selection under the stock glue.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::Mutex;

use anyhow::{Context, Result};
use benilla_protocol::{world::TbcWorldEntry, Character, LoginRefusal, Logon, RealmInfo};
use bevy::prelude::*;

use super::{login_park, logon_park, publish, stream_tbc_scene, LogonAnswer};
use super::{
    Arc, AtomicU64, AuthReject, CharAction, CharRequest, ClientCommand, LoginRequest, LoginStage,
    Ordering, ParkRequest, Parks, RealmRequest, Receiver, RosterCause, Sender, SessionEnd,
    SessionEvent, REALM_REFRESH_TIMEOUT, WORLD_EPOCH,
};

/// Resolve both endpoints once per launch, before either login path sends credentials.
#[derive(Resource, Clone, Copy)]
pub(crate) struct LocalTbcLogin {
    pub(crate) auth: SocketAddr,
    world_port: Option<NonZeroU16>,
}

fn port(name: &str, value: Option<&str>) -> Result<Option<NonZeroU16>> {
    value
        .map(|raw| {
            anyhow::ensure!(
                !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()),
                "{name} must be a decimal port"
            );
            raw.parse::<NonZeroU16>()
                .with_context(|| format!("{name} must be in 1..=65535"))
        })
        .transpose()
}

fn loopback(address: &str, default: u16) -> Result<SocketAddr> {
    let address = address
        .parse::<SocketAddr>()
        .or_else(|_| {
            address
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, default))
        })
        .context("8606 requires a numeric loopback address with an optional port")?;
    anyhow::ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "8606 requires a loopback address and a nonzero port"
    );
    Ok(address)
}

impl LocalTbcLogin {
    pub(crate) fn from_env() -> Result<Self> {
        fn optional(key: &str) -> Result<Option<String>> {
            std::env::var_os(key)
                .map(|value| {
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("invalid {key}"))
                })
                .transpose()
        }
        Self::resolve(
            optional("WOW_HOST")?.as_deref(),
            optional("BENILLA_TBC_AUTH_PORT")?.as_deref(),
            optional("BENILLA_TBC_WORLD_PORT")?.as_deref(),
        )
    }

    fn resolve(
        host: Option<&str>,
        auth_port: Option<&str>,
        world_port: Option<&str>,
    ) -> Result<Self> {
        let auth = match port("BENILLA_TBC_AUTH_PORT", auth_port)? {
            Some(port) => SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())),
            None => match host.filter(|s| !s.trim().is_empty()) {
                Some(host) => {
                    loopback(host, benilla_protocol::AUTH_PORT).context("invalid WOW_HOST")?
                }
                None => SocketAddr::from((Ipv4Addr::LOCALHOST, benilla_protocol::AUTH_PORT)),
            },
        };
        Ok(Self {
            auth,
            world_port: port("BENILLA_TBC_WORLD_PORT", world_port)?,
        })
    }

    fn world_address(self, advertised: &str) -> Result<SocketAddr> {
        // A tunnel may remap the port. Always validate the realm's original address first.
        let mut address = loopback(advertised, benilla_protocol::WORLD_PORT)?;
        if let Some(port) = self.world_port {
            address.set_port(port.get());
        }
        Ok(address)
    }

    pub(crate) fn world(
        self,
        realm: &RealmInfo,
        user: &str,
        key: &[u8; 40],
        on_event: &mut dyn FnMut(benilla_protocol::WorldConnectEvent),
        canceled: &dyn Fn() -> bool,
    ) -> Result<TbcWorldEntry> {
        let addons = [benilla_protocol::messages::SecureAddon {
            name: "BenillaLocal",
            flags: 0,
            modulus_crc: 0,
            url_crc: 0,
        }];
        TbcWorldEntry::connect_checked(
            self.world_address(&realm.address)?,
            user,
            key,
            &addons,
            crate::TBC_WARDEN.get_or_init(|| None).as_deref(),
            crate::TBC_IMAGE_CHECK.get_or_init(|| None).clone(),
            on_event,
            canceled,
        )
    }
}

fn authenticate(request: &LoginRequest) -> Result<Logon> {
    let address = loopback(&request.host, benilla_protocol::AUTH_PORT)?;
    let locale = benilla_formats::packed_locale(&benilla_formats::client_locale().folder);
    benilla_protocol::logon_tbc(
        &address.to_string(),
        &request.user,
        &request.pass,
        locale,
        |_, _| Ok([0; 20]),
    )
}

pub(crate) fn warden_message(err: &anyhow::Error, locale: &str) -> Option<&'static str> {
    let chinese = locale.eq_ignore_ascii_case("zhCN");
    if err.is::<benilla_protocol::world::TbcIntegrityFailed>() {
        Some(if chinese {
            "本机客户端完整性复检失败，已关闭连接。请检查程序签名及构建指纹。"
        } else {
            "Local integrity recheck failed. Connection closed. Check the client signature and build pin."
        })
    } else if err.is::<benilla_protocol::world::TbcWardenRequired>() {
        Some(if chinese {
            "此服务器要求 Warden 验证。当前客户端缺少适用于 2.4.3（8606）的 Warden 组件，连接已关闭。"
        } else {
            "This realm requires Warden. This client has no Warden provider for 2.4.3 (8606). The connection was closed."
        })
    } else if err.is::<benilla_protocol::world::TbcWardenRefused>() {
        Some(if chinese {
            "Warden 组件无法完成 2.4.3（8606）验证，连接已关闭。"
        } else {
            "The Warden provider could not complete verification for 2.4.3 (8606). The connection was closed."
        })
    } else {
        None
    }
}

pub(super) fn warden_failure(err: &anyhow::Error) -> bool {
    warden_message(err, "enUS").is_some()
}

pub(super) fn disconnected(events: &Sender<SessionEvent>, err: &anyhow::Error, phase: &str) {
    // Report the terminal cause before cleanup so unattended mode drops its credentials.
    if warden_failure(err) {
        failed(events, err);
    }
    let _ = events.send(SessionEvent::Disconnected {
        reason: format!("8606 {phase}: {err:#}"),
        end: SessionEnd::Lost,
    });
}

fn failed(events: &Sender<SessionEvent>, err: &anyhow::Error) {
    let dial = err.downcast_ref::<benilla_protocol::DialFailure>().cloned();
    let refusal = err
        .downcast_ref::<AuthReject>()
        .map(|r| match r.reply {
            benilla_protocol::LogonReply::Challenge => LoginRefusal::Logon(r.code),
            benilla_protocol::LogonReply::Proof => LoginRefusal::LogonProof(r.code),
        })
        .or_else(|| {
            err.downcast_ref::<benilla_protocol::WorldAuthReject>()
                .map(|r| LoginRefusal::World(r.code))
        });
    let message = warden_message(err, &benilla_formats::client_locale().folder);
    let _ = events.send(SessionEvent::LoginFailed {
        refusal,
        reason: message.map_or_else(|| format!("{err:#}"), str::to_owned),
        terminal: message.is_some(),
        dial,
    });
}

fn refresh(logon: &mut Logon, request: &LoginRequest, events: &Sender<SessionEvent>) -> bool {
    let fresh = logon.refresh_realms(REALM_REFRESH_TIMEOUT)
        || authenticate(request).is_ok_and(|next| {
            *logon = next;
            true
        });
    publish(events, &logon.realms, !fresh)
}

pub(super) fn run(
    login: LocalTbcLogin,
    parks: Parks,
    events: Sender<SessionEvent>,
    commands: Receiver<ClientCommand>,
    abandon: Arc<AtomicU64>,
    ping_clock: Arc<Mutex<super::PingClock>>,
) {
    let mut next = None;
    'login: while let Some(request) = next.take().or_else(|| login_park(&parks, &events)) {
        let canceled = |generation| abandon.load(Ordering::SeqCst) != generation;
        let _ = events.send(SessionEvent::LoginStage {
            stage: LoginStage::Connecting,
        });
        let mut logon = match authenticate(&request) {
            Ok(logon) => logon,
            Err(err) => {
                if !canceled(request.generation) {
                    failed(&events, &err);
                }
                continue;
            }
        };
        if canceled(request.generation) {
            continue;
        }
        while parks.park_rx.try_recv().is_ok() {}
        if !publish(&events, &logon.realms, false) {
            return;
        }
        let mut choice = None;
        loop {
            let answer = choice.take().unwrap_or_else(|| {
                logon_park(&mut logon, &parks, |logon| {
                    refresh(logon, &request, &events)
                })
            });
            let (realm, generation) = match answer {
                LogonAnswer::Enter(realm, generation) => (realm, generation),
                LogonAnswer::Login(new) => {
                    next = Some(new);
                    continue 'login;
                }
                LogonAnswer::Close => continue 'login,
                LogonAnswer::Exit => return,
            };
            if canceled(generation) {
                continue;
            }
            let connect = |key: &[u8; 40]| {
                let _ = events.send(SessionEvent::LoginStage {
                    stage: LoginStage::Handshaking,
                });
                login.world(
                    &realm,
                    &request.user,
                    key,
                    &mut |event| {
                        use benilla_protocol::WorldConnectEvent;
                        let update = match event {
                            WorldConnectEvent::Connected => SessionEvent::LoginStage {
                                stage: LoginStage::WorldConnected,
                            },
                            WorldConnectEvent::Queued(position) => SessionEvent::LoginQueued {
                                position,
                                realm: Some(realm.name.clone()),
                            },
                        };
                        let _ = events.send(update);
                    },
                    &|| canceled(generation),
                )
            };
            let mut session = match connect(&logon.session_key) {
                Ok(session) => session,
                Err(err) => {
                    if !canceled(generation) {
                        failed(&events, &err);
                    }
                    if warden_failure(&err) {
                        continue 'login;
                    }
                    continue;
                }
            };
            if canceled(generation) {
                continue;
            }
            let epoch = WORLD_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
            if events
                .send(SessionEvent::WorldAuthenticated {
                    realm: realm.clone(),
                    epoch,
                    generation,
                    expansion: session.expansion(),
                })
                .is_err()
            {
                return;
            }
            info!(
                "net: 8606 authenticated realm {:?}; waiting for character selection",
                realm.name
            );
            let mut park = RosterPark {
                parks: &parks,
                request: &request,
                events: &events,
                realm: &realm,
                epoch,
                generation,
                logon: &mut logon,
                characters: Vec::new(),
            };
            if !parks.screen_asks_roster.load(Ordering::SeqCst) {
                if let Err(err) = park.list(&mut session, RosterCause::Park) {
                    failed(&events, &err);
                    if warden_failure(&err) {
                        continue 'login;
                    }
                    continue;
                }
            }
            loop {
                match park.wait(&mut session) {
                    Ok(Pick::Realm(answer)) => {
                        choice = Some(answer);
                        break;
                    }
                    Ok(Pick::Leave) => break,
                    Ok(Pick::Character(character)) => {
                        match stream_tbc_scene(
                            crate::TbcSceneConnection { session, character },
                            &events,
                            commands.clone(),
                            &ping_clock,
                        )
                        .and_then(|()| connect(&park.logon.session_key))
                        {
                            Ok(new) => session = new,
                            Err(_) if canceled(generation) => continue 'login,
                            Err(err) => {
                                disconnected(&events, &err, "world scene");
                                continue 'login;
                            }
                        }
                    }
                    Err(err) => {
                        warn!("net: 8606 character selection: {err:#}");
                        let _ = events.send(SessionEvent::RosterFailed { epoch });
                        disconnected(&events, &err, "character selection");
                        continue 'login;
                    }
                }
            }
        }
    }
}

enum Pick {
    Realm(LogonAnswer),
    Leave,
    Character(Character),
}

struct RosterPark<'a> {
    parks: &'a Parks,
    request: &'a LoginRequest,
    events: &'a Sender<SessionEvent>,
    realm: &'a RealmInfo,
    epoch: u64,
    generation: u64,
    logon: &'a mut Logon,
    characters: Vec<Character>,
}

impl RosterPark<'_> {
    fn list(&mut self, session: &mut TbcWorldEntry, cause: RosterCause) -> Result<()> {
        self.characters = session.characters()?;
        info!(
            "net: 8606 character list returned {} character(s)",
            self.characters.len()
        );
        self.events.send(SessionEvent::CharacterList {
            characters: self.characters.clone(),
            realm: Some(self.realm.clone()),
            cause,
            epoch: self.epoch,
            generation: self.generation,
        })?;
        Ok(())
    }

    fn wait(&mut self, session: &mut TbcWorldEntry) -> Result<Pick> {
        loop {
            let message = crossbeam_channel::select! {
                recv(self.parks.login_rx) -> req => {
                    return Ok(Pick::Realm(req.map_or(LogonAnswer::Exit, LogonAnswer::Login)));
                }
                recv(self.parks.park_rx) -> msg => match msg {
                    Ok(message) => message,
                    Err(_) => return Ok(Pick::Realm(LogonAnswer::Exit)),
                },
                default(session.roster_poll_delay()) => {
                    session.poll_roster()?;
                    continue;
                }
            };
            let (action, code, success) = match message {
                ParkRequest::Realm(RealmRequest::Refresh) => {
                    if !refresh(self.logon, self.request, self.events) {
                        return Ok(Pick::Realm(LogonAnswer::Exit));
                    }
                    continue;
                }
                ParkRequest::Realm(RealmRequest::Enter { realm, generation }) => {
                    return Ok(Pick::Realm(LogonAnswer::Enter(realm, generation)));
                }
                ParkRequest::Realm(RealmRequest::Leave) => return Ok(Pick::Leave),
                ParkRequest::Realm(RealmRequest::Close)
                | ParkRequest::Char(CharRequest::Abandon) => {
                    return Ok(Pick::Realm(LogonAnswer::Close));
                }
                ParkRequest::Char(CharRequest::Enumerate) => {
                    self.list(session, RosterCause::Asked)?;
                    continue;
                }
                ParkRequest::Char(CharRequest::Enter(guid)) => {
                    if let Some(character) = self.characters.iter().find(|row| row.guid == guid) {
                        return Ok(Pick::Character(character.clone()));
                    }
                    self.events
                        .send(SessionEvent::CharacterLoginFailed { result: 0 })?;
                    continue;
                }
                ParkRequest::Char(CharRequest::Create(req)) => {
                    let code = session.create_character(&req)?;
                    (
                        CharAction::Create,
                        code,
                        code == benilla_protocol::messages::CHAR_CREATE_SUCCESS,
                    )
                }
                ParkRequest::Char(CharRequest::Delete(guid)) => {
                    // The shared glue manager uses the later build's delete result indexes.
                    let code = match session.delete_character(guid)? {
                        tbc @ 0x3a..=0x3f => tbc + 0x0c,
                        other => other,
                    };
                    (
                        CharAction::Delete,
                        code,
                        code == benilla_protocol::messages::CHAR_DELETE_SUCCESS,
                    )
                }
                ParkRequest::Char(CharRequest::Flush(done)) => {
                    let _ = done.send(());
                    continue;
                }
                ParkRequest::Char(_) => continue,
            };
            if success && !self.parks.screen_asks_roster.load(Ordering::SeqCst) {
                self.list(session, RosterCause::Changed)?;
            }
            self.events
                .send(SessionEvent::CharActionResult { action, code })?;
        }
    }
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    #[test]
    fn standard_ports_and_realm_advertisements() {
        let login = LocalTbcLogin::resolve(None, None, None).unwrap();
        assert_eq!(login.auth.to_string(), "127.0.0.1:3724");
        assert_eq!(login.world_address("127.0.0.1").unwrap().port(), 8085);
        assert_eq!(
            login.world_address("127.0.0.1:41003").unwrap().port(),
            41003
        );
        let host = LocalTbcLogin::resolve(Some("[::1]:41004"), None, None).unwrap();
        assert_eq!(host.auth.to_string(), "[::1]:41004");
    }

    #[test]
    fn tunnel_overrides_are_independent_and_session_scoped() {
        let login =
            LocalTbcLogin::resolve(Some("127.0.0.1:41003"), Some("41001"), Some("41002")).unwrap();
        assert_eq!(login.auth.to_string(), "127.0.0.1:41001");
        assert_eq!(
            login.world_address("[::1]:41004").unwrap().to_string(),
            "[::1]:41002"
        );
        let mut list = crate::realmlist::Realmlist::pinned(login.auth.to_string());
        list.set("127.0.0.1:41005");
        assert_eq!(list.address(), "127.0.0.1:41001");
    }

    #[test]
    fn invalid_tunnel_settings_never_fall_back_or_allow_remote_realms() {
        for port in ["", "0", "65536", "-1", "+1", "x", " 42"] {
            assert!(LocalTbcLogin::resolve(None, Some(port), None).is_err());
            assert!(LocalTbcLogin::resolve(None, None, Some(port)).is_err());
        }
        let login = LocalTbcLogin::resolve(None, None, Some("41002")).unwrap();
        for addr in [
            "192.0.2.1",
            "[2001:db8::1]:42",
            "example.org:42",
            "127.0.0.1:0",
            "127.0.0.1:65536",
        ] {
            assert!(LocalTbcLogin::resolve(Some(addr), None, None).is_err());
            assert!(login.world_address(addr).is_err());
        }
    }
}

#[cfg(test)]
mod warden_tests {
    use super::*;

    #[test]
    fn tbc_warden_message_has_no_raw_transport_details() {
        let missing =
            anyhow::Error::new(benilla_protocol::world::TbcWardenRequired).context("private");
        let refused =
            anyhow::Error::new(benilla_protocol::world::TbcWardenRefused).context("private");
        for locale in ["zhCN", "enUS"] {
            let a = warden_message(&missing, locale).unwrap();
            let b = warden_message(&refused, locale).unwrap();
            assert_ne!(a, b);
            assert!([a, b]
                .iter()
                .all(|msg| msg.contains("8606") && !msg.contains("private")));
        }
        assert!(warden_message(&missing, "zhCN").unwrap().contains("缺少"));
        assert!(warden_message(&anyhow::anyhow!("IO error"), "enUS").is_none());
    }

    #[test]
    fn tbc_warden_errors_are_terminal_even_with_transport_context() {
        let (tx, rx) = crossbeam_channel::unbounded();
        for error in [
            anyhow::Error::new(benilla_protocol::world::TbcIntegrityFailed),
            anyhow::Error::new(benilla_protocol::world::TbcWardenRequired),
            anyhow::Error::new(benilla_protocol::world::TbcWardenRefused),
        ] {
            disconnected(&tx, &error.context("character list"), "roster");
            assert!(matches!(
                rx.try_recv(),
                Ok(SessionEvent::LoginFailed { terminal: true, .. })
            ));
            assert!(matches!(
                rx.try_recv(),
                Ok(SessionEvent::Disconnected { .. })
            ));
        }
        disconnected(&tx, &anyhow::anyhow!("connection lost"), "scene");
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionEvent::Disconnected { .. })
        ));
        assert!(rx.is_empty());
    }
}
