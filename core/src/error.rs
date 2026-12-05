use thiserror::Error;

/// Every failure the core can report. The message is what the user sees.
#[derive(Debug, Error)]
pub enum Error {
    /// Malformed or unsupported cluster file.
    #[error("{0}")]
    Phyre(String),
    /// A texture could not be read, converted or replaced.
    #[error("{0}")]
    Texture(String),
    /// The game database could not be opened or rebuilt.
    #[error("{0}")]
    Database(String),
    /// Any other invalid value or request.
    #[error("{0}")]
    Value(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("image: {0}")]
    Image(#[from] image::ImageError),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn phyre<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Phyre(msg.into()))
}

pub(crate) fn value<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Value(msg.into()))
}
