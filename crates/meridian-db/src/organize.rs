//! Typed `PostgreSQL` repositories for `custom_recognition_rules` and `organize_logs`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Custom filename recognition rule stored in `custom_recognition_rules`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct RecognitionRuleRecord {
    pub id: Uuid,
    pub name: String,
    pub rule_stage: String,
    pub pattern: String,
    pub replacement: Option<String>,
    pub episode_offset: Option<i32>,
    pub season_scope: Option<i32>,
    pub uses_lookaround: bool,
    pub priority: i32,
    pub enabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Parameters for creating a custom recognition rule.
#[derive(Debug, Clone)]
pub struct NewRecognitionRuleParams<'a> {
    pub name: &'a str,
    pub rule_stage: &'a str,
    pub pattern: &'a str,
    pub replacement: Option<&'a str>,
    pub episode_offset: Option<i32>,
    pub season_scope: Option<i32>,
    pub uses_lookaround: bool,
    pub priority: i32,
    pub enabled: bool,
}

/// Parameters for updating a custom recognition rule.
#[derive(Debug, Clone)]
pub struct UpdateRecognitionRuleParams<'a> {
    pub name: Option<&'a str>,
    pub rule_stage: Option<&'a str>,
    pub pattern: Option<&'a str>,
    pub replacement: Option<Option<&'a str>>,
    pub episode_offset: Option<Option<i32>>,
    pub season_scope: Option<Option<i32>>,
    pub uses_lookaround: Option<bool>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
}

/// Organize logs of one work, for the grouped log view. Logs bound to no work are grouped by
/// the title parsed from their file names, so every episode of an unrecognized series lands
/// in one group; logs without even a parsed title stand alone.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct OrganizeLogGroup {
    /// See [`group_key!`]; pass it to [`OrganizeRepo::list_for_group`].
    pub key: Uuid,
    pub last_at: OffsetDateTime,
    pub files: i64,
    /// Every log in the group that passes the filters, for selecting the whole group.
    pub log_ids: Vec<Uuid>,
    /// The work's title, or the parsed title for logs bound to no work.
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub media_kind: Option<String>,
    pub poster_path: Option<String>,
    /// `{ status: count }`.
    pub status_counts: Option<Value>,
    /// `[[season, count], …]`, season `null` for files without one.
    pub seasons: Option<Value>,
    /// The only log of a single-file group.
    pub log: Option<sqlx::types::Json<OrganizeLogRecord>>,
}

/// Group of an `organize_logs` row: its work, else its parsed title, else the log itself.
macro_rules! group_key {
    () => {
        "COALESCE(media_item_id,
                  md5('title:' || lower(NULLIF(btrim(parse_snapshot->'parsed'->>'title'), '')))::uuid,
                  id)"
    };
}

/// Organize history entry stored in `organize_logs`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct OrganizeLogRecord {
    pub id: Uuid,
    pub source_path: String,
    pub target_path: Option<String>,
    pub media_item_id: Option<Uuid>,
    pub media_file_id: Option<Uuid>,
    pub status: String,
    pub error_message: Option<String>,
    pub parse_snapshot: Value,
    pub workflow_run_id: Option<Uuid>,
    pub source_parent_cid: Option<String>,
    pub source_remote_id: Option<String>,
    pub target_parent_cid: Option<String>,
    pub target_remote_id: Option<String>,
    pub action_taken: Option<String>,
    pub rollback_payload: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// The record that put a library file in place.
#[derive(Debug, Clone, FromRow)]
pub struct FileOwnerRow {
    pub media_file_id: Uuid,
    pub log_id: Uuid,
    pub source_path: String,
}

/// A source file skipped at ingest, with what the cleanup plan shows about it.
#[derive(Debug, Clone, FromRow)]
pub struct SkippedSourceRow {
    pub id: Uuid,
    pub media_file_id: Uuid,
    pub source_path: String,
    pub source_remote_id: Option<String>,
    pub account_id: Option<String>,
    pub washing_score: Option<Value>,
    pub size_bytes: Option<Value>,
}

/// Parameters for creating an `organize_logs` entry.
#[derive(Debug, Clone)]
pub struct NewOrganizeLogParams<'a> {
    pub source_path: &'a str,
    pub target_path: Option<&'a str>,
    pub media_item_id: Option<Uuid>,
    pub media_file_id: Option<Uuid>,
    pub status: &'a str,
    pub error_message: Option<&'a str>,
    pub parse_snapshot: &'a Value,
    pub source_parent_cid: Option<&'a str>,
    pub source_remote_id: Option<&'a str>,
    pub target_parent_cid: Option<&'a str>,
    pub target_remote_id: Option<&'a str>,
    pub action_taken: Option<&'a str>,
    pub rollback_payload: &'a Value,
    pub share_storage_node_id: Option<Uuid>,
}

/// Repository for `custom_recognition_rules`.
pub struct RecognitionRuleRepo;

macro_rules! rule_cols {
    () => {
        "id, name, rule_stage, pattern, replacement, episode_offset, \
         season_scope, uses_lookaround, priority, enabled, created_at, updated_at"
    };
}

macro_rules! log_cols {
    () => {
        "id, source_path, target_path, media_item_id, media_file_id, status, \
         error_message, parse_snapshot, workflow_run_id, source_parent_cid, \
         source_remote_id, target_parent_cid, target_remote_id, action_taken, \
         rollback_payload, created_at, updated_at"
    };
}

fn normalize_log_filter<'a>(
    status: Option<&'a str>,
    keyword: Option<&'a str>,
) -> (Option<&'a str>, Option<String>) {
    let clean_status = status.map(str::trim).filter(|s| !s.is_empty());
    let pattern = keyword
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(like_contains);
    (clean_status, pattern)
}

impl RecognitionRuleRepo {
    /// Lists enabled rules sorted by deterministic execution priority (`priority ASC, id ASC`).
    pub async fn list_enabled(pool: &PgPool) -> Result<Vec<RecognitionRuleRecord>, DbError> {
        let rows = sqlx::query_as::<_, RecognitionRuleRecord>(concat!(
            "SELECT ",
            rule_cols!(),
            " FROM custom_recognition_rules WHERE enabled = TRUE ORDER BY priority ASC, id ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists all rules (enabled and disabled) for management UI.
    pub async fn list_all(pool: &PgPool) -> Result<Vec<RecognitionRuleRecord>, DbError> {
        let rows = sqlx::query_as::<_, RecognitionRuleRecord>(concat!(
            "SELECT ",
            rule_cols!(),
            " FROM custom_recognition_rules ORDER BY priority ASC, created_at ASC"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Inserts a new custom recognition rule.
    pub async fn create(
        pool: &PgPool,
        params: NewRecognitionRuleParams<'_>,
    ) -> Result<RecognitionRuleRecord, DbError> {
        let row = sqlx::query_as::<_, RecognitionRuleRecord>(concat!(
            "INSERT INTO custom_recognition_rules ( \
                 name, rule_stage, pattern, replacement, episode_offset, \
                 season_scope, uses_lookaround, priority, enabled \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING ",
            rule_cols!()
        ))
        .bind(params.name)
        .bind(params.rule_stage)
        .bind(params.pattern)
        .bind(params.replacement)
        .bind(params.episode_offset)
        .bind(params.season_scope)
        .bind(params.uses_lookaround)
        .bind(params.priority)
        .bind(params.enabled)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Updates an existing custom recognition rule.
    pub async fn update(
        pool: &PgPool,
        id: Uuid,
        params: UpdateRecognitionRuleParams<'_>,
    ) -> Result<Option<RecognitionRuleRecord>, DbError> {
        let current = sqlx::query_as::<_, RecognitionRuleRecord>(concat!(
            "SELECT ",
            rule_cols!(),
            " FROM custom_recognition_rules WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;

        let Some(cur) = current else {
            return Ok(None);
        };

        let next_name = params.name.unwrap_or(&cur.name);
        let next_stage = params.rule_stage.unwrap_or(&cur.rule_stage);
        let next_pattern = params.pattern.unwrap_or(&cur.pattern);
        let next_replacement = match params.replacement {
            Some(v) => v.map(str::to_owned),
            None => cur.replacement,
        };
        let next_offset = match params.episode_offset {
            Some(v) => v,
            None => cur.episode_offset,
        };
        let next_season = match params.season_scope {
            Some(v) => v,
            None => cur.season_scope,
        };
        let next_lookaround = params.uses_lookaround.unwrap_or(cur.uses_lookaround);
        let next_priority = params.priority.unwrap_or(cur.priority);
        let next_enabled = params.enabled.unwrap_or(cur.enabled);

        let updated = sqlx::query_as::<_, RecognitionRuleRecord>(concat!(
            "UPDATE custom_recognition_rules \
             SET name = $2, \
                 rule_stage = $3, \
                 pattern = $4, \
                 replacement = $5, \
                 episode_offset = $6, \
                 season_scope = $7, \
                 uses_lookaround = $8, \
                 priority = $9, \
                 enabled = $10, \
                 updated_at = now() \
             WHERE id = $1 RETURNING ",
            rule_cols!()
        ))
        .bind(id)
        .bind(next_name)
        .bind(next_stage)
        .bind(next_pattern)
        .bind(next_replacement)
        .bind(next_offset)
        .bind(next_season)
        .bind(next_lookaround)
        .bind(next_priority)
        .bind(next_enabled)
        .fetch_one(pool)
        .await?;

        Ok(Some(updated))
    }

    /// Deletes a custom recognition rule by `id`.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM custom_recognition_rules WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

/// Repository for `organize_logs`.
/// One newly indexed work with what a rich notification shows about it.
#[derive(Debug, Clone, FromRow)]
pub struct IndexedCardRow {
    pub media_item_id: Uuid,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub media_kind: String,
    pub media_source: String,
    pub media_external_id: String,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating_tmdb: Option<f32>,
    /// `metadata_json.genres`: genre names.
    pub genres: Option<Value>,
    pub library_name: String,
    pub files: i64,
    pub last_at: OffsetDateTime,
    /// Parsed release tags of the newest file (`resolution`, `source`, `video_codec` …).
    pub spec_tags: Option<Value>,
    pub size_bytes: Option<i64>,
    /// Size of all newly indexed files of the work together.
    pub total_bytes: Option<i64>,
    pub duration_ms: Option<i64>,
    /// Container bit rate from ffprobe, when the newest file was probed.
    pub bit_rate: Option<i64>,
    pub video_height: Option<i32>,
    pub video_codec: Option<String>,
    pub dynamic_range: Option<String>,
    /// Default audio stream of the newest file, when it was probed.
    pub audio_codec: Option<String>,
    pub audio_profile: Option<String>,
    pub audio_language: Option<String>,
    pub audio_channels: Option<i16>,
    pub audio_layout: Option<String>,
    /// Language codes and titles of the newest file's subtitle streams, in stream order.
    pub subtitle_languages: Vec<String>,
    pub subtitle_titles: Vec<String>,
    /// `share` (0-byte share node), `cloud` (file in the drive) or `local`.
    pub ingest: String,
    /// `(season, episode)` pairs of the newly indexed episodes, encoded as `season * 10000 + episode`.
    pub episode_keys: Vec<i32>,
}

pub struct OrganizeRepo;

impl OrganizeRepo {
    /// Finds the organize logs linked to a deleting work or its specific files.
    pub async fn list_logs_for_delete(
        pool: &PgPool,
        item_id: Uuid,
        whole_work: bool,
        file_ids: &[Uuid],
    ) -> Result<Vec<OrganizeLogRecord>, DbError> {
        Ok(sqlx::query_as("SELECT * FROM organize_logs WHERE (media_item_id = $1 AND $2) OR media_file_id = ANY($3)")
            .bind(item_id).bind(whole_work).bind(file_ids).fetch_all(pool).await?)
    }

    /// Finds generated paths still referenced by remaining indexed logs.
    pub async fn paths_used_by_other_logs_excluding(
        pool: &PgPool,
        excluded: &[Uuid],
        paths: &[String],
    ) -> Result<std::collections::HashSet<String>, DbError> {
        if paths.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let rows = sqlx::query_scalar(
            r"
            SELECT DISTINCT p.path FROM organize_logs l
            CROSS JOIN LATERAL jsonb_array_elements_text(
                CASE WHEN jsonb_typeof(l.rollback_payload -> 'generated_local_paths') = 'array'
                     THEN l.rollback_payload -> 'generated_local_paths' ELSE '[]'::jsonb END
            ) AS p(path)
            WHERE l.id <> ALL($1) AND l.status = 'indexed' AND p.path = ANY($2)
              AND l.rollback_payload -> 'generated_local_paths' ?| $2
        ",
        )
        .bind(excluded)
        .bind(paths)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Finds candidate 115 destinations that another organize log still uses.
    pub async fn parent_cids_used_by_other_logs(
        pool: &PgPool,
        excluded: &[Uuid],
        cids: &[String],
    ) -> Result<std::collections::HashSet<String>, DbError> {
        let rows = sqlx::query_scalar(r"
            SELECT DISTINCT c.cid FROM organize_logs l
            CROSS JOIN LATERAL (VALUES (l.target_parent_cid), (l.rollback_payload->>'target_parent_cid')) c(cid)
            WHERE l.id <> ALL($1) AND l.status = 'indexed' AND c.cid = ANY($2)
        ").bind(excluded).bind(cids).fetch_all(pool).await?;
        Ok(rows.into_iter().collect())
    }

    /// Whether organizing may still add works soon: a library scan is running or due within
    /// five minutes, or a workflow is running.
    pub async fn ingest_busy(pool: &PgPool) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM outbox_jobs WHERE topic = 'media.scan' \
               AND (status = 'running' OR (status IN ('pending', 'failed_retry') \
               AND run_after <= now() + interval '5 minutes'))) \
             OR EXISTS (SELECT 1 FROM workflow_runs WHERE status = 'running')",
        )
        .fetch_one(pool)
        .await?)
    }

    /// Works with files indexed after `since`, newest first, with artwork, quality and ingest
    /// facts of their newest file (at most `limit` works).
    pub async fn indexed_cards_since(
        pool: &PgPool,
        since: OffsetDateTime,
        limit: i64,
    ) -> Result<Vec<IndexedCardRow>, DbError> {
        let rows = sqlx::query_as::<_, IndexedCardRow>(
            r"
            WITH recent AS (
                SELECT media_item_id, media_file_id, created_at
                FROM organize_logs
                WHERE status = 'indexed' AND created_at > $1 AND media_item_id IS NOT NULL
            ), per_item AS (
                SELECT media_item_id, count(*) AS files, max(created_at) AS last_at,
                       (array_agg(media_file_id ORDER BY created_at DESC)
                           FILTER (WHERE media_file_id IS NOT NULL))[1] AS latest_file
                FROM recent
                GROUP BY media_item_id
            )
            SELECT mi.id AS media_item_id, mi.title, mi.original_title, mi.release_year,
                   mi.media_kind, mi.media_source, mi.media_external_id, mi.overview,
                   mi.poster_path, mi.backdrop_path, mi.rating_tmdb,
                   mi.metadata_json->'genres' AS genres, l.name AS library_name,
                   p.files, p.last_at,
                   mf.spec_tags, mf.size_bytes, sz.total_bytes, mf.duration_ms,
                   pc.bit_rate,
                   vs.height AS video_height, vs.codec_name AS video_codec, vs.dynamic_range,
                   au.codec_name AS audio_codec, au.codec_profile AS audio_profile,
                   au.language AS audio_language, au.channels AS audio_channels,
                   au.channel_layout AS audio_layout,
                   coalesce(ss.languages, '{}') AS subtitle_languages,
                   coalesce(ss.titles, '{}') AS subtitle_titles,
                   CASE
                       WHEN sn.is_zero_byte_share THEN 'share'
                       WHEN sn.id IS NOT NULL THEN 'cloud'
                       ELSE 'local'
                   END AS ingest,
                   coalesce(eps.keys, '{}') AS episode_keys
            FROM per_item p
            JOIN media_items mi ON mi.id = p.media_item_id
            JOIN libraries l ON l.id = mi.library_id
            LEFT JOIN media_files mf ON mf.id = p.latest_file
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            LEFT JOIN media_probe_cache pc ON pc.sha1 = mf.sha1 AND pc.size_bytes = mf.size_bytes
            LEFT JOIN LATERAL (
                SELECT height, codec_name, dynamic_range
                FROM media_streams
                WHERE media_file_id = mf.id AND stream_type = 'video'
                ORDER BY is_default DESC, stream_index
                LIMIT 1
            ) vs ON TRUE
            LEFT JOIN LATERAL (
                SELECT codec_name, codec_profile, language, channels, channel_layout
                FROM media_streams
                WHERE media_file_id = mf.id AND stream_type = 'audio'
                ORDER BY is_default DESC, stream_index
                LIMIT 1
            ) au ON TRUE
            LEFT JOIN LATERAL (
                SELECT array_agg(coalesce(language, '') ORDER BY stream_index) AS languages,
                       array_agg(coalesce(title, '') ORDER BY stream_index) AS titles
                FROM media_streams
                WHERE media_file_id = mf.id AND stream_type = 'subtitle'
            ) ss ON TRUE
            LEFT JOIN LATERAL (
                SELECT sum(f.size_bytes)::bigint AS total_bytes
                FROM media_files f
                WHERE f.id IN (SELECT r.media_file_id FROM recent r
                               WHERE r.media_item_id = p.media_item_id)
            ) sz ON TRUE
            LEFT JOIN LATERAL (
                SELECT array_agg(DISTINCT e.season_number * 10000 + e.episode_number) AS keys
                FROM recent r
                JOIN media_files f ON f.id = r.media_file_id
                JOIN media_episodes e ON e.id = f.episode_id
                WHERE r.media_item_id = p.media_item_id
            ) eps ON TRUE
            ORDER BY p.last_at DESC
            LIMIT $2
            ",
        )
        .bind(since)
        .bind(limit)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Records the outcome of one source file. A file scanned again while it still waits in its
    /// folder updates its unresolved record (skipped, duplicate or unmatched) instead of adding
    /// another one; a file indexed at last turns that record into the indexed one.
    pub async fn create(
        pool: &PgPool,
        params: NewOrganizeLogParams<'_>,
    ) -> Result<OrganizeLogRecord, DbError> {
        let row = sqlx::query_as::<_, OrganizeLogRecord>(
            r"
            WITH prior AS (
                SELECT id FROM organize_logs
                WHERE status IN ('duplicate', 'skipped_inferior', 'needs_manual_fix', 'skipped_unsupported')
                  AND (share_storage_node_id = $14
                       OR ($14::uuid IS NULL AND source_remote_id = $9)
                       OR ($14::uuid IS NULL AND $9::text IS NULL
                           AND source_remote_id IS NULL AND source_path = $1))
                ORDER BY status IN ('needs_manual_fix', 'skipped_unsupported') DESC,
                         created_at DESC
                LIMIT 1
            ), reused AS (
                UPDATE organize_logs SET
                    source_path = $1, target_path = $2, media_item_id = $3, media_file_id = $4,
                    status = $5, error_message = $6, parse_snapshot = $7,
                    source_parent_cid = $8, source_remote_id = $9, target_parent_cid = $10,
                    target_remote_id = $11, action_taken = $12, rollback_payload = $13,
                    created_at = CASE WHEN $5 = 'indexed' THEN now() ELSE created_at END,
                    updated_at = now()
                WHERE id = (SELECT id FROM prior)
                RETURNING *
            ), inserted AS (
                INSERT INTO organize_logs (
                    source_path, target_path, media_item_id, media_file_id, status,
                    error_message, parse_snapshot, source_parent_cid, source_remote_id,
                    target_parent_cid, target_remote_id, action_taken, rollback_payload,
                    share_storage_node_id
                )
                SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14
                WHERE NOT EXISTS (SELECT 1 FROM reused)
                ON CONFLICT (share_storage_node_id)
                    WHERE share_storage_node_id IS NOT NULL
                      AND status IN ('needs_manual_fix', 'skipped_unsupported')
                DO UPDATE SET
                    source_path = EXCLUDED.source_path, target_path = EXCLUDED.target_path,
                    media_item_id = EXCLUDED.media_item_id, media_file_id = EXCLUDED.media_file_id,
                    status = EXCLUDED.status, error_message = EXCLUDED.error_message,
                    parse_snapshot = EXCLUDED.parse_snapshot, source_parent_cid = EXCLUDED.source_parent_cid,
                    source_remote_id = EXCLUDED.source_remote_id, target_parent_cid = EXCLUDED.target_parent_cid,
                    target_remote_id = EXCLUDED.target_remote_id, action_taken = EXCLUDED.action_taken,
                    rollback_payload = EXCLUDED.rollback_payload, updated_at = now()
                RETURNING *
            )
            SELECT * FROM reused UNION ALL SELECT * FROM inserted
            ",
        )
        .bind(params.source_path)
        .bind(params.target_path)
        .bind(params.media_item_id)
        .bind(params.media_file_id)
        .bind(params.status)
        .bind(params.error_message)
        .bind(params.parse_snapshot)
        .bind(params.source_parent_cid)
        .bind(params.source_remote_id)
        .bind(params.target_parent_cid)
        .bind(params.target_remote_id)
        .bind(params.action_taken)
        .bind(params.rollback_payload)
        .bind(params.share_storage_node_id)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// One page of logs, newest first, filtered by status and a case-insensitive keyword over
    /// the source and target paths and the parse snapshot; returns the matching total too.
    pub async fn list_page(
        pool: &PgPool,
        status: Option<&str>,
        keyword: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<OrganizeLogRecord>, i64), DbError> {
        let (clean_status, pattern) = normalize_log_filter(status, keyword);
        macro_rules! filter {
            () => {
                " WHERE ($1::text IS NULL OR status = $1)
                    AND ($2::text IS NULL OR source_path ILIKE $2 OR target_path ILIKE $2
                         OR parse_snapshot::text ILIKE $2)"
            };
        }
        let rows = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
            "SELECT ",
            log_cols!(),
            " FROM organize_logs",
            filter!(),
            " ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4"
        ))
        .bind(clean_status)
        .bind(pattern.as_deref())
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        let total: i64 =
            sqlx::query_scalar(concat!("SELECT COUNT(*) FROM organize_logs", filter!()))
                .bind(clean_status)
                .bind(pattern.as_deref())
                .fetch_one(pool)
                .await?;
        Ok((rows, total))
    }

    /// One page of log groups (see [`OrganizeLogGroup`]), newest activity first. Groups
    /// holding a single log carry it in [`OrganizeLogGroup::log`]; larger ones are opened
    /// with [`Self::list_for_group`].
    pub async fn list_groups(
        pool: &PgPool,
        status: Option<&str>,
        keyword: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<OrganizeLogGroup>, i64, i64), DbError> {
        let (clean_status, pattern) = normalize_log_filter(status, keyword);
        macro_rules! filtered {
            () => {
                concat!(
                    "WITH f AS (
                        SELECT ol.*, ",
                    group_key!(),
                    " AS gk,
                           COALESCE((ol.parse_snapshot->'audit'->>'season_number')::int,
                                    (ol.parse_snapshot->'parsed'->>'season')::int) AS season
                        FROM organize_logs ol
                        WHERE ($1::text IS NULL OR ol.status = $1)
                          AND ($2::text IS NULL OR ol.source_path ILIKE $2
                               OR ol.target_path ILIKE $2 OR ol.parse_snapshot::text ILIKE $2)
                     )"
                )
            };
        }
        let mut groups = sqlx::query_as::<_, OrganizeLogGroup>(concat!(
            filtered!(),
            ",
             g AS (
                SELECT gk, max(media_item_id::text)::uuid AS media_item_id,
                       max(created_at) AS last_at, count(*) AS files,
                       array_agg(id ORDER BY created_at) AS log_ids,
                       min(parse_snapshot->'parsed'->>'title') AS parsed_title,
                       min((parse_snapshot->'parsed'->>'year')::smallint) AS parsed_year
                FROM f GROUP BY gk
                ORDER BY last_at DESC, gk DESC
                LIMIT $3 OFFSET $4
             )
             SELECT g.gk AS key, g.last_at, g.files, g.log_ids,
                    COALESCE(mi.title, g.parsed_title) AS title, mi.original_title,
                    COALESCE(mi.release_year, g.parsed_year) AS release_year,
                    mi.media_kind, mi.poster_path,
                    (SELECT jsonb_object_agg(status, n)
                     FROM (SELECT status, count(*) AS n FROM f WHERE f.gk = g.gk
                           GROUP BY status) s) AS status_counts,
                    (SELECT jsonb_agg(jsonb_build_array(season, n) ORDER BY season NULLS LAST)
                     FROM (SELECT season, count(*) AS n FROM f WHERE f.gk = g.gk
                           GROUP BY season) x) AS seasons,
                    NULL::jsonb AS log
             FROM g LEFT JOIN media_items mi ON mi.id = g.media_item_id
             ORDER BY g.last_at DESC, g.gk DESC"
        ))
        .bind(clean_status)
        .bind(pattern.as_deref())
        .bind(limit.clamp(1, 100))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;

        let singles: Vec<Uuid> = groups
            .iter()
            .filter(|g| g.files == 1)
            .flat_map(|g| g.log_ids.iter().copied())
            .collect();
        if !singles.is_empty() {
            let logs = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
                "SELECT ",
                log_cols!(),
                " FROM organize_logs WHERE id = ANY($1)"
            ))
            .bind(&singles)
            .fetch_all(pool)
            .await?;
            for log in logs {
                if let Some(g) = groups.iter_mut().find(|g| g.log_ids == [log.id]) {
                    g.log = Some(sqlx::types::Json(log));
                }
            }
        }

        let (total, total_logs) = sqlx::query_as(concat!(
            filtered!(),
            " SELECT COUNT(DISTINCT gk), COUNT(*) FROM f"
        ))
        .bind(clean_status)
        .bind(pattern.as_deref())
        .fetch_one(pool)
        .await?;
        Ok((groups, total, total_logs))
    }

    /// IDs matching the work list's filters, without removed duplicates or audit JSON.
    pub async fn list_reidentifiable_ids(
        pool: &PgPool,
        status: Option<&str>,
        keyword: Option<&str>,
    ) -> Result<Vec<Uuid>, DbError> {
        let (status, pattern) = normalize_log_filter(status, keyword);
        Ok(sqlx::query_scalar(r"
            SELECT id FROM organize_logs
            WHERE status <> 'deduplicated' AND ($1::text IS NULL OR status = $1)
              AND ($2::text IS NULL OR source_path ILIKE $2 OR target_path ILIKE $2 OR parse_snapshot::text ILIKE $2)
            ORDER BY created_at DESC, id DESC
        ").bind(status).bind(pattern).fetch_all(pool).await?)
    }

    /// Every log of one group (see [`OrganizeLogGroup::key`]) in viewing order: season,
    /// episode, then file name.
    pub async fn list_for_group(
        pool: &PgPool,
        key: Uuid,
        status: Option<&str>,
        keyword: Option<&str>,
    ) -> Result<Vec<OrganizeLogRecord>, DbError> {
        let (clean_status, pattern) = normalize_log_filter(status, keyword);
        let rows = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
            "SELECT ",
            log_cols!(),
            " FROM organize_logs
             WHERE ",
            group_key!(),
            " = $1
               AND ($2::text IS NULL OR status = $2)
               AND ($3::text IS NULL OR source_path ILIKE $3 OR target_path ILIKE $3
                    OR parse_snapshot::text ILIKE $3)
             ORDER BY COALESCE((parse_snapshot->'audit'->>'season_number')::int,
                               (parse_snapshot->'parsed'->>'season')::int) NULLS LAST,
                      COALESCE((parse_snapshot->'audit'->>'episode_number')::int,
                               (parse_snapshot->'parsed'->'episodes'->>0)::int) NULLS LAST,
                      regexp_replace(source_path, '^.*/', ''), created_at
             LIMIT 5000"
        ))
        .bind(key)
        .bind(clean_status)
        .bind(pattern.as_deref())
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Number of logs per status across the whole table.
    pub async fn status_counts(pool: &PgPool) -> Result<Vec<(String, i64)>, DbError> {
        let rows = sqlx::query_as::<_, (String, i64)>(
            "SELECT status, COUNT(*) FROM organize_logs GROUP BY status",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Deletes log records only (never files). Returns the count.
    pub async fn delete_many(pool: &PgPool, ids: &[Uuid]) -> Result<u64, DbError> {
        let done = sqlx::query("DELETE FROM organize_logs WHERE id = ANY($1)")
            .bind(ids)
            .execute(pool)
            .await?;
        Ok(done.rows_affected())
    }

    /// Counts (`dry_run`) or deletes log records in `statuses` created before `before`.
    pub async fn cleanup(
        pool: &PgPool,
        statuses: &[String],
        before: Option<OffsetDateTime>,
        dry_run: bool,
    ) -> Result<u64, DbError> {
        macro_rules! filter {
            () => {
                " WHERE status = ANY($1) AND ($2::timestamptz IS NULL OR created_at < $2)"
            };
        }
        if dry_run {
            let n: i64 =
                sqlx::query_scalar(concat!("SELECT COUNT(*) FROM organize_logs", filter!()))
                    .bind(statuses)
                    .bind(before)
                    .fetch_one(pool)
                    .await?;
            return Ok(u64::try_from(n).unwrap_or_default());
        }
        let done = sqlx::query(concat!("DELETE FROM organize_logs", filter!()))
            .bind(statuses)
            .bind(before)
            .execute(pool)
            .await?;
        Ok(done.rows_affected())
    }

    /// Fetches a single organize log entry by ID.
    pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<OrganizeLogRecord>, DbError> {
        let row = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
            "SELECT ",
            log_cols!(),
            " FROM organize_logs WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Marks an organize log row as `reverted` and clears its `media_file_id` reference.
    pub async fn mark_reverted(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<OrganizeLogRecord>, DbError> {
        let row = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
            "UPDATE organize_logs \
             SET status = 'reverted', media_file_id = NULL, error_message = NULL, updated_at = now() \
             WHERE id = $1 RETURNING ",
            log_cols!()
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// The newest `indexed` record of each of `file_ids`: the one that owns the file.
    pub async fn list_file_owners(
        pool: &PgPool,
        file_ids: &[Uuid],
    ) -> Result<Vec<FileOwnerRow>, DbError> {
        Ok(sqlx::query_as::<_, FileOwnerRow>(
            r"
            SELECT DISTINCT ON (media_file_id) media_file_id, id AS log_id, source_path
            FROM organize_logs
            WHERE media_file_id = ANY($1) AND status = 'indexed'
            ORDER BY media_file_id, created_at DESC
            ",
        )
        .bind(file_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Files skipped at ingest (`duplicate`, `skipped_inferior`) for a file still in the library,
    /// newest first. Share files are left out: nothing of theirs takes space to clean up.
    pub async fn list_skipped_sources(pool: &PgPool) -> Result<Vec<SkippedSourceRow>, DbError> {
        Ok(sqlx::query_as::<_, SkippedSourceRow>(
            r"
            SELECT id, media_file_id, source_path, source_remote_id,
                   parse_snapshot #>> '{input,storage_account_id}' AS account_id,
                   parse_snapshot #> '{audit,washing_score}' AS washing_score,
                   parse_snapshot #> '{input,size_bytes}' AS size_bytes
            FROM organize_logs
            WHERE status IN ('duplicate', 'skipped_inferior') AND media_file_id IS NOT NULL
              AND share_storage_node_id IS NULL
              AND (source_remote_id IS NULL OR source_remote_id NOT LIKE 'share:%')
            ORDER BY created_at DESC
            ",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Marks a log whose file was removed by a confirmed dedup plan.
    pub async fn mark_deduplicated(pool: &PgPool, id: Uuid, note: &str) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE organize_logs
            SET status = 'deduplicated', media_file_id = NULL, error_message = $2,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(id)
        .bind(note)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Marks every skipped / duplicate log of the same source file as deduplicated.
    pub async fn mark_source_deduplicated(
        pool: &PgPool,
        source_remote_id: Option<&str>,
        source_path: &str,
        note: &str,
    ) -> Result<u64, DbError> {
        let done = sqlx::query(
            r"
            UPDATE organize_logs
            SET status = 'deduplicated', media_file_id = NULL, error_message = $3,
                updated_at = now()
            WHERE status IN ('duplicate', 'skipped_inferior')
              AND (($1::text IS NOT NULL AND source_remote_id = $1)
                   OR ($1::text IS NULL AND source_remote_id IS NULL AND source_path = $2))
            ",
        )
        .bind(source_remote_id)
        .bind(source_path)
        .bind(note)
        .execute(pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Returns which of `paths` are still listed as generated files by another indexed log
    /// (e.g. a series `poster.jpg` or `tvshow.nfo` shared by sibling episodes).
    pub async fn paths_used_by_other_logs(
        pool: &PgPool,
        id: Uuid,
        paths: &[String],
    ) -> Result<Vec<String>, DbError> {
        Ok(Self::paths_used_by_other_logs_excluding(pool, &[id], paths)
            .await?
            .into_iter()
            .collect())
    }

    /// Lists a file written after organizing among those the media file's log generated, so
    /// undo and deletion remove it too.
    pub async fn add_generated_path(
        pool: &PgPool,
        media_file_id: Uuid,
        path: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE organize_logs
            SET rollback_payload = jsonb_set(
                    rollback_payload, '{generated_local_paths}',
                    coalesce(rollback_payload -> 'generated_local_paths', '[]') || to_jsonb($2::text))
            WHERE media_file_id = $1 AND status = 'indexed'
              AND NOT coalesce(rollback_payload -> 'generated_local_paths' ? $2, FALSE)
            ",
        )
        .bind(media_file_id)
        .bind(path)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Marks a log `failed_retry` after a re-identification attempt failed, keeping its location
    /// fields so the next retry still knows where the file is.
    pub async fn mark_failed(pool: &PgPool, id: Uuid, message: &str) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE organize_logs
            SET status = 'failed_retry', error_message = $2, media_file_id = NULL, updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(id)
        .bind(message)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Points a moved log's rollback back at the file's original location after it was organized
    /// again from an intermediate folder, so undo returns it to where it first came from.
    pub async fn restore_rollback_origin(
        pool: &PgPool,
        id: Uuid,
        source_parent_cid: &str,
        source_name: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE organize_logs
            SET rollback_payload = rollback_payload
                    || jsonb_build_object('source_parent_cid', $2::text, 'source_name', $3::text),
                updated_at = now()
            WHERE id = $1 AND rollback_payload ? 'source_parent_cid'
            ",
        )
        .bind(id)
        .bind(source_parent_cid)
        .bind(source_name)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Writes `input` back into the log's snapshot, so a one-off manual `TMDb` choice or the
    /// file's temporary location is not taken as part of the original scan next time.
    pub async fn set_snapshot_input(pool: &PgPool, id: Uuid, input: &Value) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE organize_logs SET parse_snapshot = jsonb_set(parse_snapshot, '{input}', $2) WHERE id = $1",
        )
        .bind(id)
        .bind(input)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Updates status/result metadata on an existing log entry after manual re-identification.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_after_reidentify(
        pool: &PgPool,
        id: Uuid,
        target_path: Option<&str>,
        media_item_id: Option<Uuid>,
        media_file_id: Option<Uuid>,
        status: &str,
        error_message: Option<&str>,
        target_parent_cid: Option<&str>,
        target_remote_id: Option<&str>,
        action_taken: Option<&str>,
        rollback_payload: &Value,
        parse_snapshot: Option<&Value>,
    ) -> Result<Option<OrganizeLogRecord>, DbError> {
        let row = sqlx::query_as::<_, OrganizeLogRecord>(concat!(
            "UPDATE organize_logs \
             SET target_path = $2, media_item_id = $3, media_file_id = $4, status = $5, \
                 error_message = $6, target_parent_cid = $7, target_remote_id = $8, \
                 action_taken = $9, rollback_payload = $10, \
                 parse_snapshot = COALESCE($11, parse_snapshot), updated_at = now() \
             WHERE id = $1 RETURNING ",
            log_cols!()
        ))
        .bind(id)
        .bind(target_path)
        .bind(media_item_id)
        .bind(media_file_id)
        .bind(status)
        .bind(error_message)
        .bind(target_parent_cid)
        .bind(target_remote_id)
        .bind(action_taken)
        .bind(rollback_payload)
        .bind(parse_snapshot)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }
}

/// `%keyword%` for `ILIKE`, with the wildcards and the escape character escaped.
pub(crate) fn like_contains(keyword: &str) -> String {
    let mut out = String::with_capacity(keyword.len() + 2);
    out.push('%');
    for c in keyword.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

#[cfg(test)]
mod like_tests {
    use super::like_contains;

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(like_contains("挽救"), "%挽救%");
        assert_eq!(like_contains(r"50%_a\b"), r"%50\%\_a\\b%");
    }
}
