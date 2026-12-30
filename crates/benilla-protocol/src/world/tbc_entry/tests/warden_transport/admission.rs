use super::*;
use crate::messages::opcode::{SMSG_AUTH_RESPONSE, SMSG_WARDEN_DATA};
use crate::WorldConnectEvent;
use crate::WorldConnectEvent::{Connected, Queued};

fn first_position(stream: &mut TcpStream, header: &mut HeaderCrypto) {
    // CMaNGOS sends billing and expansion once, then just the status and position.
    let mut body = [0; 15];
    body[0] = messages::AUTH_WAIT_QUEUE;
    body[10] = 1;
    body[11..].copy_from_slice(&258u32.to_le_bytes());
    send_server(stream, Some(header), SMSG_AUTH_RESPONSE, &body);
}

fn admit(
    address: std::net::SocketAddr,
    provider: Option<&dyn TbcWardenProvider>,
    events: &mut Vec<WorldConnectEvent>,
) -> Result<TbcWorldEntry> {
    TbcWorldEntry::connect_queued(
        address,
        "test",
        &TEST_KEY,
        &[],
        provider,
        &mut |event| events.push(event),
        &|| false,
    )
}

#[test]
fn tbc_warden_queue_keeps_one_session_until_short_admission() {
    let (address, server) = peer(|stream, header| {
        first_position(stream, header);
        send_server(stream, Some(header), SMSG_WARDEN_DATA, b"fixture/auth");
        receive_reply(stream, header, b"fixture/out-1");
        send_server(
            stream,
            Some(header),
            SMSG_AUTH_RESPONSE,
            &[messages::AUTH_WAIT_QUEUE, 7, 0, 0, 0],
        );
        send_server(stream, Some(header), SMSG_WARDEN_DATA, b"fixture/roster");
        receive_reply(stream, header, b"fixture/out-2");
        receive_reply(stream, header, b"fixture/out-3");
        send_server(
            stream,
            Some(header),
            SMSG_AUTH_RESPONSE,
            &[messages::AUTH_OK],
        );
    });
    let mut events = vec![];
    let entry = admit(address, Some(&Fixture), &mut events).unwrap();
    assert_eq!(entry.expansion(), 1);
    assert_eq!(events, [Connected, Queued(Some(258)), Queued(Some(7))]);
    server.join().unwrap();
}

#[test]
fn tbc_warden_queue_distinguishes_rejection_malformed_update_and_missing_provider() {
    const CASES: [(u16, &[u8]); 3] = [
        (SMSG_AUTH_RESPONSE, &[messages::AUTH_REJECT]),
        (SMSG_AUTH_RESPONSE, &[messages::AUTH_WAIT_QUEUE, 1, 2]),
        (SMSG_WARDEN_DATA, b"fixture/unavailable"),
    ];
    for (op, body) in CASES {
        let (address, server) = peer(move |stream, header| {
            first_position(stream, header);
            send_server(stream, Some(header), op, body);
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let mut events = vec![];
        let err = admit(address, None, &mut events).err().expect("must stop");
        assert_eq!(events, [Connected, Queued(Some(258))]);
        match (op, body) {
            (SMSG_WARDEN_DATA, _) => assert!(err.is::<TbcWardenRequired>()),
            (_, [messages::AUTH_REJECT]) => {
                assert_eq!(
                    err.downcast_ref::<WorldAuthReject>().unwrap().code,
                    messages::AUTH_REJECT
                );
            }
            _ => {
                assert!(!err.is::<WorldAuthReject>());
                assert!(!err.is::<TbcWardenRequired>());
                assert!(!err.is::<std::io::Error>());
            }
        }
        server.join().unwrap();
    }
}

#[test]
fn tbc_warden_quiet_queue_can_be_canceled_without_another_packet() {
    let (address, server) = peer(|stream, header| {
        first_position(stream, header);
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let queued = std::sync::OnceLock::<Instant>::new();
    let canceled = || {
        queued
            .get()
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(50))
    };
    let err = TbcWorldEntry::connect_queued(
        address,
        "test",
        &TEST_KEY,
        &[],
        Some(&Fixture),
        &mut |event| {
            if matches!(event, Queued(_)) {
                queued.set(Instant::now()).unwrap();
            }
        },
        &canceled,
    )
    .err()
    .expect("must cancel");
    assert!(canceled());
    assert!(!err.is::<std::io::Error>());
    server.join().unwrap();
}

#[test]
fn tbc_warden_invalid_first_packet_never_opens_a_provider() {
    struct Unreachable;
    impl TbcWardenProvider for Unreachable {
        fn open(
            &self,
            _: &[u8; SESSION_KEY_LENGTH],
        ) -> Result<Box<dyn TbcWardenSession>, TbcWardenRefused> {
            panic!("provider opened before a valid world challenge");
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        send_server(&mut stream, None, SMSG_AUTH_RESPONSE, &[messages::AUTH_OK]);
    });
    assert!(admit(address, Some(&Unreachable), &mut vec![]).is_err());
    server.join().unwrap();
}
