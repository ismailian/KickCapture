pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot make clips: {0}")]
    Recording(String),

    #[error("unsupported recording: {0}")]
    Unsupported(String),

    #[error("audio decoding failed: {0}")]
    Audio(String),

    #[error("I/O error while {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io { context: context.into(), source }
    }
}

impl From<kickcapture_core::Error> for Error {
    fn from(e: kickcapture_core::Error) -> Self {
        match e {
            kickcapture_core::Error::Io { context, source } => Self::Io { context, source },
            other => Self::Recording(other.to_string()),
        }
    }
}
