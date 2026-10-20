use thiserror::Error;

use crate::config::ConfigError;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("application bootstrap failed: {0}")]
    Bootstrap(String),
    #[error("{0}")]
    Usage(String),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    GPIO(#[from] crate::gpio::GPIOError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
