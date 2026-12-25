use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid data: {0}")]
    Invalid(String),
    #[error("certificate: {0}")]
    Certificate(String),
    #[error("crypto: {0}")]
    Crypto(#[from] openssl::error::ErrorStack),
    #[error("transport: {0}")]
    Transport(String),
    #[error("cannot parse response: {0}")]
    Response(String),
    #[error("config: {0}")]
    Config(String),
    #[error("spool: {0}")]
    Spool(#[from] crate::spool::OpenError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
