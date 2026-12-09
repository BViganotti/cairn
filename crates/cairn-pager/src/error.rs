//! Storage errors. I/O errors are converted to strings so the error type stays
//! cheap to clone and comparable in tests.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Io(String),
    Corrupt(String),
    NotFound(String),
    Full(String),
    Invalid(String),
    Limit(String),
}

impl Error {
    pub fn corrupt(msg: impl Into<String>) -> Self {
        Error::Corrupt(msg.into())
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
    pub fn limit(msg: impl Into<String>) -> Self {
        Error::Limit(msg.into())
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Error::NotFound(msg.into())
    }
    pub fn full(msg: impl Into<String>) -> Self {
        Error::Full(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(m) => write!(f, "io error: {m}"),
            Error::Corrupt(m) => write!(f, "corrupt data: {m}"),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::Full(m) => write!(f, "no space: {m}"),
            Error::Invalid(m) => write!(f, "invalid: {m}"),
            Error::Limit(m) => write!(f, "limit exceeded: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
