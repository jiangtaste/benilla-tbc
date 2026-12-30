//! Per-connection provider scheduling. A timeout inside a partially read frame
//! must resume that same read, never reinterpret a body byte as a new header.

use std::io::{self, Read};

use super::*;

const CANCEL_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const MAX_CLIENT_BODY: usize = u16::MAX as usize - 4;

#[derive(Default)]
pub(super) struct WardenLink {
    session: Option<Box<dyn TbcWardenSession>>,
    first_check: Option<TbcImageCheck>,
    next: Option<Instant>,
}

impl WardenLink {
    pub(super) fn open(
        provider: Option<&dyn TbcWardenProvider>,
        key: &[u8; SESSION_KEY_LENGTH],
        first_check: Option<TbcImageCheck>,
    ) -> Result<Self> {
        Ok(Self {
            session: provider.map(|p| p.open(key)).transpose()?,
            first_check,
            next: None,
        })
    }

    fn run(
        &mut self,
        stream: &mut TcpStream,
        outbound: &Mutex<Encrypter>,
        packet: Option<&[u8]>,
    ) -> Result<()> {
        let result = (|| {
            // Measure once per connection, even when no compatible backend
            // is linked. A local success never grants remote admission.
            let image = self.first_check.take().map(|verify| verify()).transpose()?;
            let backend = self.session.as_mut().ok_or(TbcWardenRequired)?;
            if let Some(image) = image {
                backend.on_verified_image(image)?;
            }
            let replies = match packet {
                Some(body) => backend.receive(body)?,
                None => backend.on_timer()?,
            };
            self.next = backend.next_wakeup();
            // A stuck timer must not spin on the network thread. Validate the
            // whole batch before any write, even when the output was deferred.
            if (packet.is_none() && self.next.is_some_and(|at| at <= Instant::now()))
                || replies
                    .iter()
                    .any(|r| r.is_empty() || r.len() > MAX_CLIENT_BODY)
            {
                return Err(TbcWardenRefused.into());
            }
            if !replies.is_empty() {
                send_batch(stream, outbound, opcode::CMSG_WARDEN_DATA, &replies)?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = stream.shutdown(Shutdown::Both);
            *self = Self::default();
        }
        result
    }

    fn service(&mut self, stream: &mut TcpStream, outbound: &Mutex<Encrypter>) -> Result<()> {
        if self.next.is_some_and(|at| at <= Instant::now()) {
            self.run(stream, outbound, None)?;
        }
        Ok(())
    }
}

impl TbcWorldEntry {
    pub(super) fn handle_warden(&mut self, body: &[u8]) -> Result<()> {
        self.warden
            .run(&mut self.stream, &self.outbound, Some(body))
    }

    /// The maximum time the character screen may sleep before calling
    /// poll_roster. Incoming requests can wake the screen earlier.
    pub fn roster_poll_delay(&self) -> Duration {
        let idle = Duration::from_millis(150);
        self.warden.next.map_or(idle, |at| {
            idle.min(at.saturating_duration_since(Instant::now()))
        })
    }

    pub(super) fn service_warden(&mut self) -> Result<()> {
        self.warden.service(&mut self.stream, &self.outbound)
    }

    pub(super) fn read_frame(
        &mut self,
        deadline: Option<Instant>,
        canceled: Option<&dyn Fn() -> bool>,
    ) -> Result<(u16, Vec<u8>)> {
        // Ordinary in-world traffic needs neither a timer nor periodic wakeups.
        if deadline.is_none() && canceled.is_none() && self.warden.next.is_none() {
            self.stream.set_read_timeout(None)?;
            return recv_raw(&mut self.stream, Some(&mut self.decrypter));
        }
        let mut reader = ScheduledRead {
            stream: &mut self.stream,
            warden: &mut self.warden,
            outbound: &self.outbound,
            deadline,
            canceled,
            failure: None,
        };
        let result = recv_raw(&mut reader, Some(&mut self.decrypter));
        // Preserve typed provider failures across the std::io::Read boundary.
        match reader.failure {
            Some(err) => Err(err),
            None => result,
        }
    }
}

struct ScheduledRead<'a> {
    stream: &'a mut TcpStream,
    warden: &'a mut WardenLink,
    outbound: &'a Mutex<Encrypter>,
    deadline: Option<Instant>,
    canceled: Option<&'a dyn Fn() -> bool>,
    failure: Option<anyhow::Error>,
}

impl ScheduledRead<'_> {
    fn arm(&mut self) -> Result<()> {
        anyhow::ensure!(
            !self.canceled.is_some_and(|f| f()),
            "8606 world login canceled"
        );
        let expired = || self.deadline.is_some_and(|at| at <= Instant::now());
        anyhow::ensure!(
            !expired(),
            "timed out waiting for a matching 8606 world packet"
        );
        self.warden.service(self.stream, self.outbound)?;
        let now = Instant::now();
        let wake = [
            self.deadline,
            self.warden.next,
            self.canceled.map(|_| now + CANCEL_INTERVAL),
        ]
        .into_iter()
        .flatten()
        .min();
        let timeout = wake.map(|at| {
            at.saturating_duration_since(now)
                .max(Duration::from_millis(1))
        });
        self.stream.set_read_timeout(timeout)?;
        Ok(())
    }
}

impl Read for ScheduledRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Err(err) = self.arm() {
                self.failure = Some(err);
                return Err(io::Error::other("8606 scheduled read stopped"));
            }
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue
                }
                other => return other,
            }
        }
    }
}

pub(super) fn send_8606(
    stream: &mut TcpStream,
    outbound: &Mutex<Encrypter>,
    op: u16,
    body: &[u8],
) -> Result<()> {
    anyhow::ensure!(
        body.len() <= MAX_CLIENT_BODY,
        "8606 client packet too large"
    );
    send_batch(stream, outbound, op, &[body])
}

fn send_batch(
    stream: &mut TcpStream,
    outbound: &Mutex<Encrypter>,
    op: u16,
    bodies: &[impl AsRef<[u8]>],
) -> Result<()> {
    // Keep a multi-packet provider batch contiguous with respect to gameplay
    // sends. Never hold this lock while running the provider or waiting for input.
    let mut encrypter = outbound
        .lock()
        .map_err(|_| anyhow!("8606 writer unavailable"))?;
    for body in bodies {
        if let Err(err) = send_packet(stream, Some(&mut encrypter), op, body.as_ref()) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(err);
        }
    }
    Ok(())
}
