//! Loopback framing tests. The provider accepts only these synthetic labels.
//! No live module, game account, challenge or attestation is used.
use super::super::transport::MAX_CLIENT_BODY;
use super::*;

mod admission;
mod scheduled;

const TEST_KEY: [u8; SESSION_KEY_LENGTH] = [23; SESSION_KEY_LENGTH];

struct Fixture;
struct Exchange(u8);

impl TbcWardenProvider for Fixture {
    fn open(
        &self,
        key: &[u8; SESSION_KEY_LENGTH],
    ) -> Result<Box<dyn TbcWardenSession>, TbcWardenRefused> {
        assert!(key == &TEST_KEY);
        Ok(Box::new(Exchange(0)))
    }
}

impl TbcWardenSession for Exchange {
    fn receive(&mut self, packet: &[u8]) -> Result<Vec<Vec<u8>>, TbcWardenRefused> {
        let out = match (self.0, packet) {
            (0, b"fixture/auth") => vec![b"fixture/out-1".to_vec()],
            (1, b"fixture/roster") => vec![b"fixture/out-2".to_vec(), b"fixture/out-3".to_vec()],
            (2, b"fixture/scene") => vec![b"fixture/out-4".to_vec()],
            (0, b"fixture/oversized") => vec![vec![1], vec![0; MAX_CLIENT_BODY + 1]],
            (0, b"fixture/empty") => vec![Vec::new()],
            _ => return Err(TbcWardenRefused),
        };
        self.0 += 1;
        Ok(out)
    }
}

fn peer(
    serve: impl FnOnce(&mut TcpStream, &mut HeaderCrypto) + Send + 'static,
) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        send_server(
            &mut stream,
            None,
            opcode::SMSG_AUTH_CHALLENGE,
            &[1, 2, 3, 4],
        );
        assert_eq!(
            receive_client(&mut stream, None).0,
            u32::from(opcode::CMSG_AUTH_SESSION)
        );
        let mut header = HeaderCrypto::from_tbc_session_key(&TEST_KEY);
        serve(&mut stream, &mut header);
    });
    (address, thread)
}

fn receive_reply(stream: &mut TcpStream, header: &mut HeaderCrypto, expected: &[u8]) {
    assert_eq!(
        receive_client(stream, Some(header)),
        (u32::from(opcode::CMSG_WARDEN_DATA), expected.to_vec())
    );
}

#[test]
fn tbc_warden_roundtrip_spans_auth_roster_and_split_writer() {
    let (address, server) = peer(|stream, header| {
        send_server(
            stream,
            Some(header),
            opcode::SMSG_WARDEN_DATA,
            b"fixture/auth",
        );
        receive_reply(stream, header, b"fixture/out-1");
        send_server(
            stream,
            Some(header),
            opcode::SMSG_AUTH_RESPONSE,
            &[messages::AUTH_OK],
        );
        assert_eq!(
            receive_client(stream, Some(header)).0,
            u32::from(opcode::CMSG_CHAR_ENUM)
        );
        send_server(
            stream,
            Some(header),
            opcode::SMSG_WARDEN_DATA,
            b"fixture/roster",
        );
        receive_reply(stream, header, b"fixture/out-2");
        receive_reply(stream, header, b"fixture/out-3");
        send_server(stream, Some(header), opcode::SMSG_CHAR_ENUM, &[0]);
        assert_eq!(
            receive_client(stream, Some(header)).0,
            u32::from(opcode::CMSG_ATTACKSTOP)
        );
        send_server(
            stream,
            Some(header),
            opcode::SMSG_WARDEN_DATA,
            b"fixture/scene",
        );
        receive_reply(stream, header, b"fixture/out-4");
        assert_eq!(
            receive_client(stream, Some(header)).0,
            u32::from(opcode::CMSG_ATTACKSTOP)
        );
    });
    let mut entry =
        TbcWorldEntry::authenticate_with_warden(address, "test", &TEST_KEY, &[], Some(&Fixture))
            .unwrap();
    assert!(entry.characters().unwrap().is_empty());
    let mut writer = entry.take_writer().unwrap();
    assert!(entry.take_writer().is_err());
    writer.send(opcode::CMSG_ATTACKSTOP, &[]).unwrap();
    assert!(entry.poll_scene().unwrap().is_empty());
    writer.send(opcode::CMSG_ATTACKSTOP, &[]).unwrap();
    server.join().unwrap();
}

#[test]
fn tbc_warden_missing_or_refused_never_writes_a_partial_reply() {
    for request in [
        "fixture/unavailable",
        "fixture/refuse",
        "fixture/empty",
        "fixture/oversized",
    ] {
        let (address, server) = peer(move |stream, header| {
            send_server(
                stream,
                Some(header),
                opcode::SMSG_WARDEN_DATA,
                request.as_bytes(),
            );
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let provider =
            (request != "fixture/unavailable").then_some(&Fixture as &dyn TbcWardenProvider);
        let err =
            TbcWorldEntry::authenticate_with_warden(address, "test", &TEST_KEY, &[], provider)
                .err()
                .expect("must close");
        if provider.is_some() {
            assert!(err.is::<TbcWardenRefused>());
        } else {
            assert!(err.is::<TbcWardenRequired>());
        }
        assert!(!format!("{err:#}").contains(request));
        server.join().unwrap();
    }
}

#[test]
fn tbc_warden_is_serviced_while_character_selection_is_idle() {
    let (tx, rx) = std::sync::mpsc::channel();
    let (address, server) = peer(move |stream, header| {
        send_server(
            stream,
            Some(header),
            opcode::SMSG_AUTH_RESPONSE,
            &[messages::AUTH_OK],
        );
        send_server(
            stream,
            Some(header),
            opcode::SMSG_WARDEN_DATA,
            b"fixture/auth",
        );
        receive_reply(stream, header, b"fixture/out-1");
        tx.send(()).unwrap();
        assert_eq!(
            receive_client(stream, Some(header)).0,
            u32::from(opcode::CMSG_CHAR_ENUM)
        );
        send_server(stream, Some(header), opcode::SMSG_CHAR_ENUM, &[0]);
    });
    let mut entry =
        TbcWorldEntry::authenticate_with_warden(address, "test", &TEST_KEY, &[], Some(&Fixture))
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.try_recv().is_err() {
        assert!(Instant::now() < deadline);
        entry.poll_roster().unwrap();
    }
    // An idle timeout must leave the connection ready for the next request.
    entry.poll_roster().unwrap();
    assert!(entry.characters().unwrap().is_empty());
    server.join().unwrap();
}

#[test]
fn tbc_warden_rechecks_each_connection_and_never_sends_a_local_verdict() {
    use crate::world::{TbcIntegrityFailed, TbcVerifiedImage};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let check: TbcImageCheck = {
        let calls = calls.clone();
        Arc::new(move || match calls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(TbcVerifiedImage {
                cdhash: [7; 20],
                build_pinned: true,
            }),
            _ => Err(TbcIntegrityFailed),
        })
    };
    // No backend on the first connection. On the second the installed
    // fixture would send a reply if a failed check let the request through.
    for provider in [None, Some(&Fixture as &dyn TbcWardenProvider)] {
        let (address, server) = peer(|stream, header| {
            send_server(
                stream,
                Some(header),
                opcode::SMSG_WARDEN_DATA,
                b"fixture/auth",
            );
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let error = TbcWorldEntry::connect_checked(
            address,
            "test",
            &TEST_KEY,
            &[],
            provider,
            Some(check.clone()),
            &mut |_| {},
            &|| false,
        )
        .err()
        .expect("must close");
        if provider.is_some() {
            assert!(error.is::<TbcIntegrityFailed>());
        } else {
            assert!(error.is::<TbcWardenRequired>());
        }
        server.join().unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn tbc_warden_hands_identity_to_the_provider_once_before_first_receive() {
    use crate::world::TbcVerifiedImage;
    struct Observer;
    struct Seen(bool);
    impl TbcWardenProvider for Observer {
        fn open(
            &self,
            _: &[u8; SESSION_KEY_LENGTH],
        ) -> Result<Box<dyn TbcWardenSession>, TbcWardenRefused> {
            Ok(Box::new(Seen(false)))
        }
    }
    impl TbcWardenSession for Seen {
        fn on_verified_image(&mut self, image: TbcVerifiedImage) -> Result<(), TbcWardenRefused> {
            assert!(!self.0 && image.cdhash == [5; 20] && !image.build_pinned);
            self.0 = true;
            Ok(())
        }
        fn receive(&mut self, _: &[u8]) -> Result<Vec<Vec<u8>>, TbcWardenRefused> {
            assert!(self.0);
            Ok(Vec::new())
        }
    }
    let (address, server) = peer(|stream, header| {
        for _ in 0..2 {
            send_server(
                stream,
                Some(header),
                opcode::SMSG_WARDEN_DATA,
                b"fixture/local",
            );
        }
        send_server(
            stream,
            Some(header),
            opcode::SMSG_AUTH_RESPONSE,
            &[messages::AUTH_REJECT],
        );
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let err = TbcWorldEntry::connect_checked(
        address,
        "test",
        &TEST_KEY,
        &[],
        Some(&Observer),
        Some(Arc::new(|| {
            Ok(TbcVerifiedImage {
                cdhash: [5; 20],
                build_pinned: false,
            })
        })),
        &mut |_| {},
        &|| false,
    )
    .err()
    .unwrap();
    assert!(err.is::<WorldAuthReject>());
    server.join().unwrap();
}
