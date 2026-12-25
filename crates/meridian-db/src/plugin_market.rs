//! Plugin repositories (the market), package provenance, and library covers.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// A plugin repository row in `plugin_repositories`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PluginRepositoryRecord {
    pub id: Uuid,
    pub name: String,
    pub index_url: String,
    pub is_official: bool,
    pub enabled: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_synced_at: Option<OffsetDateTime>,
    pub index_json: Option<Value>,
    pub last_error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A library as the `host-library` plugin imports see it.
#[derive(Debug, Clone, FromRow)]
pub struct LibrarySummary {
    pub id: Uuid,
    pub name: String,
    pub media_kind: String,
    pub item_count: i64,
    pub cover_sha256: Option<String>,
}

/// Artwork of a title; paths are image-cache SHA-256 digests.
#[derive(Debug, Clone, FromRow)]
pub struct LibraryArtworkRow {
    pub id: Uuid,
    pub title: String,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
}

pub struct PluginMarketRepo;

/// `$head` / `$tail` wrap the repository column list.
macro_rules! repo_sql {
    ($head:literal, $tail:literal) => {
        concat!(
            $head,
            " id, name, index_url, is_official, enabled, last_synced_at, index_json, last_error, created_at ",
            $tail
        )
    };
}

impl PluginMarketRepo {
    pub async fn list_repositories(pool: &PgPool) -> Result<Vec<PluginRepositoryRecord>, DbError> {
        Ok(sqlx::query_as::<_, PluginRepositoryRecord>(repo_sql!(
            "SELECT",
            "FROM plugin_repositories ORDER BY is_official DESC, created_at ASC"
        ))
        .fetch_all(pool)
        .await?)
    }

    pub async fn get_repository(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<PluginRepositoryRecord>, DbError> {
        Ok(sqlx::query_as::<_, PluginRepositoryRecord>(repo_sql!(
            "SELECT",
            "FROM plugin_repositories WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?)
    }

    /// Adds a repository; `None` when the index URL is already registered.
    pub async fn add_repository(
        pool: &PgPool,
        name: &str,
        index_url: &str,
    ) -> Result<Option<PluginRepositoryRecord>, DbError> {
        Ok(sqlx::query_as::<_, PluginRepositoryRecord>(repo_sql!(
            "INSERT INTO plugin_repositories (id, name, index_url) VALUES ($1, $2, $3) \
             ON CONFLICT (index_url) DO NOTHING RETURNING",
            ""
        ))
        .bind(Uuid::now_v7())
        .bind(name)
        .bind(index_url)
        .fetch_optional(pool)
        .await?)
    }

    /// Removes a non-official repository; installed packages stay.
    pub async fn delete_repository(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM plugin_repositories WHERE id = $1 AND NOT is_official")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn save_sync(
        pool: &PgPool,
        id: Uuid,
        name: &str,
        index_json: &Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE plugin_repositories \
             SET name = $2, index_json = $3, last_error = NULL, last_synced_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(index_json)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn save_sync_error(pool: &PgPool, id: Uuid, error: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE plugin_repositories SET last_error = $2 WHERE id = $1")
            .bind(id)
            .bind(error)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn set_package_repository(
        pool: &PgPool,
        package_id: Uuid,
        repository_id: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE plugin_packages SET repository_id = $2 WHERE id = $1")
            .bind(package_id)
            .bind(repository_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Moves every instance of `from` to `to` (an upgrade keeps settings, secrets and KV).
    pub async fn move_instances(pool: &PgPool, from: Uuid, to: Uuid) -> Result<u64, DbError> {
        let done = sqlx::query(
            "UPDATE plugin_instances SET package_id = $2, updated_at = now() WHERE package_id = $1",
        )
        .bind(from)
        .bind(to)
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Instance ids of a package, for removing their secrets before uninstalling.
    pub async fn package_instance_ids(
        pool: &PgPool,
        package_id: Uuid,
    ) -> Result<Vec<Uuid>, DbError> {
        Ok(
            sqlx::query_scalar("SELECT id FROM plugin_instances WHERE package_id = $1")
                .bind(package_id)
                .fetch_all(pool)
                .await?,
        )
    }

    /// Deletes a package and (by cascade) its instances and their KV.
    pub async fn delete_package(pool: &PgPool, package_id: Uuid) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM plugin_packages WHERE id = $1")
            .bind(package_id)
            .execute(pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn library_summaries(pool: &PgPool) -> Result<Vec<LibrarySummary>, DbError> {
        Ok(sqlx::query_as::<_, LibrarySummary>(
            "SELECT l.id, l.name, l.media_kind, \
                    (SELECT count(*) FROM media_items mi WHERE mi.library_id = l.id) AS item_count, \
                    btrim(l.cover_sha256) AS cover_sha256 \
             FROM libraries l ORDER BY l.created_at ASC",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Titles with artwork, most recently added first.
    pub async fn library_artwork(
        pool: &PgPool,
        library_id: Uuid,
        limit: i64,
    ) -> Result<Vec<LibraryArtworkRow>, DbError> {
        Ok(sqlx::query_as::<_, LibraryArtworkRow>(
            "SELECT id, title, release_year, poster_path, backdrop_path FROM media_items \
             WHERE library_id = $1 AND (poster_path IS NOT NULL OR backdrop_path IS NOT NULL) \
             ORDER BY created_at DESC LIMIT $2",
        )
        .bind(library_id)
        .bind(limit)
        .fetch_all(pool)
        .await?)
    }

    pub async fn set_library_cover(
        pool: &PgPool,
        library_id: Uuid,
        sha256_hex: &str,
        mime: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE libraries SET cover_sha256 = $2, cover_mime = $3, cover_updated_at = now() \
             WHERE id = $1",
        )
        .bind(library_id)
        .bind(sha256_hex)
        .bind(mime)
        .execute(pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// `(sha256, mime)` of a library's cover.
    pub async fn library_cover(
        pool: &PgPool,
        library_id: Uuid,
    ) -> Result<Option<(String, String)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT btrim(cover_sha256), cover_mime FROM libraries \
             WHERE id = $1 AND cover_sha256 IS NOT NULL AND cover_mime IS NOT NULL",
        )
        .bind(library_id)
        .fetch_optional(pool)
        .await?)
    }
}
