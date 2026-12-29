//! The crate's parse error type.

/// M2 parse error.
#[derive(Debug)]
pub enum Error {
    NotMd20,
    UnsupportedVersion(u32),
    UnsupportedTbcVersion(u32),
    InvalidView,
    UnsupportedInterpolation(u16),
    MismatchedTrackLengths,
    Truncated,
    /// A skin profile without its `SKIN` magic.
    NotSkin,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotMd20 => write!(f, "not an MD20 model"),
            Error::UnsupportedVersion(v) => {
                write!(f, "unsupported M2 version {v} (expected 264)")
            }
            Error::UnsupportedTbcVersion(actual) => {
                write!(f, "unsupported M2 version {actual} (expected 260–263)")
            }
            Error::InvalidView => write!(f, "invalid M2 embedded view"),
            Error::UnsupportedInterpolation(v) => write!(f, "unsupported M2 interpolation {v}"),
            Error::MismatchedTrackLengths => {
                write!(f, "M2 track timestamps and keys differ in length")
            }
            Error::Truncated => write!(f, "truncated M2"),
            Error::NotSkin => write!(f, "not a SKIN profile"),
        }
    }
}
impl std::error::Error for Error {}
pub(crate) type Result<T> = std::result::Result<T, Error>;
