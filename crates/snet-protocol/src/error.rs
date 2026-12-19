use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    DatagramTooShort {
        actual: usize,
        minimum: usize,
    },
    LengthOverflow,
    LengthMismatch {
        declared_payload: usize,
        actual: usize,
    },
    UnsupportedVersion {
        actual: u8,
        minimum: u8,
    },
    ProjectIdMismatch {
        expected: u64,
        actual: u64,
    },
    SpecialProjectMarkerRejected,
    CrcMismatch {
        expected: u32,
        actual: u32,
    },
    NotRdbType(u8),
    UnsupportedRdbSubtype(u8),
    RdbPayloadLength {
        subtype: u8,
        expected: usize,
        actual: usize,
    },
    BlackBoxRequired,
    BlackBox(String),
    Io(std::io::Error),
    InvalidArgument(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DatagramTooShort { actual, minimum } => {
                write!(
                    f,
                    "SNet datagram too short: {actual} bytes, need at least {minimum}"
                )
            }
            Self::LengthOverflow => write!(f, "SNet payload length overflows this platform"),
            Self::LengthMismatch {
                declared_payload,
                actual,
            } => write!(
                f,
                "SNet length mismatch: header declares {declared_payload} payload bytes, datagram is {actual} bytes"
            ),
            Self::UnsupportedVersion { actual, minimum } => {
                write!(f, "unsupported SNet version {actual}; minimum is {minimum}")
            }
            Self::ProjectIdMismatch { expected, actual } => write!(
                f,
                "project ID mismatch: expected 0x{expected:016X}, got 0x{actual:016X}"
            ),
            Self::SpecialProjectMarkerRejected => {
                write!(f, "the UWin/Tech special project marker is not allowed")
            }
            Self::CrcMismatch { expected, actual } => write!(
                f,
                "CRC32 mismatch: datagram contains 0x{expected:08X}, calculated 0x{actual:08X}"
            ),
            Self::NotRdbType(actual) => {
                write!(f, "SNet type {actual} is not the RDB type (2)")
            }
            Self::UnsupportedRdbSubtype(subtype) => {
                write!(f, "RDB subtype {subtype} is not implemented")
            }
            Self::RdbPayloadLength {
                subtype,
                expected,
                actual,
            } => write!(
                f,
                "RDB subtype {subtype} needs {expected} payload bytes, got {actual}"
            ),
            Self::BlackBoxRequired => write!(
                f,
                "the SNet payload is BlackBox-wrapped and no decoder was provided"
            ),
            Self::BlackBox(message) => write!(f, "BlackBox error: {message}"),
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::InvalidArgument(message) => write!(f, "invalid argument: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}
