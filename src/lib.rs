#![forbid(unsafe_code)]

pub mod audit;
pub mod bitstream;
pub mod channel;
pub mod cli;
pub mod encoder;
pub mod handoff;
pub mod index;
pub mod recovery;
pub mod window;

pub use handoff::{
    fetch_prefix, fetch_prefix_inventory, handoff_archive, inventory_of, recover, seal_prefix,
};
pub use index::{
    scan_inventory, scan_prefix, PrefixInventory, PrefixIssue, PrefixReport, VerifiedBlock,
};

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Usage(String),
    Invalid(String),
    Format(String),
    Limit(String),
    Conflict(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn format(message: impl Into<String>) -> Self {
        Self::Format(message.into())
    }

    pub fn limit(message: impl Into<String>) -> Self {
        Self::Limit(message.into())
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Usage(_) => "usage",
            Self::Invalid(_) => "invalid",
            Self::Format(_) => "format",
            Self::Limit(_) => "limit",
            Self::Conflict(_) => "conflict",
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) | Self::Invalid(_) => 2,
            Self::Io(_) => 3,
            Self::Format(_) => 4,
            Self::Limit(_) => 5,
            Self::Conflict(_) => 6,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Io(error) => return write!(formatter, "io: {error}"),
            Self::Usage(message)
            | Self::Invalid(message)
            | Self::Format(message)
            | Self::Limit(message)
            | Self::Conflict(message) => message,
        };
        write!(formatter, "{}: {}", self.code(), message)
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
