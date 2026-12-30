//! Only synthetic labels and the loopback peer are used here.
use super::*;

#[derive(Clone, Copy)]
enum Timed {
    Complete,
    Refuse,
    Stuck,
}
struct Deferred {
    mode: Timed,
    alarm: Option<Instant>,
}

impl TbcWardenProvider for Timed {
    fn open(
        &self,
        _: &[u8; SESSION_KEY_LENGTH],
    ) -> Result<Box<dyn TbcWardenSession>, TbcWardenRefused> {
        Ok(Box::new(Deferred {
            mode: *self,
            alarm: None,
        }))
    }
}

impl TbcWardenSession for Deferred {
    fn receive(&mut self, packet: &[u8]) -> Result<Vec<Vec<u8>>, TbcWardenRefused> {
        assert_eq!(packet, b"fixture/defer");
        self.alarm = Some(Instant::now() + Duration::from_millis(20));
        Ok(Vec::new())
    }

    fn next_wakeup(&self) -> Option<Instant> {
        self.alarm
    }

    fn on_timer(&mut self) -> Result<Vec<Vec<u8>>, TbcWardenRefused> {
        assert!(self.alarm.unwrap() <= Instant::now());
        match self.mode {
            Timed::Refuse => return Err(TbcWardenRefused),
            Timed::Complete => self.alarm = None,
            Timed::Stuck => {}
        }
        Ok(vec![b"fixture/done".to_vec()])
    }
}

fn defer(stream: &mut TcpStream, header: &mut HeaderCrypto) {
    send_server(
        stream,
        Some(header),
        opcode::SMSG_WARDEN_DATA,
        b"fixture/defer",
    );
}

#[test]
fn tbc_warden_timer_resumes_partial_admission_header_and_body() {
    for split in [1, 3, 6] {
        let (address, server) = peer(move |stream, header| {
            defer(stream, header);
            // Hold the rest of a regular admission packet until the callback
            // has run. Losing any bytes here would desynchronize the next read.
            let mut packet = [0u8; 15];
            packet[..2].copy_from_slice(&13u16.to_be_bytes());
            packet[2..4].copy_from_slice(&opcode::SMSG_AUTH_RESPONSE.to_le_bytes());
            packet[4] = messages::AUTH_OK;
            header.encrypter().encrypt(&mut packet[..4]);
            stream.write_all(&packet[..split]).unwrap();
            receive_reply(stream, header, b"fixture/done");
            stream.write_all(&packet[split..]).unwrap();
            assert_eq!(
                receive_client(stream, Some(header)).0,
                u32::from(opcode::CMSG_CHAR_ENUM)
            );
            send_server(stream, Some(header), opcode::SMSG_CHAR_ENUM, &[0]);
        });
        let mut entry = TbcWorldEntry::authenticate_with_warden(
            address,
            "test",
            &TEST_KEY,
            &[],
            Some(&Timed::Complete),
        )
        .unwrap();
        assert_eq!(entry.expansion(), 0);
        assert!(entry.characters().unwrap().is_empty());
        server.join().unwrap();
    }
}

#[test]
fn tbc_warden_deferred_failure_is_terminal_and_sends_nothing() {
    for mode in [Timed::Refuse, Timed::Stuck] {
        let (address, server) = peer(|stream, header| {
            defer(stream, header);
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let err =
            TbcWorldEntry::authenticate_with_warden(address, "test", &TEST_KEY, &[], Some(&mode))
                .err()
                .expect("timer must end the session");
        assert!(err.is::<TbcWardenRefused>());
        assert!(!format!("{err:#}").contains("fixture"));
        server.join().unwrap();
    }
}

#[test]
fn tbc_warden_timer_runs_while_idle_and_after_writer_split() {
    let (tx, rx) = std::sync::mpsc::channel();
    let (address, server) = peer(move |stream, header| {
        send_server(
            stream,
            Some(header),
            opcode::SMSG_AUTH_RESPONSE,
            &[messages::AUTH_OK],
        );
        defer(stream, header);
        receive_reply(stream, header, b"fixture/done");
        tx.send(()).unwrap();
        assert_eq!(
            receive_client(stream, Some(header)).0,
            u32::from(opcode::CMSG_ATTACKSTOP)
        );
        defer(stream, header);
        receive_reply(stream, header, b"fixture/done");
        send_server(stream, Some(header), opcode::SMSG_LOGOUT_COMPLETE, &[]);
    });
    let mut entry = TbcWorldEntry::authenticate_with_warden(
        address,
        "test",
        &TEST_KEY,
        &[],
        Some(&Timed::Complete),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while rx.try_recv().is_err() {
        assert!(Instant::now() < deadline);
        entry.poll_roster().unwrap();
    }
    let mut writer = entry.take_writer().unwrap();
    writer.send(opcode::CMSG_ATTACKSTOP, &[]).unwrap();
    assert!(entry.poll_scene().unwrap().is_empty());
    assert!(matches!(
        entry.poll_scene().unwrap().as_slice(),
        [crate::SessionEvent::LoggedOut]
    ));
    server.join().unwrap();
}
