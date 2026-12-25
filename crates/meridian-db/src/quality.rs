//! FR-03 / FR-04 version quality: washing stock recompute, acquisition
//! precheck lookups and the duplicate cleanup plan inputs.

use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;
use crate::media::MediaItemRecord;

/// A current file with what is needed to score it again under the active washing preset.
#[derive(Debug, Clone, FromRow)]
pub struct RescoreFileRow {
    pub id: Uuid,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub spec_tags: Value,
    pub local_or_strm_path: String,
    /// Release name the file was ingested under (from its organize log), when known.
    pub source_name: Option<String>,
}

/// Identity of a library work, used to match a release name without calling `TMDb`.
#[derive(Debug, Clone, FromRow)]
pub struct ItemIdentityRow {
    pub id: Uuid,
    pub media_kind: String,
    pub media_source: String,
    pub media_external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub imdb_id: Option<String>,
    pub bangumi_id: Option<String>,
}

impl From<&MediaItemRecord> for ItemIdentityRow {
    fn from(item: &MediaItemRecord) -> Self {
        Self {
            id: item.id,
            media_kind: item.media_kind.clone(),
            media_source: item.media_source.clone(),
            media_external_id: item.media_external_id.clone(),
            title: item.title.clone(),
            original_title: item.original_title.clone(),
            release_year: item.release_year,
            imdb_id: item.imdb_id.clone(),
            bangumi_id: item.bangumi_id.clone(),
        }
    }
}

/// One current file of a work with its slot.
#[derive(Debug, Clone, FromRow)]
pub struct SlotFileRow {
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub local_or_strm_path: String,
    pub created_at: OffsetDateTime,
}

/// A file sharing its slot with at least one other file (current or superseded).
#[derive(Debug, Clone, FromRow)]
pub struct DedupFileRow {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub version_slot: String,
    pub title: String,
    pub release_year: Option<i16>,
    pub media_kind: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub local_or_strm_path: String,
    pub size_bytes: i64,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub is_current: bool,
    pub created_at: OffsetDateTime,
    pub account_id: Option<Uuid>,
    pub remote_id: Option<String>,
}

/// Where a current file physically lives, to keep cleanup off anything still in use.
#[derive(Debug, Clone, FromRow)]
pub struct FileBodyRow {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub version_slot: String,
    pub title: String,
    pub release_year: Option<i16>,
    pub media_kind: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub local_or_strm_path: String,
    pub size_bytes: i64,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub account_id: Option<Uuid>,
    pub remote_id: Option<String>,
}

/// Physical location of a current file: its 115 node and its local paths.
#[derive(Debug, Clone, FromRow)]
pub struct CurrentBodyRow {
    pub id: Uuid,
    pub account_id: Option<Uuid>,
    pub remote_id: Option<String>,
    pub local_or_strm_path: String,
    /// Source path of the indexed log that owns the file, when there is one.
    pub source_path: Option<String>,
}

/// Version quality queries.
pub struct QualityRepo;

impl QualityRepo {
    /// Lists every current file with its stored spec tags and original release name.
    pub async fn list_rescore_files(pool: &PgPool) -> Result<Vec<RescoreFileRow>, DbError> {
        let rows = sqlx::query_as::<_, RescoreFileRow>(
            r"
            SELECT mf.id, mf.washing_score, mf.manual_locked, mf.spec_tags, mf.local_or_strm_path,
                   (SELECT ol.parse_snapshot->'input'->>'file_name'
                      FROM organize_logs ol
                     WHERE ol.media_file_id = mf.id AND ol.status = 'indexed'
                     ORDER BY ol.created_at DESC
                     LIMIT 1) AS source_name
            FROM media_files mf
            WHERE mf.is_current = TRUE
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Writes recomputed washing scores; returns how many rows actually changed.
    pub async fn update_washing_scores(
        pool: &PgPool,
        ids: &[Uuid],
        scores: &[i32],
    ) -> Result<u64, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let done = sqlx::query(
            r"
            UPDATE media_files mf
            SET washing_score = u.score, updated_at = now()
            FROM UNNEST($1::uuid[], $2::int[]) AS u(id, score)
            WHERE mf.id = u.id AND mf.washing_score <> u.score
            ",
        )
        .bind(ids)
        .bind(scores)
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Counts current, unlocked files scoring below `stop_score`.
    pub async fn count_washing_pending(pool: &PgPool, stop_score: i32) -> Result<i64, DbError> {
        let count: i64 = sqlx::query_scalar(
            r"
            SELECT count(*) FROM media_files
            WHERE is_current = TRUE AND manual_locked = FALSE AND washing_score < $1
            ",
        )
        .bind(stop_score)
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Locks or unlocks a file against washing replacement; returns `false` when it does not exist.
    pub async fn set_file_locked(pool: &PgPool, id: Uuid, locked: bool) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE media_files SET manual_locked = $2, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(locked)
        .execute(pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Lists every library work's identity fields.
    pub async fn list_item_identities(pool: &PgPool) -> Result<Vec<ItemIdentityRow>, DbError> {
        let rows = sqlx::query_as::<_, ItemIdentityRow>(
            r"
            SELECT id, media_kind, media_source, media_external_id, title, original_title,
                   release_year, imdb_id, bangumi_id
            FROM media_items
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists the current files of one work with their season / episode numbers.
    pub async fn list_current_slot_files(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<SlotFileRow>, DbError> {
        let rows = sqlx::query_as::<_, SlotFileRow>(
            r"
            SELECT me.season_number, me.episode_number, mf.washing_score, mf.manual_locked,
                   mf.local_or_strm_path, mf.created_at
            FROM media_files mf
            LEFT JOIN media_episodes me ON me.id = mf.episode_id
            WHERE mf.media_item_id = $1 AND mf.is_current = TRUE
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists `(season_number, episode_count)` of one work's seasons.
    pub async fn list_season_episode_counts(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<(i32, i32)>, DbError> {
        let rows = sqlx::query_as::<_, (i32, i32)>(
            "SELECT season_number, episode_count FROM media_seasons WHERE media_item_id = $1",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists files whose `(work, episode, version slot)` holds more than one file.
    pub async fn list_crowded_slot_files(pool: &PgPool) -> Result<Vec<DedupFileRow>, DbError> {
        let rows = sqlx::query_as::<_, DedupFileRow>(
            r"
            SELECT f.id, f.media_item_id, f.episode_id, f.version_slot, mi.title, mi.release_year,
                   mi.media_kind, me.season_number, me.episode_number, f.local_or_strm_path,
                   f.size_bytes, f.washing_score, f.manual_locked, f.is_current, f.created_at,
                   sn.account_id, sn.remote_id
            FROM (
                SELECT mf.*,
                       count(*) OVER (PARTITION BY mf.media_item_id, mf.episode_id, mf.version_slot)
                           AS slot_files
                FROM media_files mf
            ) f
            JOIN media_items mi ON mi.id = f.media_item_id
            LEFT JOIN media_episodes me ON me.id = f.episode_id
            LEFT JOIN storage_nodes sn ON sn.id = f.storage_node_id
            WHERE f.slot_files > 1
            ORDER BY mi.title, me.season_number, me.episode_number, f.created_at
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Loads the files with the given ids, with their work, slot and storage location.
    pub async fn list_file_bodies(
        pool: &PgPool,
        ids: &[Uuid],
    ) -> Result<Vec<FileBodyRow>, DbError> {
        let rows = sqlx::query_as::<_, FileBodyRow>(
            r"
            SELECT mf.id, mf.media_item_id, mf.episode_id, mf.version_slot, mi.title,
                   mi.release_year, mi.media_kind, me.season_number, me.episode_number,
                   mf.local_or_strm_path, mf.size_bytes, mf.washing_score, mf.manual_locked,
                   sn.account_id, sn.remote_id
            FROM media_files mf
            JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN media_episodes me ON me.id = mf.episode_id
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            WHERE mf.id = ANY($1)
            ",
        )
        .bind(ids)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists where every current file lives: `(file_id, account_id, remote_id, path)`.
    pub async fn list_current_bodies(pool: &PgPool) -> Result<Vec<CurrentBodyRow>, DbError> {
        let rows = sqlx::query_as::<_, CurrentBodyRow>(
            r"
            SELECT mf.id, sn.account_id, sn.remote_id, mf.local_or_strm_path,
                   (SELECT ol.source_path
                      FROM organize_logs ol
                     WHERE ol.media_file_id = mf.id AND ol.status = 'indexed'
                     ORDER BY ol.created_at DESC
                     LIMIT 1) AS source_path
            FROM media_files mf
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            WHERE mf.is_current = TRUE
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }
}
