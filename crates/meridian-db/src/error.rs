//! Database error definitions for `meridian-db`.

use meridian_core::{PresetError, VaultError};
use thiserror::Error;

/// Database connection, migration, and repository error type.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("database pool/query error: {0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("database migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Vault(#[from] VaultError),

    #[error("{0}")]
    Preset(#[from] PresetError),

    #[error("{0}")]
    Core(String),
}
