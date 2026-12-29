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
    ) -> Result<TbcWorldEntry> {
        let addons = [benilla_protocol::messages::SecureAddon {
            name: "BenillaLocal",
            flags: 0,
            modulus_crc: 0,
            url_crc: 0,
        }];
        TbcWorldEntry::authenticate(self.world_address(&realm.address)?, user, key, &addons)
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
    let _ = events.send(SessionEvent::LoginFailed {
        refusal,
        reason: format!("{err:#}"),
        terminal: false,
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
            let mut session = match login.world(&realm, &request.user, &logon.session_key) {
                Ok(session) => session,
                Err(err) => {
                    if !canceled(generation) {
                        failed(&events, &err);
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
                    expansion: 1,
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
                        .and_then(|()| login.world(&realm, &request.user, &park.logon.session_key))
                        {
                            Ok(new) => session = new,
                            Err(err) => {
                                let _ = events.send(SessionEvent::Disconnected {
                                    reason: format!("8606 world scene: {err:#}"),
                                    end: SessionEnd::Lost,
                                });
                                continue 'login;
                            }
                        }
                    }
                    Err(err) => {
                        warn!("net: 8606 character selection: {err:#}");
                        let _ = events.send(SessionEvent::RosterFailed { epoch });
                        let _ = events.send(SessionEvent::Disconnected {
                            reason: format!("8606 character selection: {err:#}"),
                            end: SessionEnd::Lost,
                        });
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
