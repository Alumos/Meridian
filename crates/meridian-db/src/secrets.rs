//! Typed `PostgreSQL` repository for `secret_vault` (AES-256-GCM encrypted credentials).

use meridian_core::{EncryptedSecret, SecretPlaintext, SecretScope, SecretVault, VaultError};
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Non-sensitive metadata projection of a `secret_vault` record (never includes ciphertext/plaintext).
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SecretMetadata {
    pub id: Uuid,
    pub owner_scope: String,
    pub purpose: String,
    pub key_version: i16,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(FromRow)]
struct RawSecretRow {
    id: Uuid,
    owner_scope: String,
    purpose: String,
    key_version: i16,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl RawSecretRow {
    fn decrypt(self, vault: &SecretVault) -> Result<(SecretMetadata, SecretPlaintext), DbError> {
        let nonce: [u8; 12] = self
            .nonce
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::InvalidNonceLength(self.nonce.len()))?;
        let owner_scope = self.owner_scope.parse::<SecretScope>()?;
        let record = EncryptedSecret {
            secret_id: self.id,
            owner_scope,
            purpose: self.purpose.clone(),
            key_version: self.key_version,
            nonce,
            ciphertext: self.ciphertext,
        };
        let plain = vault.decrypt(&record)?;
        let meta = SecretMetadata {
            id: self.id,
            owner_scope: self.owner_scope,
            purpose: self.purpose,
            key_version: self.key_version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        };
        Ok((meta, plain))
    }
}

macro_rules! raw_secret_cols {
    () => {
        "id, owner_scope, purpose, key_version, nonce, ciphertext, created_at, updated_at"
    };
}

/// `PostgreSQL` Secret Vault repository.
pub struct SecretRepo;

impl SecretRepo {
    /// Encrypts `plaintext` with a fresh `Uuid::now_v7()` bound into AEAD AAD and persists it.
    pub async fn store_tx(
        tx: &mut Transaction<'_, Postgres>,
        vault: &SecretVault,
        owner_scope: SecretScope,
        purpose: &str,
        plaintext: &[u8],
    ) -> Result<SecretMetadata, DbError> {
        let secret_id = Uuid::now_v7();
        let encrypted = vault.encrypt(owner_scope, secret_id, purpose, plaintext)?;

        let meta = sqlx::query_as::<_, SecretMetadata>(
            r"
            INSERT INTO secret_vault (id, owner_scope, purpose, key_version, nonce, ciphertext)
            VALUES ($1, $2, $3, $4, $5, $6)
            RETURNING id, owner_scope, purpose, key_version, created_at, updated_at
            ",
        )
        .bind(encrypted.secret_id)
        .bind(encrypted.owner_scope.as_str())
        .bind(&encrypted.purpose)
        .bind(encrypted.key_version)
        .bind(encrypted.nonce.as_slice())
        .bind(&encrypted.ciphertext)
        .fetch_one(&mut **tx)
        .await?;

        Ok(meta)
    }

    /// Rotates one bound secret in place without changing its scope or identity.
    pub async fn update_plaintext(
        pool: &PgPool,
        vault: &SecretVault,
        secret_id: Uuid,
        owner_scope: SecretScope,
        purpose: &str,
        plaintext: &[u8],
    ) -> Result<SecretMetadata, DbError> {
        let encrypted = vault.encrypt(owner_scope, secret_id, purpose, plaintext)?;
        sqlx::query_as::<_, SecretMetadata>(
            r"
            UPDATE secret_vault
            SET key_version = $2, nonce = $3, ciphertext = $4, updated_at = now()
            WHERE id = $1 AND owner_scope = $5 AND purpose = $6
            RETURNING id, owner_scope, purpose, key_version, created_at, updated_at
            ",
        )
        .bind(secret_id)
        .bind(encrypted.key_version)
        .bind(encrypted.nonce.as_slice())
        .bind(encrypted.ciphertext)
        .bind(owner_scope.as_str())
        .bind(purpose)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound("未找到需要轮换的凭据".to_owned()))
    }

    /// Loads and decrypts a secret by `secret_id`, verifying AAD authenticity and
    /// returning both its stored `purpose` tag and plaintext buffer.
    pub async fn get_decrypted_with_purpose(
        pool: &PgPool,
        vault: &SecretVault,
        secret_id: Uuid,
    ) -> Result<(String, SecretPlaintext), DbError> {
        let row = sqlx::query_as::<_, RawSecretRow>(concat!(
            "SELECT ",
            raw_secret_cols!(),
            " FROM secret_vault WHERE id = $1"
        ))
        .bind(secret_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("未找到加密凭据 {secret_id}")))?;

        let (meta, plain) = row.decrypt(vault)?;
        Ok((meta.purpose, plain))
    }

    /// Lists redacted secret metadata entries without touching ciphertexts or plaintexts.
    pub async fn list_metadata(pool: &PgPool) -> Result<Vec<SecretMetadata>, DbError> {
        let rows = sqlx::query_as::<_, SecretMetadata>(
            r"
            SELECT id, owner_scope, purpose, key_version, created_at, updated_at
            FROM secret_vault
            ORDER BY created_at DESC
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Counts stored secrets and how many of them the current master key cannot decrypt.
    pub async fn count_undecryptable(
        pool: &PgPool,
        vault: &SecretVault,
    ) -> Result<(usize, usize), DbError> {
        let rows = sqlx::query_as::<_, RawSecretRow>(concat!(
            "SELECT ",
            raw_secret_cols!(),
            " FROM secret_vault"
        ))
        .fetch_all(pool)
        .await?;
        let total = rows.len();
        let failed = rows
            .into_iter()
            .filter_map(|row| row.decrypt(vault).err())
            .count();
        Ok((total, failed))
    }

    /// Checks whether at least one secret exists for `(owner_scope, purpose)`.
    pub async fn has_scoped_secret(
        pool: &PgPool,
        owner_scope: SecretScope,
        purpose: &str,
    ) -> Result<bool, DbError> {
        let exists = sqlx::query_scalar::<_, bool>(
            r"
            SELECT EXISTS(
                SELECT 1 FROM secret_vault
                WHERE owner_scope = $1 AND purpose = $2
            )
            ",
        )
        .bind(owner_scope.as_str())
        .bind(purpose)
        .fetch_one(pool)
        .await?;
        Ok(exists)
    }

    /// Loads and decrypts the newest secret matching `(owner_scope, purpose)`.
    pub async fn get_latest_by_scope_and_purpose(
        pool: &PgPool,
        vault: &SecretVault,
        owner_scope: SecretScope,
        purpose: &str,
    ) -> Result<Option<(SecretMetadata, SecretPlaintext)>, DbError> {
        let row = sqlx::query_as::<_, RawSecretRow>(concat!(
            "SELECT ",
            raw_secret_cols!(),
            " FROM secret_vault WHERE owner_scope = $1 AND purpose = $2 \
             ORDER BY updated_at DESC, created_at DESC LIMIT 1"
        ))
        .bind(owner_scope.as_str())
        .bind(purpose)
        .fetch_optional(pool)
        .await?;

        row.map(|r| r.decrypt(vault)).transpose()
    }

    /// Atomically replaces any existing secret for `(owner_scope, purpose)` with a new encrypted value.
    pub async fn upsert_scoped_secret(
        pool: &PgPool,
        vault: &SecretVault,
        owner_scope: SecretScope,
        purpose: &str,
        plaintext: &[u8],
    ) -> Result<SecretMetadata, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM secret_vault WHERE owner_scope = $1 AND purpose = $2")
            .bind(owner_scope.as_str())
            .bind(purpose)
            .execute(&mut *tx)
            .await?;
        let meta = Self::store_tx(&mut tx, vault, owner_scope, purpose, plaintext).await?;
        tx.commit().await?;
        Ok(meta)
    }

    /// Removes all secrets matching `(owner_scope, purpose)`.
    pub async fn delete_scoped_secret(
        pool: &PgPool,
        owner_scope: SecretScope,
        purpose: &str,
    ) -> Result<u64, DbError> {
        let res = sqlx::query("DELETE FROM secret_vault WHERE owner_scope = $1 AND purpose = $2")
            .bind(owner_scope.as_str())
            .bind(purpose)
            .execute(pool)
            .await?;
        Ok(res.rows_affected())
    }

    /// Purposes of all secrets in `owner_scope` starting with `prefix` (no plaintext).
    pub async fn list_purposes_with_prefix(
        pool: &PgPool,
        owner_scope: SecretScope,
        prefix: &str,
    ) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT purpose FROM secret_vault WHERE owner_scope = $1 AND starts_with(purpose, $2)",
        )
        .bind(owner_scope.as_str())
        .bind(prefix)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Removes all secrets in `owner_scope` whose purpose starts with `prefix`.
    pub async fn delete_with_prefix(
        pool: &PgPool,
        owner_scope: SecretScope,
        prefix: &str,
    ) -> Result<u64, DbError> {
        let res = sqlx::query(
            "DELETE FROM secret_vault WHERE owner_scope = $1 AND starts_with(purpose, $2)",
        )
        .bind(owner_scope.as_str())
        .bind(prefix)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }
}
