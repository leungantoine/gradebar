use std::{fmt, io};

#[derive(Debug)]
pub enum Error {
    Message(String),
    Busy,
    Rejected,
    PeriodUnavailable,
    Browser(String),
    MethodUnavailable,
    PortalOnly,
    Io(io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) | Self::Browser(message) => f.write_str(message),
            Self::Busy => f.write_str("Gradebar is already updating."),
            Self::Rejected => f.write_str("StudentVUE rejected the sign-in. Verify your credentials in the district portal, then sign in again."),
            Self::PeriodUnavailable => f.write_str("StudentVUE did not provide that grading period. Refresh Current to reload the list."),
            Self::MethodUnavailable | Self::PortalOnly => f.write_str("StudentVUE stopped accepting the gradebook requests."),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub fn message(text: impl Into<String>) -> Error {
    Error::Message(text.into())
}
