//! In-process boundary for an authorized build 8606 Warden implementation.
//! The provider owns the complete Warden protocol. The transport only frames
//! opaque packets and never interprets a challenge or invents a response.

use std::time::Instant;

use benilla_srp::SESSION_KEY_LENGTH;

/// Local measurement of the running macOS image. The transport never
/// serializes this information or substitutes it for a realm response.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TbcVerifiedImage {
    pub cdhash: [u8; 20],
    pub build_pinned: bool,
}

/// No challenge, session secrets or peer-controlled input reach this callback.
pub type TbcImageCheck =
    std::sync::Arc<dyn Fn() -> Result<TbcVerifiedImage, TbcIntegrityFailed> + Send + Sync>;

#[derive(Debug)]
pub struct TbcIntegrityFailed;

impl std::fmt::Display for TbcIntegrityFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("8606 client image failed local integrity verification")
    }
}

impl std::error::Error for TbcIntegrityFailed {}

/// A trusted backend linked into the application by the developer. Create a
/// fresh session per world connection, including reconnects. Never log, cache
/// or forward the borrowed key. Do not load code supplied by a realm.
pub trait TbcWardenProvider: Send + Sync {
    fn open(
        &self,
        session_key: &[u8; SESSION_KEY_LENGTH],
    ) -> Result<Box<dyn TbcWardenSession>, TbcWardenRefused>;
}

/// A single connection's verifier. Return the ordered, opaque response bodies
/// ready to send. An empty batch means no output yet. An initialization or
/// validation failure must return an error. Callbacks must not block the network
/// thread. Cancel any outstanding work when this session is dropped.
pub trait TbcWardenSession: Send + Sync {
    /// Called once before the first receive when a local check is installed.
    /// This callback cannot return packets or approve a challenge.
    fn on_verified_image(&mut self, _image: TbcVerifiedImage) -> Result<(), TbcWardenRefused> {
        Ok(())
    }

    fn receive(&mut self, packet: &[u8]) -> Result<Vec<Vec<u8>>, TbcWardenRefused>;

    /// Optional monotonic deadline for deferred work. Sampled after each
    /// successful receive or timer callback. A new deadline replaces the old one.
    fn next_wakeup(&self) -> Option<Instant> {
        None
    }

    /// Called on the same reader thread even if the realm sends no more data.
    /// Disarm the timer or move it into the future before returning.
    fn on_timer(&mut self) -> Result<Vec<Vec<u8>>, TbcWardenRefused> {
        Err(TbcWardenRefused)
    }
}

/// Backend failures intentionally carry no keys, check contents or SDK diagnostics.
#[derive(Debug)]
pub struct TbcWardenRefused;

impl std::fmt::Display for TbcWardenRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the 8606 Warden provider could not complete verification")
    }
}

impl std::error::Error for TbcWardenRefused {}

/// The realm requires Warden, but this build has no authorized provider installed.
#[derive(Debug)]
pub struct TbcWardenRequired;

impl std::fmt::Display for TbcWardenRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the realm requires a Warden provider for this 8606 client")
    }
}

impl std::error::Error for TbcWardenRequired {}
