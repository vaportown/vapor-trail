// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::fmt;

/// Failures that end a command with exit status 1 and a `trail: ` message.
///
/// The variants follow the Python exception classes Trail 0.1 reported, so the
/// messages for validation failures stay word for word the same.
#[derive(Debug)]
pub enum Error {
    /// A rejected input or state (Python `ValueError`).
    Value(String),
    /// A required field is missing (Python `KeyError`, printed with quotes).
    Key(String),
    /// A value has the wrong type (Python `TypeError`).
    Type(String),
    #[cfg(unix)]
    Sql(rusqlite::Error),
    Io(std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub fn value<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Value(message.into()))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Value(m) | Error::Type(m) => f.write_str(m),
            Error::Key(k) => f.write_str(&crate::py::repr_str(k)),
            #[cfg(unix)]
            Error::Sql(e) => match e {
                rusqlite::Error::SqliteFailure(code, Some(message)) => {
                    let _ = code;
                    f.write_str(message)
                }
                other => write!(f, "{other}"),
            },
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(unix)]
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sql(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Value(e.to_string())
    }
}
