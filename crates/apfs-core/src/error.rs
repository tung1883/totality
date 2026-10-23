use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Corrupt or unexpected on-disk data, or a misuse of the API.
    Apfs(String),
    /// The volume uses a feature the native writer deliberately refuses.
    Unsupported(String),
    Io(std::io::Error),
    /// The user cancelled before anything was committed.
    Cancelled,
    NoSpace(String),
    /// Data read back from the disk did not match its source.
    VerifyFailed(String),
    /// Raw disk access needs an elevated process.
    NeedsAdmin(String),
    /// Windows (or another program) holds the disk.
    DiskBusy(String),
    /// A write was attempted on a read-only connection.
    ReadOnly,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn apfs(msg: impl Into<String>) -> Self {
        Error::Apfs(msg.into())
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Error::Unsupported(msg.into())
    }
    /// Stable machine-readable kind for the UI boundary.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Apfs(_) => "Apfs",
            Error::Unsupported(_) => "Unsupported",
            Error::Io(_) => "Io",
            Error::Cancelled => "Cancelled",
            Error::NoSpace(_) => "NoSpace",
            Error::VerifyFailed(_) => "VerifyFailed",
            Error::NeedsAdmin(_) => "NeedsAdmin",
            Error::DiskBusy(_) => "DiskBusy",
            Error::ReadOnly => "ReadOnly",
        }
    }
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Error::Unsupported(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Apfs(m)
            | Error::Unsupported(m)
            | Error::NoSpace(m)
            | Error::VerifyFailed(m)
            | Error::NeedsAdmin(m)
            | Error::DiskBusy(m) => f.write_str(m),
            Error::ReadOnly => f.write_str("Mac disks are connected read-only. Switch to Read / write first."),
            Error::Cancelled => f.write_str("cancelled"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
