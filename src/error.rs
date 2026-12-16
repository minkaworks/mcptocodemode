use std::fmt;

/// What kind of failure an [`Error`] is. Most callers only need the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Other,
    /// A remote server needs `mcptocodemode login` and nobody is there to do it.
    NeedsLogin,
    /// The configured server is mcptocodemode itself.
    SelfReference,
    /// The server answered 401 and the sign-in moved to the browser (login only).
    Unauthorized,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub message: String,
    pub kind: Kind,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Error { message: message.into(), kind: Kind::Other }
    }
    pub fn needs_login(server: &str) -> Self {
        Error { message: format!("{server} needs you to sign in. Run: mcptocodemode login {server}"), kind: Kind::NeedsLogin }
    }
    pub fn with_kind(message: impl Into<String>, kind: Kind) -> Self {
        Error { message: message.into(), kind }
    }
    /// Same kind, new message.
    pub fn wrap(&self, message: impl Into<String>) -> Self {
        Error { message: message.into(), kind: self.kind }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(value: String) -> Self {
        Error::new(value)
    }
}

impl From<&str> for Error {
    fn from(value: &str) -> Self {
        Error::new(value)
    }
}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Error::new(value.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
