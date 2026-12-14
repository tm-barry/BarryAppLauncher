//! The error type shared code returns. The GUI shows the message; the CLI prints it to stderr
//! (this replaces Qt's global `ErrorManager`).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// `"<message>: <io error>"`.
    pub fn io(message: impl fmt::Display, err: std::io::Error) -> Self {
        Self(format!("{message}: {err}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}
