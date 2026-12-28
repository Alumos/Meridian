//! Typed `PostgreSQL` repositories for media items, seasons, episodes, files, streams,
//! ffprobe cache, content-addressed image assets, storage nodes, and sync cursors.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::DbError;

/// A concrete catalog entity, never a library or a synthetic Emby folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaDeleteScope {
    Item {
        media_item_id: Uuid,
        library_id: Uuid,
    },
    Season {
        media_item_id: Uuid,
        season_id: Uuid,
        library_id: Uuid,
    },
    Episode {
        media_item_id: Uuid,
        episode_id: Uuid,
        library_id: Uuid,
    },
    File {
        media_item_id: Uuid,
        file_id: Uuid,
        library_id: Uuid,
    },
}

impl MediaDeleteScope {
    /// Library used for access checks.
    #[must_use]
    pub const fn library_id(self) -> Uuid {
        match self {
            Self::Item { library_id, .. }
            | Self::Season { library_id, .. }
            | Self::Episode { library_id, .. }
            | Self::File { library_id, .. } => library_id,
        }
    }

    /// Work containing the target.
    #[must_use]
    pub const fn media_item_id(self) -> Uuid {
        match self {
            Self::Item { media_item_id, .. }
            | Self::Season { media_item_id, .. }
            | Self::Episode { media_item_id, .. }
            | Self::File { media_item_id, .. } => media_item_id,
        }
    }

    const fn selector(self) -> (&'static str, Uuid) {
        match self {
            Self::Item { media_item_id, .. } => ("item", media_item_id),
            Self::Season { season_id, .. } => ("season", season_id),
            Self::Episode { episode_id, .. } => ("episode", episode_id),
            Self::File { file_id, .. } => ("file", file_id),
        }
    }
}

/// Physical resource coordinates for a catalog file being deleted.
#[derive(Debug, FromRow)]
pub struct MediaDeleteFileRow {
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub library_id: Uuid,
    pub library_root_path: String,
    pub library_name: String,
    pub media_kind: String,
    pub local_or_strm_path: String,
    pub storage_node_id: Option<Uuid>,
    pub account_id: Option<Uuid>,
    pub account_driver_type: Option<String>,
    pub remote_id: Option<String>,
    pub is_zero_byte_share: bool,
    pub share_code: Option<String>,
}

/// Cached 115 or virtual share file tree entry persisted in `storage_nodes`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct StorageNodeRecord {
    pub id: Uuid,
    pub account_id: Uuid,
    pub parent_node_id: Option<Uuid>,
    pub remote_id: String,
    pub pickcode: Option<String>,
    pub sha1: Option<String>,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: i64,
    pub share_code: Option<String>,
    pub share_receive_code: Option<String>,
    pub is_zero_byte_share: bool,
    pub share_valid: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub remote_mtime: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub synced_at: OffsetDateTime,
}

/// Parameters for upserting a `storage_nodes` entry keyed by `(account_id, remote_id)`.
#[derive(Debug, Clone)]
pub struct UpsertStorageNodeParams<'a> {
    pub account_id: Uuid,
    pub parent_node_id: Option<Uuid>,
    pub remote_id: &'a str,
    pub pickcode: Option<&'a str>,
    pub sha1: Option<&'a str>,
    pub name: &'a str,
    pub is_dir: bool,
    pub size_bytes: i64,
    pub remote_mtime: Option<OffsetDateTime>,
}

/// Insert parameters for a 0-byte share file node.
#[derive(Debug, Clone)]
pub struct BatchShareNodeItem<'a> {
    pub file_id: u64,
    pub sha1: Option<&'a str>,
    pub name: &'a str,
    pub size_bytes: i64,
}

/// `storage_nodes.remote_id` used for share file nodes; namespaced so it never collides with the
/// account's own file ids (a user may ingest a share of their own files).
#[must_use]
pub fn share_node_remote_id(share_code: &str, file_id: u64) -> String {
    format!("share:{share_code}:{file_id}")
}

/// Extracts the share file id from a remote id built by [`share_node_remote_id`].
#[must_use]
pub fn parse_share_node_file_id(remote_id: &str) -> Option<u64> {
    remote_id
        .strip_prefix("share:")?
        .rsplit_once(':')?
        .1
        .parse()
        .ok()
}

/// Incremental synchronization cursor persisted in `storage_sync_cursors`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct SyncCursorRecord {
    pub account_id: Uuid,
    pub scope_key: String,
    pub last_event_cursor: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_event_time: Option<OffsetDateTime>,
    pub needs_full_reconcile: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Primary media entity stored in `media_items`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MediaItemRecord {
    pub id: Uuid,
    pub library_id: Uuid,
    pub media_kind: String,
    pub media_source: String,
    pub media_external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub content_rating: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub origin_countries: Vec<String>,
    pub genre_ids: Vec<i32>,
    pub pinyin_initials: String,
    pub pinyin_full: String,
    pub rating_douban: Option<f32>,
    pub rating_tmdb: Option<f32>,
    pub imdb_id: Option<String>,
    pub douban_id: Option<String>,
    pub bangumi_id: Option<String>,
    pub rating_imdb: Option<f32>,
    pub rating_community: Option<f32>,
    pub locked_fields: Vec<String>,
    pub manual_image_types: Vec<String>,
    pub metadata_json: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// `TMDb` work whose `ClearLogo` has not yet been fetched or recorded.
#[derive(Debug, Clone, FromRow)]
pub struct LogoSyncDue {
    pub media_kind: String,
    pub media_external_id: String,
    pub title: String,
    pub origin_countries: Vec<String>,
}

/// `TMDb` series that has one or more seasons missing a cached poster and not yet checked.
#[derive(Debug, Clone, FromRow)]
pub struct SeasonPosterSyncDue {
    pub media_kind: String,
    pub media_external_id: String,
    pub title: String,
    pub season_numbers: Vec<i32>,
}

/// Parameters for idempotent `media_items` insertion/update respecting `locked_fields`.
#[derive(Debug, Clone)]
pub struct UpsertMediaItemParams<'a> {
    pub library_id: Uuid,
    pub media_kind: &'a str,
    pub media_source: &'a str,
    pub media_external_id: &'a str,
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    pub release_year: Option<i16>,
    pub content_rating: Option<&'a str>,
    pub overview: Option<&'a str>,
    pub poster_path: Option<&'a str>,
    pub backdrop_path: Option<&'a str>,
    pub origin_countries: &'a [String],
    pub genre_ids: &'a [i32],
    pub pinyin_initials: &'a str,
    pub pinyin_full: &'a str,
    pub rating_tmdb: Option<f32>,
    pub imdb_id: Option<&'a str>,
    pub douban_id: Option<&'a str>,
    pub bangumi_id: Option<&'a str>,
    pub metadata_json: &'a Value,
}

/// Season record stored in `media_seasons`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MediaSeasonRecord {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub season_number: i32,
    pub title: Option<String>,
    pub episode_count: i32,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
}

/// Episode record stored in `media_episodes`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MediaEpisodeRecord {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub season_id: Uuid,
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub air_date: Option<Date>,
    pub runtime_sec: Option<i32>,
    pub overview: Option<String>,
    pub still_path: Option<String>,
}

/// Physical or virtual media file record stored in `media_files`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MediaFileRecord {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub storage_node_id: Option<Uuid>,
    pub local_or_strm_path: String,
    pub size_bytes: i64,
    pub washing_score: i32,
    pub manual_locked: bool,
    pub is_duplicate_candidate: bool,
    pub spec_tags: Value,
    pub sha1: Option<String>,
    pub duration_ms: Option<i64>,
    pub probe_status: String,
    pub is_current: bool,
    pub version_slot: String,
    pub companion_files: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Parameters for inserting/updating a `media_files` record.
#[derive(Debug, Clone)]
pub struct UpsertMediaFileParams<'a> {
    pub id: Option<Uuid>,
    pub media_item_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub storage_node_id: Option<Uuid>,
    pub local_or_strm_path: &'a str,
    pub size_bytes: i64,
    pub washing_score: i32,
    pub is_duplicate_candidate: bool,
    pub spec_tags: &'a Value,
    pub sha1: Option<&'a str>,
    pub version_slot: &'a str,
    pub companion_files: &'a Value,
}

/// Normalized track stream persisted in `media_streams`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct MediaStreamRecord {
    pub id: Uuid,
    pub media_file_id: Uuid,
    pub stream_index: i32,
    pub stream_type: String,
    pub codec_name: String,
    pub codec_profile: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub frame_rate: Option<f32>,
    pub bit_depth: Option<i16>,
    pub color_transfer: Option<String>,
    pub dynamic_range: Option<String>,
    pub dv_profile: Option<i16>,
    pub channels: Option<i16>,
    pub channel_layout: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_text_subtitle: bool,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub details: StreamDetails,
}

/// Stream row input prior to DB insertion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMediaStreamInput {
    pub stream_index: i32,
    pub stream_type: String,
    pub codec_name: String,
    pub codec_profile: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub frame_rate: Option<f32>,
    pub bit_depth: Option<i16>,
    pub color_transfer: Option<String>,
    pub dynamic_range: Option<String>,
    pub dv_profile: Option<i16>,
    pub channels: Option<i16>,
    pub channel_layout: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_text_subtitle: bool,
    #[serde(flatten)]
    pub details: StreamDetails,
}

/// Per-stream details beyond what recognition needs, shown by clients as media info.
#[derive(Debug, Clone, Default, PartialEq, FromRow, Serialize, Deserialize)]
pub struct StreamDetails {
    pub bit_rate: Option<i64>,
    pub sample_rate: Option<i32>,
    pub pixel_format: Option<String>,
    pub codec_level: Option<i32>,
    /// Display aspect ratio such as `16:9`.
    pub aspect_ratio: Option<String>,
    pub color_space: Option<String>,
    pub color_primaries: Option<String>,
    pub is_interlaced: bool,
}

/// A file waiting for ffprobe and what probing it would cost.
#[derive(Debug, Clone, FromRow)]
pub struct PendingProbeFile {
    pub id: Uuid,
    pub display_label: String,
    pub is_share: bool,
    pub needs_share_link: bool,
    pub needs_direct_link: bool,
}

/// Summary counts of current media files across probe statuses.
#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct ProbeQueueStats {
    pub pending_total: i64,
    pub pending_shares: i64,
    pub probed_total: i64,
    pub failed_total: i64,
}

/// Cached ffprobe output keyed by `(sha1, size_bytes)`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ProbeCacheRecord {
    pub sha1: String,
    pub size_bytes: i64,
    pub container_format: Option<String>,
    pub duration_ms: Option<i64>,
    pub bit_rate: Option<i64>,
    pub streams_json: Value,
    pub chapters_json: Value,
    pub raw_ffprobe_json: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub probed_at: OffsetDateTime,
}

/// Content-addressed image record stored in `media_image_assets`.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct ImageAssetRecord {
    pub id: Uuid,
    pub source_url: String,
    pub sha256_hex: String,
    pub mime_type: String,
    pub orig_width: Option<i32>,
    pub orig_height: Option<i32>,
    pub prewarmed_widths: Vec<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbhash: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub last_accessed_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Complete hydrated media item view without N+1 queries.
#[derive(Debug, Clone, Serialize)]
pub struct MediaItemDetail {
    pub item: MediaItemRecord,
    pub seasons: Vec<MediaSeasonRecord>,
    pub episodes: Vec<MediaEpisodeRecord>,
    pub files: Vec<MediaFileRecord>,
    pub streams_by_file: HashMap<Uuid, Vec<MediaStreamRecord>>,
}

/// Summary row returned when listing or searching the built-in media library.
#[derive(Debug, Clone, Serialize)]
pub struct MediaSearchSummary {
    #[serde(flatten)]
    pub item: MediaItemRecord,
    pub file_count: i64,
    pub best_spec_tags: Value,
    pub primary_file_id: Option<Uuid>,
    pub probe_status: Option<String>,
}

/// Per-library item counts for the Libraries UI.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct MediaLibraryStats {
    pub library_id: Uuid,
    pub item_count: i64,
}

/// Repository for Meridian built-in media index, probing cache, and image assets.
pub struct MediaRepo;

/// The facts recorded when a current media file was indexed.
#[derive(Debug, Clone)]
pub struct IndexedFileFingerprint {
    pub size_bytes: i64,
    pub sha1: Option<String>,
    pub updated_at: OffsetDateTime,
    /// Known subtitles by file name.
    pub subtitles: HashMap<String, IndexedSubtitle>,
}

/// A subtitle as it was when its video was last indexed.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct IndexedSubtitle {
    pub size_bytes: i64,
    pub remote_id: Option<String>,
    /// Written by Meridian: no file in storage stands behind it.
    pub generated: bool,
}

/// File facts captured when a share entry was deferred or deleted by the user.
#[derive(Debug, Clone)]
pub struct HandledShareFingerprint {
    pub size_bytes: i64,
    pub sha1: Option<String>,
}

type FingerprintRow = (
    String,
    i64,
    Option<String>,
    OffsetDateTime,
    sqlx::types::Json<HashMap<String, IndexedSubtitle>>,
);

macro_rules! fingerprint_subtitles {
    () => {
        "coalesce(jsonb_object_agg(ms.file_name, jsonb_build_object( \
             'size_bytes', ms.size_bytes, 'remote_id', ms.remote_id, \
             'generated', ms.origin = 'generated')) \
             FILTER (WHERE ms.file_name IS NOT NULL), '{}'::jsonb)"
    };
}

fn collect_fingerprints(rows: Vec<FingerprintRow>) -> HashMap<String, IndexedFileFingerprint> {
    rows.into_iter()
        .map(|(id, size_bytes, sha1, updated_at, subtitles)| {
            (
                id,
                IndexedFileFingerprint {
                    size_bytes,
                    sha1,
                    updated_at,
                    subtitles: subtitles.0,
                },
            )
        })
        .collect()
}

macro_rules! pending_probe_select {
    ($where_extra:literal, $order:literal) => {
        concat!(
            "SELECT mf.id, \
                    COALESCE(NULLIF(mi.title, ''), mf.local_or_strm_path) || \
                        CASE WHEN me.id IS NOT NULL THEN ' S' || \
                            lpad(me.season_number::text, greatest(2, length(me.season_number::text)), '0') || \
                            'E' || lpad(me.episode_number::text, greatest(2, length(me.episode_number::text)), '0') \
                        ELSE '' END AS display_label, \
                    coalesce(sn.is_zero_byte_share, false) AS is_share, \
                    coalesce(sn.is_zero_byte_share, false) AND pc.sha1 IS NULL AS needs_share_link, \
                    sn.id IS NOT NULL AND pc.sha1 IS NULL AS needs_direct_link \
             FROM media_files mf \
             JOIN media_items mi ON mi.id = mf.media_item_id \
             LEFT JOIN media_episodes me ON me.id = mf.episode_id \
             LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id \
             LEFT JOIN media_probe_cache pc ON pc.sha1 = mf.sha1 AND pc.size_bytes = mf.size_bytes \
             WHERE ",
            $where_extra,
            " mf.probe_status = 'pending' AND mf.is_current \
               AND (NOT coalesce(sn.is_zero_byte_share, false) OR coalesce(sn.share_valid, true)) \
             ORDER BY ",
            $order
        )
    };
}

impl MediaRepo {
    /// Current indexed files from the requested owned-115 node IDs only.
    pub async fn list_indexed_p115_fingerprints_for_ids(
        pool: &PgPool,
        account_id: Uuid,
        remote_ids: &[String],
    ) -> Result<HashMap<String, IndexedFileFingerprint>, DbError> {
        if remote_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, FingerprintRow>(concat!(
            "SELECT sn.remote_id, mf.size_bytes, btrim(mf.sha1), mf.updated_at, ",
            fingerprint_subtitles!(),
            " FROM media_files mf
              JOIN storage_nodes sn ON sn.id = mf.storage_node_id
              LEFT JOIN media_subtitles ms ON ms.media_file_id = mf.id
              WHERE mf.is_current AND sn.account_id = $1 AND NOT sn.is_zero_byte_share
                AND sn.remote_id = ANY($2)
              GROUP BY sn.remote_id, mf.size_bytes, mf.sha1, mf.updated_at
              ORDER BY mf.updated_at ASC",
        ))
        .bind(account_id)
        .bind(remote_ids)
        .fetch_all(pool)
        .await?;
        Ok(collect_fingerprints(rows))
    }

    /// Current indexed files for one virtual share, keyed by its scoped remote IDs.
    pub async fn list_indexed_share_fingerprints(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<HashMap<String, IndexedFileFingerprint>, DbError> {
        let rows = sqlx::query_as::<_, FingerprintRow>(concat!(
            "SELECT sn.remote_id, mf.size_bytes, btrim(mf.sha1), mf.updated_at, ",
            fingerprint_subtitles!(),
            " FROM media_files mf
              JOIN storage_nodes sn ON sn.id = mf.storage_node_id
              LEFT JOIN media_subtitles ms ON ms.media_file_id = mf.id
              WHERE mf.is_current AND sn.account_id = $1 AND sn.is_zero_byte_share
                AND sn.share_code = $2 AND sn.share_valid
              GROUP BY sn.remote_id, mf.size_bytes, mf.sha1, mf.updated_at
              ORDER BY mf.updated_at ASC",
        ))
        .bind(account_id)
        .bind(share_code)
        .fetch_all(pool)
        .await?;
        Ok(collect_fingerprints(rows))
    }

    /// Deferred share files, using the organizer snapshot rather than mutable node state.
    pub async fn list_handled_share_fingerprints(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
    ) -> Result<HashMap<String, HandledShareFingerprint>, DbError> {
        let rows = sqlx::query_as::<_, (String, i64, Option<String>)>(
            r"SELECT sn.remote_id, (l.parse_snapshot->'input'->>'size_bytes')::bigint,
                     NULLIF(btrim(l.parse_snapshot->'input'->>'sha1'), '')
              FROM organize_logs l
              JOIN storage_nodes sn ON sn.id = l.share_storage_node_id
              WHERE sn.account_id = $1 AND sn.share_code = $2
                AND sn.is_zero_byte_share AND sn.share_valid
                AND l.status IN ('needs_manual_fix', 'skipped_unsupported')
                -- ISO images are indexed now: let their old skip records be rescanned.
                AND NOT (l.status = 'skipped_unsupported' AND lower(sn.name) LIKE '%.iso')
                AND (l.parse_snapshot->'input'->>'size_bytes') ~ '^[0-9]{1,18}$'",
        )
        .bind(account_id)
        .bind(share_code)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, size_bytes, sha1)| (id, HandledShareFingerprint { size_bytes, sha1 }))
            .collect())
    }

    /// Files of a share the user deleted from the library, whichever account opened the share.
    pub async fn list_deleted_share_fingerprints(
        pool: &PgPool,
        share_code: &str,
    ) -> Result<HashMap<String, HandledShareFingerprint>, DbError> {
        let rows = sqlx::query_as::<_, (String, i64, Option<String>)>(
            "SELECT remote_id, size_bytes, sha1 FROM deleted_share_files WHERE share_code = $1",
        )
        .bind(share_code)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, size_bytes, sha1)| (id, HandledShareFingerprint { size_bytes, sha1 }))
            .collect())
    }

    /// Current library files backed by local paths, keyed by playback path.
    pub async fn list_indexed_local_fingerprints(
        pool: &PgPool,
    ) -> Result<HashMap<String, IndexedFileFingerprint>, DbError> {
        let rows = sqlx::query_as::<_, FingerprintRow>(concat!(
            "SELECT mf.local_or_strm_path, mf.size_bytes, NULL::text, mf.updated_at, ",
            fingerprint_subtitles!(),
            " FROM media_files mf
              LEFT JOIN media_subtitles ms ON ms.media_file_id = mf.id
              WHERE mf.is_current AND mf.storage_node_id IS NULL
              GROUP BY mf.local_or_strm_path, mf.size_bytes, mf.updated_at
              ORDER BY mf.updated_at ASC",
        ))
        .fetch_all(pool)
        .await?;
        Ok(collect_fingerprints(rows))
    }

    /// Acquires a transaction-scoped advisory lock serializing concurrent washing/organize
    /// operations on the same canonical work (`I-02`).
    pub async fn acquire_work_advisory_lock_tx(
        tx: &mut Transaction<'_, Postgres>,
        lock_key: &str,
    ) -> Result<(), DbError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(lock_key)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Upserts a storage node keyed by `(account_id, remote_id)`.
    pub async fn upsert_storage_node(
        pool: &PgPool,
        params: UpsertStorageNodeParams<'_>,
    ) -> Result<StorageNodeRecord, DbError> {
        let row = sqlx::query_as::<_, StorageNodeRecord>(
            r"
            INSERT INTO storage_nodes (
                account_id, parent_node_id, remote_id, pickcode, sha1, name, is_dir, size_bytes, remote_mtime
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (account_id, remote_id) DO UPDATE
            SET parent_node_id = COALESCE(EXCLUDED.parent_node_id, storage_nodes.parent_node_id),
                pickcode = COALESCE(EXCLUDED.pickcode, storage_nodes.pickcode),
                sha1 = COALESCE(EXCLUDED.sha1, storage_nodes.sha1),
                name = EXCLUDED.name,
                is_dir = EXCLUDED.is_dir,
                size_bytes = EXCLUDED.size_bytes,
                remote_mtime = COALESCE(EXCLUDED.remote_mtime, storage_nodes.remote_mtime),
                synced_at = now()
            RETURNING id, account_id, parent_node_id, remote_id, pickcode, sha1, name, is_dir,
                      size_bytes, share_code, share_receive_code, is_zero_byte_share, share_valid,
                      remote_mtime, synced_at
            ",
        )
        .bind(params.account_id)
        .bind(params.parent_node_id)
        .bind(params.remote_id)
        .bind(params.pickcode)
        .bind(params.sha1)
        .bind(params.name)
        .bind(params.is_dir)
        .bind(params.size_bytes)
        .bind(params.remote_mtime)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Upserts an owned-115 page in one round trip, returning IDs by remote ID.
    pub async fn upsert_p115_nodes_batch(
        pool: &PgPool,
        account_id: Uuid,
        nodes: &[UpsertStorageNodeParams<'_>],
    ) -> Result<HashMap<String, Uuid>, DbError> {
        if nodes.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique = std::collections::BTreeMap::new();
        for node in nodes {
            if node.account_id != account_id {
                return Err(DbError::Core(
                    "storage node batch contains another account".to_owned(),
                ));
            }
            // Keep the latest non-null optional values as sequential upserts would.
            let entry: &mut UpsertStorageNodeParams<'_> =
                unique.entry(node.remote_id).or_insert_with(|| node.clone());
            let latest = UpsertStorageNodeParams {
                parent_node_id: node.parent_node_id.or(entry.parent_node_id),
                pickcode: node.pickcode.or(entry.pickcode),
                sha1: node.sha1.or(entry.sha1),
                remote_mtime: node.remote_mtime.or(entry.remote_mtime),
                ..node.clone()
            };
            *entry = latest;
        }
        let nodes = unique.into_values().collect::<Vec<_>>();
        let rows = sqlx::query_as::<_, (String, Uuid)>(
            r"INSERT INTO storage_nodes (
                account_id, parent_node_id, remote_id, pickcode, sha1, name, is_dir, size_bytes, remote_mtime
            )
            SELECT $1, input.*
            FROM UNNEST($2::uuid[], $3::text[], $4::text[], $5::text[], $6::text[], $7::boolean[], $8::bigint[], $9::timestamptz[]) AS input
            ON CONFLICT (account_id, remote_id) DO UPDATE
            SET parent_node_id = COALESCE(EXCLUDED.parent_node_id, storage_nodes.parent_node_id),
                pickcode = COALESCE(EXCLUDED.pickcode, storage_nodes.pickcode),
                sha1 = COALESCE(EXCLUDED.sha1, storage_nodes.sha1),
                name = EXCLUDED.name,
                is_dir = EXCLUDED.is_dir,
                size_bytes = EXCLUDED.size_bytes,
                remote_mtime = COALESCE(EXCLUDED.remote_mtime, storage_nodes.remote_mtime),
                synced_at = now()
            RETURNING remote_id, id",
        )
        .bind(account_id)
        .bind(nodes.iter().map(|n| n.parent_node_id).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.remote_id).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.pickcode).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.sha1).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.name).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.is_dir).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.size_bytes).collect::<Vec<_>>())
        .bind(nodes.iter().map(|n| n.remote_mtime).collect::<Vec<_>>())
        .fetch_all(pool).await?;
        Ok(rows.into_iter().collect())
    }

    /// Upserts virtual share nodes in one database round trip, keyed by scoped remote ID.
    pub async fn upsert_share_nodes_batch(
        pool: &PgPool,
        account_id: Uuid,
        share_code: &str,
        receive_code: Option<&str>,
        items: &[BatchShareNodeItem<'_>],
    ) -> Result<HashMap<String, Uuid>, DbError> {
        if items.is_empty() {
            return Ok(HashMap::new());
        }
        let mut seen = HashSet::new();
        let (mut ids, mut hashes, mut names, mut sizes) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for item in items {
            if seen.insert(item.file_id) {
                ids.push(share_node_remote_id(share_code, item.file_id));
                hashes.push(item.sha1);
                names.push(item.name);
                sizes.push(item.size_bytes);
            }
        }
        let rows = sqlx::query_as::<_, (String, Uuid)>(
            r"INSERT INTO storage_nodes (
                account_id, remote_id, sha1, name, is_dir, size_bytes,
                share_code, share_receive_code, is_zero_byte_share, share_valid
            )
            SELECT $1, remote_id, sha1, name, FALSE, size_bytes, $2, $3, TRUE, TRUE
            FROM unnest($4::text[], $5::text[], $6::text[], $7::bigint[])
                 AS item(remote_id, sha1, name, size_bytes)
            ON CONFLICT (account_id, remote_id) DO UPDATE
            SET sha1 = COALESCE(EXCLUDED.sha1, storage_nodes.sha1),
                name = EXCLUDED.name, size_bytes = EXCLUDED.size_bytes,
                share_receive_code = EXCLUDED.share_receive_code,
                is_zero_byte_share = TRUE, share_valid = TRUE, synced_at = now()
            RETURNING remote_id, id",
        )
        .bind(account_id)
        .bind(share_code)
        .bind(receive_code)
        .bind(ids)
        .bind(hashes)
        .bind(names)
        .bind(sizes)
        .fetch_all(pool)
        .await?;
        // The share just opened, so whatever an earlier patrol recorded no longer holds.
        sqlx::query(
            r"INSERT INTO share_links (account_id, share_code) VALUES ($1, $2)
            ON CONFLICT (account_id, share_code) DO UPDATE
            SET invalid_since = NULL, failed_checks = 0, last_error = NULL",
        )
        .bind(account_id)
        .bind(share_code)
        .execute(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Loads a `storage_nodes` row by primary key.
    pub async fn get_storage_node(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<StorageNodeRecord>, DbError> {
        let row = sqlx::query_as::<_, StorageNodeRecord>(
            r"
            SELECT id, account_id, parent_node_id, remote_id, pickcode, sha1, name, is_dir,
                   size_bytes, share_code, share_receive_code, is_zero_byte_share, share_valid,
                   remote_mtime, synced_at
            FROM storage_nodes
            WHERE id = $1
            ",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// The node a scanned file has now: the one its library file `media_file_id` plays from, else
    /// the scan's own `node_id` while it still exists. Saving a share to the drive replaces the
    /// node, and cleanups drop unused ones, so an ID kept outside the tables can be stale.
    pub async fn current_storage_node_id(
        pool: &PgPool,
        media_file_id: Option<Uuid>,
        node_id: Uuid,
    ) -> Result<Option<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT COALESCE(
                (SELECT storage_node_id FROM media_files WHERE id = $1),
                (SELECT id FROM storage_nodes WHERE id = $2)
            )
            ",
        )
        .bind(media_file_id)
        .bind(node_id)
        .fetch_one(pool)
        .await?)
    }

    /// A playable node of the account with the same content, a file in the drive first.
    pub async fn find_storage_node_by_content(
        pool: &PgPool,
        account_id: Uuid,
        sha1: &str,
        size_bytes: i64,
    ) -> Result<Option<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT id FROM storage_nodes
            WHERE lower(btrim(sha1)) = lower(btrim($2)) AND account_id = $1
              AND size_bytes = $3 AND NOT is_dir AND share_valid
            ORDER BY is_zero_byte_share, synced_at DESC
            LIMIT 1
            ",
        )
        .bind(account_id)
        .bind(sha1)
        .bind(size_bytes)
        .fetch_optional(pool)
        .await?)
    }

    /// Finds an indexed media item by matching `storage_nodes.sha1` (`L1` cache shortcut).
    pub async fn find_media_item_by_sha1(
        pool: &PgPool,
        sha1: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        let row = sqlx::query_as::<_, (String, String)>(
            r"
            SELECT mi.media_source, mi.media_external_id
            FROM media_files mf
            JOIN media_items mi ON mi.id = mf.media_item_id
            WHERE mf.sha1 = $1 AND mf.is_current = TRUE
            ORDER BY mf.updated_at DESC
            LIMIT 1
            ",
        )
        .bind(sha1)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Reads an incremental synchronization cursor for `(account_id, scope_key)`.
    pub async fn get_sync_cursor(
        pool: &PgPool,
        account_id: Uuid,
        scope_key: &str,
    ) -> Result<Option<SyncCursorRecord>, DbError> {
        let row = sqlx::query_as::<_, SyncCursorRecord>(
            r"
            SELECT account_id, scope_key, last_event_cursor, last_event_time,
                   needs_full_reconcile, updated_at
            FROM storage_sync_cursors
            WHERE account_id = $1 AND scope_key = $2
            ",
        )
        .bind(account_id)
        .bind(scope_key)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Persists an incremental synchronization cursor.
    pub async fn upsert_sync_cursor(
        pool: &PgPool,
        account_id: Uuid,
        scope_key: &str,
        last_event_cursor: &str,
        last_event_time: Option<OffsetDateTime>,
        needs_full_reconcile: bool,
    ) -> Result<SyncCursorRecord, DbError> {
        let row = sqlx::query_as::<_, SyncCursorRecord>(
            r"
            INSERT INTO storage_sync_cursors (
                account_id, scope_key, last_event_cursor, last_event_time, needs_full_reconcile
            )
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (account_id, scope_key) DO UPDATE
            SET last_event_cursor = EXCLUDED.last_event_cursor,
                last_event_time = COALESCE(EXCLUDED.last_event_time, storage_sync_cursors.last_event_time),
                needs_full_reconcile = EXCLUDED.needs_full_reconcile,
                updated_at = now()
            RETURNING account_id, scope_key, last_event_cursor, last_event_time,
                      needs_full_reconcile, updated_at
            ",
        )
        .bind(account_id)
        .bind(scope_key)
        .bind(last_event_cursor)
        .bind(last_event_time)
        .bind(needs_full_reconcile)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Upserts a `media_items` row while strictly preserving user-locked fields and custom images.
    pub async fn upsert_media_item_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: UpsertMediaItemParams<'_>,
    ) -> Result<MediaItemRecord, DbError> {
        let row = sqlx::query_as::<_, MediaItemRecord>(
            r"
            INSERT INTO media_items (
                library_id, media_kind, media_source, media_external_id,
                title, original_title, release_year, content_rating, overview,
                poster_path, backdrop_path, origin_countries, genre_ids,
                pinyin_initials, pinyin_full, rating_tmdb, imdb_id, rating_community,
                metadata_json, douban_id, bangumi_id
            )
            VALUES (
                $1, $2, $3, $4,
                $5, $6, $7, $8, $9,
                $10, $11, $12, $13,
                $14, $15, $16, $17, $16,
                $18, $19, $20
            )
            ON CONFLICT (library_id, media_source, media_external_id) DO UPDATE
            SET media_kind = EXCLUDED.media_kind,
                title = CASE WHEN 'title' = ANY(media_items.locked_fields) THEN media_items.title ELSE EXCLUDED.title END,
                original_title = CASE WHEN 'original_title' = ANY(media_items.locked_fields) THEN media_items.original_title ELSE COALESCE(EXCLUDED.original_title, media_items.original_title) END,
                release_year = CASE WHEN 'release_year' = ANY(media_items.locked_fields) THEN media_items.release_year ELSE COALESCE(EXCLUDED.release_year, media_items.release_year) END,
                content_rating = CASE WHEN 'content_rating' = ANY(media_items.locked_fields) THEN media_items.content_rating ELSE COALESCE(EXCLUDED.content_rating, media_items.content_rating) END,
                overview = CASE WHEN 'overview' = ANY(media_items.locked_fields) THEN media_items.overview ELSE COALESCE(EXCLUDED.overview, media_items.overview) END,
                poster_path = CASE WHEN 'poster' = ANY(media_items.manual_image_types) THEN media_items.poster_path ELSE COALESCE(EXCLUDED.poster_path, media_items.poster_path) END,
                backdrop_path = CASE WHEN 'backdrop' = ANY(media_items.manual_image_types) THEN media_items.backdrop_path ELSE COALESCE(EXCLUDED.backdrop_path, media_items.backdrop_path) END,
                origin_countries = CASE WHEN 'origin_countries' = ANY(media_items.locked_fields) THEN media_items.origin_countries ELSE EXCLUDED.origin_countries END,
                genre_ids = CASE WHEN 'genres' = ANY(media_items.locked_fields) THEN media_items.genre_ids ELSE EXCLUDED.genre_ids END,
                pinyin_initials = CASE WHEN 'title' = ANY(media_items.locked_fields) THEN media_items.pinyin_initials ELSE EXCLUDED.pinyin_initials END,
                pinyin_full = CASE WHEN 'title' = ANY(media_items.locked_fields) THEN media_items.pinyin_full ELSE EXCLUDED.pinyin_full END,
                rating_tmdb = COALESCE(EXCLUDED.rating_tmdb, media_items.rating_tmdb),
                imdb_id = COALESCE(EXCLUDED.imdb_id, media_items.imdb_id),
                douban_id = COALESCE(EXCLUDED.douban_id, media_items.douban_id),
                bangumi_id = COALESCE(EXCLUDED.bangumi_id, media_items.bangumi_id),
                rating_community = COALESCE(EXCLUDED.rating_tmdb, media_items.rating_community),
                metadata_json = CASE
                    WHEN NULLIF(EXCLUDED.metadata_json->>'logo_sha', '') IS NULL
                         AND NULLIF(media_items.metadata_json->>'logo_sha', '') IS NOT NULL
                    THEN EXCLUDED.metadata_json || jsonb_build_object('logo_sha', media_items.metadata_json->'logo_sha')
                    ELSE EXCLUDED.metadata_json
                END,
                updated_at = now()
            RETURNING id, library_id, media_kind, media_source, media_external_id,
                      title, original_title, release_year, content_rating, overview,
                      poster_path, backdrop_path, origin_countries, genre_ids,
                      pinyin_initials, pinyin_full, rating_douban, rating_tmdb,
                      imdb_id, douban_id, bangumi_id, rating_imdb, rating_community,
                      locked_fields, manual_image_types, metadata_json, created_at, updated_at
            ",
        )
        .bind(params.library_id)
        .bind(params.media_kind)
        .bind(params.media_source)
        .bind(params.media_external_id)
        .bind(params.title)
        .bind(params.original_title)
        .bind(params.release_year)
        .bind(params.content_rating)
        .bind(params.overview)
        .bind(params.poster_path)
        .bind(params.backdrop_path)
        .bind(params.origin_countries)
        .bind(params.genre_ids)
        .bind(params.pinyin_initials)
        .bind(params.pinyin_full)
        .bind(params.rating_tmdb)
        .bind(params.imdb_id)
        .bind(params.metadata_json)
        .bind(params.douban_id)
        .bind(params.bangumi_id)
        .fetch_one(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Upserts a `media_seasons` record.
    pub async fn upsert_season_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_item_id: Uuid,
        season_number: i32,
        title: Option<&str>,
        episode_count: i32,
        overview: Option<&str>,
        poster_path: Option<&str>,
    ) -> Result<MediaSeasonRecord, DbError> {
        let row = sqlx::query_as::<_, MediaSeasonRecord>(
            r"
            INSERT INTO media_seasons (media_item_id, season_number, title, episode_count, overview, poster_path)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (media_item_id, season_number) DO UPDATE
            SET title = COALESCE(EXCLUDED.title, media_seasons.title),
                episode_count = GREATEST(EXCLUDED.episode_count, media_seasons.episode_count),
                overview = COALESCE(EXCLUDED.overview, media_seasons.overview),
                poster_path = COALESCE(EXCLUDED.poster_path, media_seasons.poster_path)
            RETURNING id, media_item_id, season_number, title, episode_count, overview, poster_path
            ",
        )
        .bind(media_item_id)
        .bind(season_number)
        .bind(title)
        .bind(episode_count)
        .bind(overview)
        .bind(poster_path)
        .fetch_one(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Upserts a `media_episodes` record.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_episode_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_item_id: Uuid,
        season_id: Uuid,
        season_number: i32,
        episode_number: i32,
        title: Option<&str>,
        air_date: Option<Date>,
        runtime_sec: Option<i32>,
        overview: Option<&str>,
        still_path: Option<&str>,
    ) -> Result<MediaEpisodeRecord, DbError> {
        let row = sqlx::query_as::<_, MediaEpisodeRecord>(
            r"
            INSERT INTO media_episodes (
                media_item_id, season_id, season_number, episode_number,
                title, air_date, runtime_sec, overview, still_path
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (media_item_id, season_number, episode_number) DO UPDATE
            SET season_id = EXCLUDED.season_id,
                title = COALESCE(EXCLUDED.title, media_episodes.title),
                air_date = COALESCE(EXCLUDED.air_date, media_episodes.air_date),
                runtime_sec = COALESCE(EXCLUDED.runtime_sec, media_episodes.runtime_sec),
                overview = COALESCE(EXCLUDED.overview, media_episodes.overview),
                still_path = COALESCE(EXCLUDED.still_path, media_episodes.still_path)
            RETURNING id, media_item_id, season_id, season_number, episode_number,
                      title, air_date, runtime_sec, overview, still_path
            ",
        )
        .bind(media_item_id)
        .bind(season_id)
        .bind(season_number)
        .bind(episode_number)
        .bind(title)
        .bind(air_date)
        .bind(runtime_sec)
        .bind(overview)
        .bind(still_path)
        .fetch_one(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Returns currently active files occupying `(media_item_id, episode_id, version_slot)`.
    pub async fn find_current_files_for_slot_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_item_id: Uuid,
        episode_id: Option<Uuid>,
        version_slot: &str,
    ) -> Result<Vec<MediaFileRecord>, DbError> {
        let rows = sqlx::query_as::<_, MediaFileRecord>(
            r"
            SELECT id, media_item_id, episode_id, storage_node_id, local_or_strm_path,
                   size_bytes, washing_score, manual_locked, is_duplicate_candidate,
                   spec_tags, sha1, duration_ms, probe_status, is_current, version_slot,
                   companion_files, created_at, updated_at
            FROM media_files
            WHERE media_item_id = $1
              AND episode_id IS NOT DISTINCT FROM $2
              AND version_slot = $3
              AND is_current = TRUE
            ORDER BY created_at DESC
            ",
        )
        .bind(media_item_id)
        .bind(episode_id)
        .bind(version_slot)
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows)
    }

    /// Marks an existing file as superseded when a higher-scoring washing candidate wins.
    pub async fn mark_file_superseded_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_file_id: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE media_files SET is_current = FALSE, updated_at = now() WHERE id = $1")
            .bind(media_file_id)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Points a file that lost its drive node at `node_id`. A `.strm` beside it stays its path.
    pub async fn relink_media_file_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_file_id: Uuid,
        node_id: Uuid,
        drive_path: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE media_files SET storage_node_id = $2, updated_at = now(), \
                 local_or_strm_path = CASE WHEN local_or_strm_path LIKE '115://%' \
                     THEN $3 ELSE local_or_strm_path END \
             WHERE id = $1",
        )
        .bind(media_file_id)
        .bind(node_id)
        .bind(drive_path)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Lets every viewer of `from` go on where they were in `to`, the version replacing it.
    pub async fn carry_progress_tx(
        tx: &mut Transaction<'_, Postgres>,
        from: Uuid,
        to: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO playback_progress AS mine
                (user_id, media_file_id, position_ms, duration_ms, is_played, last_client, updated_at)
            SELECT user_id, $2, position_ms, duration_ms, is_played, last_client, updated_at
            FROM playback_progress WHERE media_file_id = $1
            ON CONFLICT (user_id, media_file_id) DO UPDATE
            SET position_ms = EXCLUDED.position_ms, duration_ms = EXCLUDED.duration_ms,
                is_played = EXCLUDED.is_played, last_client = EXCLUDED.last_client,
                updated_at = EXCLUDED.updated_at
            WHERE mine.updated_at < EXCLUDED.updated_at
            ",
        )
        .bind(from)
        .bind(to)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// The work of one library with this external id.
    pub async fn find_library_item(
        pool: &PgPool,
        library_id: Uuid,
        media_source: &str,
        media_external_id: &str,
    ) -> Result<Option<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM media_items
             WHERE library_id = $1 AND media_source = $2 AND media_external_id = $3",
        )
        .bind(library_id)
        .bind(media_source)
        .bind(media_external_id)
        .fetch_optional(pool)
        .await?)
    }

    /// Inserts or updates a `media_files` row inside a transaction.
    pub async fn insert_media_file_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: UpsertMediaFileParams<'_>,
    ) -> Result<MediaFileRecord, DbError> {
        let id = params.id.unwrap_or_else(Uuid::now_v7);
        let row = sqlx::query_as::<_, MediaFileRecord>(
            r"
            INSERT INTO media_files (
                id, media_item_id, episode_id, storage_node_id, local_or_strm_path,
                size_bytes, washing_score, is_duplicate_candidate, spec_tags, sha1,
                probe_status, is_current, version_slot, companion_files
            )
            VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9, $10,
                'pending', TRUE, $11, $12
            )
            RETURNING id, media_item_id, episode_id, storage_node_id, local_or_strm_path,
                      size_bytes, washing_score, manual_locked, is_duplicate_candidate,
                      spec_tags, sha1, duration_ms, probe_status, is_current, version_slot,
                      companion_files, created_at, updated_at
            ",
        )
        .bind(id)
        .bind(params.media_item_id)
        .bind(params.episode_id)
        .bind(params.storage_node_id)
        .bind(params.local_or_strm_path)
        .bind(params.size_bytes)
        .bind(params.washing_score)
        .bind(params.is_duplicate_candidate)
        .bind(params.spec_tags)
        .bind(params.sha1)
        .bind(params.version_slot)
        .bind(params.companion_files)
        .fetch_one(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Fetches a single `media_files` record by ID.
    pub async fn get_media_file(
        pool: &PgPool,
        file_id: Uuid,
    ) -> Result<Option<MediaFileRecord>, DbError> {
        let row = sqlx::query_as::<_, MediaFileRecord>(
            r"
            SELECT id, media_item_id, episode_id, storage_node_id, local_or_strm_path,
                   size_bytes, washing_score, manual_locked, is_duplicate_candidate,
                   spec_tags, sha1, duration_ms, probe_status, is_current, version_slot,
                   companion_files, created_at, updated_at
            FROM media_files
            WHERE id = $1
            ",
        )
        .bind(file_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// A readable name for what `scope` covers, such as `某剧 第 1 季` or `某剧 S01E03 · a.mkv`;
    /// `None` when the work is gone.
    pub async fn delete_scope_label(
        pool: &PgPool,
        scope: &MediaDeleteScope,
    ) -> Result<Option<String>, DbError> {
        let (season, episode, file) = match *scope {
            MediaDeleteScope::Item { .. } => (None, None, None),
            MediaDeleteScope::Season { season_id, .. } => (Some(season_id), None, None),
            MediaDeleteScope::Episode { episode_id, .. } => (None, Some(episode_id), None),
            MediaDeleteScope::File { file_id, .. } => (None, None, Some(file_id)),
        };
        let row: Option<LabelRow> = sqlx::query_as(
            r"
            SELECT i.title, s.season_number, e.episode_number, f.local_or_strm_path
            FROM media_items i
            LEFT JOIN media_files f ON f.id = $4 AND f.media_item_id = i.id
            LEFT JOIN media_episodes e ON e.media_item_id = i.id AND e.id = COALESCE($3, f.episode_id)
            LEFT JOIN media_seasons s ON s.media_item_id = i.id AND s.id = COALESCE($2, e.season_id)
            WHERE i.id = $1
            ",
        )
        .bind(scope.media_item_id())
        .bind(season)
        .bind(episode)
        .bind(file)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|(title, season, episode, path)| {
            delete_label(&title, season, episode, path.as_deref())
        }))
    }

    /// Resolves an Emby target ID without falling back to a different scope.
    pub async fn resolve_delete_scope(
        pool: &PgPool,
        target_id: Uuid,
    ) -> Result<Option<MediaDeleteScope>, DbError> {
        let row = sqlx::query_as::<_, (String, Uuid, Uuid)>(r"
            SELECT 'item', id, library_id FROM media_items WHERE id = $1
            UNION ALL SELECT 'season', i.id, i.library_id FROM media_seasons s JOIN media_items i ON i.id = s.media_item_id WHERE s.id = $1
            UNION ALL SELECT 'episode', i.id, i.library_id FROM media_episodes e JOIN media_items i ON i.id = e.media_item_id WHERE e.id = $1
            UNION ALL SELECT 'file', i.id, i.library_id FROM media_files f JOIN media_items i ON i.id = f.media_item_id WHERE f.id = $1
            LIMIT 1
        ").bind(target_id).fetch_optional(pool).await?;
        Ok(
            row.map(|(kind, media_item_id, library_id)| match kind.as_str() {
                "season" => MediaDeleteScope::Season {
                    media_item_id,
                    season_id: target_id,
                    library_id,
                },
                "episode" => MediaDeleteScope::Episode {
                    media_item_id,
                    episode_id: target_id,
                    library_id,
                },
                "file" => MediaDeleteScope::File {
                    media_item_id,
                    file_id: target_id,
                    library_id,
                },
                _ => MediaDeleteScope::Item {
                    media_item_id,
                    library_id,
                },
            }),
        )
    }

    /// Resolves `(id, library_id, title)` for existing items in the caller's requested order.
    pub async fn list_delete_targets_by_ids(
        pool: &PgPool,
        ids: &[Uuid],
    ) -> Result<Vec<(Uuid, Uuid, String)>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(Uuid, Uuid, String)> =
            sqlx::query_as("SELECT id, library_id, title FROM media_items WHERE id = ANY($1)")
                .bind(ids)
                .fetch_all(pool)
                .await?;
        let by_id: std::collections::HashMap<Uuid, (Uuid, Uuid, String)> =
            rows.into_iter().map(|row| (row.0, row)).collect();
        Ok(ids.iter().filter_map(|id| by_id.get(id).cloned()).collect())
    }

    /// Lists the current and superseded files included in the delete scope.
    pub async fn list_delete_target_files(
        pool: &PgPool,
        scope: &MediaDeleteScope,
    ) -> Result<Vec<MediaDeleteFileRow>, DbError> {
        let (kind, target) = scope.selector();
        Ok(sqlx::query_as(r"
            SELECT f.id AS media_file_id, f.media_item_id, f.episode_id, i.library_id,
                   l.root_path AS library_root_path, l.name AS library_name, i.media_kind,
                   f.local_or_strm_path, f.storage_node_id, n.account_id,
                   a.driver_type AS account_driver_type, n.remote_id,
                   COALESCE(n.is_zero_byte_share, FALSE) AS is_zero_byte_share,
                   n.share_code
            FROM media_files f JOIN media_items i ON i.id = f.media_item_id JOIN libraries l ON l.id = i.library_id
            LEFT JOIN media_episodes e ON e.id = f.episode_id
            LEFT JOIN storage_nodes n ON n.id = f.storage_node_id AND NOT n.is_dir
            LEFT JOIN storage_accounts a ON a.id = n.account_id
            WHERE i.id = $1 AND i.library_id = $2 AND CASE $3::text
                WHEN 'item' THEN TRUE WHEN 'season' THEN e.season_id = $4
                WHEN 'episode' THEN f.episode_id = $4 WHEN 'file' THEN f.id = $4 END
            ORDER BY f.id
        ").bind(scope.media_item_id()).bind(scope.library_id()).bind(kind).bind(target).fetch_all(pool).await?)
    }

    /// Counts physical versions outside the deletion set within the same work.
    pub async fn count_remaining_files_for_item(
        pool: &PgPool,
        item: Uuid,
        excluded: &[Uuid],
    ) -> Result<i64, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM media_files WHERE media_item_id = $1 AND id <> ALL($2)",
        )
        .bind(item)
        .bind(excluded)
        .fetch_one(pool)
        .await?)
    }

    /// Collects cached art candidates; actual removal still requires a global reference check.
    pub async fn collect_candidate_image_shas(
        pool: &PgPool,
        scope: &MediaDeleteScope,
        deleting_whole_work: bool,
    ) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT DISTINCT sha FROM (
                SELECT poster_path AS sha FROM media_items WHERE id = $1 AND $2
                UNION ALL SELECT backdrop_path FROM media_items WHERE id = $1 AND $2
                UNION ALL SELECT metadata_json->>'logo_sha' FROM media_items WHERE id = $1 AND $2
                UNION ALL SELECT poster_path FROM media_seasons WHERE media_item_id = $1
                UNION ALL SELECT still_path FROM media_episodes WHERE media_item_id = $1
            ) candidates WHERE sha ~ '^[0-9a-f]{64}$'
        ",
        )
        .bind(scope.media_item_id())
        .bind(deleting_whole_work)
        .fetch_all(pool)
        .await?)
    }

    /// Finds local media or sidecars another indexed file still uses.
    pub async fn local_paths_used_by_other_files(
        pool: &PgPool,
        excluded: &[Uuid],
        paths: &[String],
    ) -> Result<HashSet<String>, DbError> {
        let rows = sqlx::query_scalar(r"
            SELECT local_or_strm_path FROM media_files WHERE id <> ALL($1) AND local_or_strm_path = ANY($2)
            UNION SELECT local_path FROM media_subtitles WHERE media_file_id <> ALL($1) AND local_path = ANY($2)
        ").bind(excluded).bind(paths).fetch_all(pool).await?;
        Ok(rows.into_iter().collect())
    }

    /// Finds owned 115 resources another indexed file still uses on the same origin account.
    pub async fn remote_ids_used_by_other_files(
        pool: &PgPool,
        excluded: &[Uuid],
        account_id: Uuid,
        ids: &[String],
    ) -> Result<HashSet<String>, DbError> {
        let rows = sqlx::query_scalar(r"
            SELECT n.remote_id FROM media_files f JOIN storage_nodes n ON n.id = f.storage_node_id
            WHERE n.account_id = $2 AND f.id <> ALL($1) AND n.remote_id = ANY($3)
            UNION SELECT s.remote_id FROM media_subtitles s JOIN media_files f ON f.id = s.media_file_id
                JOIN storage_nodes n ON n.id = f.storage_node_id
            WHERE n.account_id = $2 AND f.id <> ALL($1) AND s.remote_id = ANY($3)
        ").bind(excluded).bind(account_id).bind(ids).fetch_all(pool).await?;
        Ok(rows.into_iter().collect())
    }

    /// Removes exactly the snapshot files and their unreferenced dependent records. `remember`
    /// notes the share files among them as deleted by the user.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_media_delete(
        pool: &PgPool,
        scope: &MediaDeleteScope,
        file_ids: &[Uuid],
        log_ids: &[Uuid],
        storage_node_ids: &[Uuid],
        deleted_cloud_dirs: &[(Uuid, Vec<String>)],
        candidate_image_shas: &[String],
        remember: bool,
    ) -> Result<(u64, Vec<String>), DbError> {
        let mut tx = pool.begin().await?;
        let item = scope.media_item_id();
        let item_present: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM media_items WHERE id = $1 AND library_id = $2 FOR UPDATE",
        )
        .bind(item)
        .bind(scope.library_id())
        .fetch_optional(&mut *tx)
        .await?;
        if item_present.is_none() {
            return Err(DbError::NotFound("媒体已不存在".into()));
        }
        let mut logs =
            sqlx::query("DELETE FROM organize_logs WHERE id = ANY($1) OR media_file_id = ANY($2)")
                .bind(log_ids)
                .bind(file_ids)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        let removed_episodes: Vec<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>("DELETE FROM media_files WHERE media_item_id = $1 AND id = ANY($2) RETURNING episode_id")
            .bind(item).bind(file_ids).fetch_all(&mut *tx).await?.into_iter().flatten().collect();
        let (kind, id) = scope.selector();
        // Do not cascade into files added after the snapshot. Only remove metadata with no files left.
        let removed_seasons: Vec<Uuid> = sqlx::query_scalar(
            r"
            DELETE FROM media_episodes e WHERE e.media_item_id = $1
            AND (e.id = ANY($2) OR CASE $3::text WHEN 'item' THEN TRUE
                WHEN 'season' THEN e.season_id = $4 WHEN 'episode' THEN e.id = $4 ELSE FALSE END)
            AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.episode_id = e.id)
            RETURNING e.season_id
        ",
        )
        .bind(item)
        .bind(&removed_episodes)
        .bind(kind)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            r"
            DELETE FROM media_seasons s WHERE s.media_item_id = $1
            AND (s.id = ANY($2) OR $3 = 'item' OR ($3 = 'season' AND s.id = $4))
            AND NOT EXISTS (SELECT 1 FROM media_episodes e WHERE e.season_id = s.id)
        ",
        )
        .bind(item)
        .bind(&removed_seasons)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM media_files WHERE media_item_id = $1)",
        )
        .bind(item)
        .fetch_one(&mut *tx)
        .await?
        {
            logs += sqlx::query("DELETE FROM organize_logs WHERE media_item_id = $1")
                .bind(item)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            sqlx::query("DELETE FROM media_items WHERE id = $1")
                .bind(item)
                .execute(&mut *tx)
                .await?;
        }
        Self::unpin_borrowed_copies(&mut tx, file_ids).await?;
        if remember {
            Self::remember_deleted_share_files(&mut tx, storage_node_ids).await?;
        }
        let deleted_nodes: Vec<(Uuid, Option<String>)> = sqlx::query_as(
            r"
            DELETE FROM storage_nodes n WHERE n.id = ANY($1) AND NOT n.is_dir
              AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
              AND NOT EXISTS (SELECT 1 FROM storage_nodes child WHERE child.parent_node_id = n.id)
            RETURNING n.account_id, n.share_code
        ",
        )
        .bind(storage_node_ids)
        .fetch_all(&mut *tx)
        .await?;
        Self::delete_orphan_share_links(&mut tx, &deleted_nodes).await?;
        for (account, dirs) in deleted_cloud_dirs {
            for cid in dirs {
                sqlx::query(r"
                    DELETE FROM storage_nodes n WHERE n.account_id = $1 AND n.remote_id = $2 AND n.is_dir
                      AND NOT EXISTS (SELECT 1 FROM storage_nodes child WHERE child.parent_node_id = n.id)
                      AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
                ").bind(account).bind(cid).execute(&mut *tx).await?;
            }
        }
        let shas = Self::purge_unreferenced_image_assets(&mut tx, candidate_image_shas).await?;
        tx.commit().await?;
        Ok((logs, shas))
    }

    /// Notes the share files among `node_ids`, so that ingesting their share again skips them.
    async fn remember_deleted_share_files(
        tx: &mut Transaction<'_, Postgres>,
        node_ids: &[Uuid],
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO deleted_share_files (share_code, remote_id, size_bytes, sha1)
            SELECT DISTINCT ON (share_code, remote_id)
                   share_code, remote_id, size_bytes, NULLIF(btrim(sha1), '')
            FROM storage_nodes
            WHERE id = ANY($1) AND is_zero_byte_share AND NOT is_dir AND share_code IS NOT NULL
            ON CONFLICT (share_code, remote_id) DO UPDATE
            SET size_bytes = EXCLUDED.size_bytes, sha1 = EXCLUDED.sha1, deleted_at = now()
            ",
        )
        .bind(node_ids)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Unpins temporary borrowed copies so the next 10-minute borrow sweep deletes the 115 copy
    /// from `Meridian 临时播放` and removes the row.
    async fn unpin_borrowed_copies(
        tx: &mut Transaction<'_, Postgres>,
        file_ids: &[Uuid],
    ) -> Result<(), DbError> {
        if !file_ids.is_empty() {
            sqlx::query(
                "UPDATE borrowed_copies SET media_file_id = NULL, last_used_at = to_timestamp(0) \
                 WHERE media_file_id = ANY($1)",
            )
            .bind(file_ids)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    async fn delete_orphan_share_links(
        tx: &mut Transaction<'_, Postgres>,
        deleted_nodes: &[(Uuid, Option<String>)],
    ) -> Result<(), DbError> {
        let orphan_shares: std::collections::BTreeSet<(Uuid, &str)> = deleted_nodes
            .iter()
            .filter_map(|(account_id, share_code)| Some((*account_id, share_code.as_deref()?)))
            .collect();
        for (account_id, share_code) in orphan_shares {
            sqlx::query(
                r"
                DELETE FROM share_links l
                WHERE l.account_id = $1 AND l.share_code = $2
                  AND NOT EXISTS (SELECT 1 FROM storage_nodes n
                                  WHERE n.account_id = l.account_id AND n.share_code = l.share_code)
                ",
            )
            .bind(account_id)
            .bind(share_code)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    async fn purge_unreferenced_image_assets(
        tx: &mut Transaction<'_, Postgres>,
        candidate_image_shas: &[String],
    ) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(r"
            WITH removed AS (
                DELETE FROM media_image_assets a WHERE a.sha256_hex::text = ANY($1)
                  AND NOT EXISTS (SELECT 1 FROM media_items WHERE a.sha256_hex::text IN (poster_path, backdrop_path))
                  AND NOT EXISTS (SELECT 1 FROM media_items WHERE metadata_json->>'logo_sha' = a.sha256_hex::text)
                  AND NOT EXISTS (SELECT 1 FROM media_seasons WHERE poster_path = a.sha256_hex::text)
                  AND NOT EXISTS (SELECT 1 FROM media_episodes WHERE still_path = a.sha256_hex::text)
                  AND NOT EXISTS (SELECT 1 FROM libraries WHERE cover_sha256 = a.sha256_hex)
                  AND NOT EXISTS (SELECT 1 FROM subscriptions WHERE poster_path = a.sha256_hex::text)
                  AND NOT EXISTS (SELECT 1 FROM media_requests WHERE poster_path = a.sha256_hex::text)
                RETURNING sha256_hex::text AS sha
            ) SELECT DISTINCT sha FROM removed
        ").bind(candidate_image_shas).fetch_all(&mut **tx).await?)
    }

    /// Deletes a `media_files` row, then the episode, seasons and work it leaves without any file,
    /// so a wrong identification does not linger as an empty entry in the library.
    pub async fn delete_media_file_and_orphans(
        pool: &PgPool,
        file_id: Uuid,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let removed: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "DELETE FROM media_files WHERE id = $1 RETURNING media_item_id, episode_id",
        )
        .bind(file_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((item_id, episode_id)) = removed {
            sqlx::query(
                r"
                DELETE FROM media_episodes e
                WHERE e.id = $1
                  AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.episode_id = e.id)
                ",
            )
            .bind(episode_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r"
                DELETE FROM media_seasons s
                WHERE s.media_item_id = $1
                  AND NOT EXISTS (SELECT 1 FROM media_episodes e WHERE e.season_id = s.id)
                ",
            )
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r"
                DELETE FROM media_items i
                WHERE i.id = $1
                  AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.media_item_id = i.id)
                ",
            )
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Reads cached ffprobe result by `(sha1, size_bytes)`.
    pub async fn get_probe_cache(
        pool: &PgPool,
        sha1: &str,
        size_bytes: i64,
    ) -> Result<Option<ProbeCacheRecord>, DbError> {
        let row = sqlx::query_as::<_, ProbeCacheRecord>(
            r"
            SELECT sha1, size_bytes, container_format, duration_ms, bit_rate,
                   streams_json, chapters_json, raw_ffprobe_json, probed_at
            FROM media_probe_cache
            WHERE sha1 = $1 AND size_bytes = $2
            ",
        )
        .bind(sha1)
        .bind(size_bytes)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Stores ffprobe output into `media_probe_cache`.
    #[allow(clippy::too_many_arguments)]
    pub async fn put_probe_cache(
        pool: &PgPool,
        sha1: &str,
        size_bytes: i64,
        container_format: Option<&str>,
        duration_ms: Option<i64>,
        bit_rate: Option<i64>,
        streams_json: &Value,
        chapters_json: &Value,
        raw_ffprobe_json: &Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO media_probe_cache (
                sha1, size_bytes, container_format, duration_ms, bit_rate,
                streams_json, chapters_json, raw_ffprobe_json
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (sha1, size_bytes) DO UPDATE
            SET container_format = EXCLUDED.container_format,
                duration_ms = EXCLUDED.duration_ms,
                bit_rate = EXCLUDED.bit_rate,
                streams_json = EXCLUDED.streams_json,
                chapters_json = EXCLUDED.chapters_json,
                raw_ffprobe_json = EXCLUDED.raw_ffprobe_json,
                probed_at = now()
            ",
        )
        .bind(sha1)
        .bind(size_bytes)
        .bind(container_format)
        .bind(duration_ms)
        .bind(bit_rate)
        .bind(streams_json)
        .bind(chapters_json)
        .bind(raw_ffprobe_json)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Atomically replaces normalized `media_streams` rows and marks `media_files` probed.
    #[allow(clippy::too_many_lines)] // One typed SQL array per stream column.
    pub async fn replace_media_streams(
        pool: &PgPool,
        media_file_id: Uuid,
        duration_ms: Option<i64>,
        spec_patch: &Value,
        streams: &[NewMediaStreamInput],
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM media_streams WHERE media_file_id = $1")
            .bind(media_file_id)
            .execute(&mut *tx)
            .await?;

        if !streams.is_empty() {
            sqlx::query(
                r"
                INSERT INTO media_streams (
                    media_file_id, stream_index, stream_type, codec_name, codec_profile,
                    language, title, width, height, frame_rate, bit_depth, color_transfer,
                    dynamic_range, dv_profile, channels, channel_layout, is_default,
                    is_forced, is_text_subtitle, bit_rate, sample_rate, pixel_format,
                    codec_level, aspect_ratio, color_space, color_primaries, is_interlaced
                )
                SELECT $1, stream.*
                FROM UNNEST(
                    $2::int[], $3::text[], $4::text[], $5::text[],
                    $6::text[], $7::text[], $8::int[], $9::int[],
                    $10::real[], $11::smallint[], $12::text[], $13::text[],
                    $14::smallint[], $15::smallint[], $16::text[], $17::bool[],
                    $18::bool[], $19::bool[], $20::bigint[], $21::int[],
                    $22::text[], $23::int[], $24::text[], $25::text[],
                    $26::text[], $27::bool[]
                ) AS stream
                ",
            )
            .bind(media_file_id)
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.stream_index)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| &stream.stream_type)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| &stream.codec_name)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.codec_profile.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.language.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.title.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.width)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.height)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.frame_rate)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.bit_depth)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.color_transfer.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.dynamic_range.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.dv_profile)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.channels)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.channel_layout.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.is_default)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.is_forced)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.is_text_subtitle)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.bit_rate)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.sample_rate)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.pixel_format.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.codec_level)
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.aspect_ratio.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.color_space.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.color_primaries.as_deref())
                    .collect::<Vec<_>>(),
            )
            .bind(
                streams
                    .iter()
                    .map(|stream| stream.details.is_interlaced)
                    .collect::<Vec<_>>(),
            )
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            r"
            UPDATE media_files
            SET duration_ms = COALESCE($2, duration_ms),
                probe_status = 'probed',
                spec_tags = spec_tags || $3,
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(media_file_id)
        .bind(duration_ms)
        .bind(spec_patch)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Current files still waiting for ffprobe, newest first.
    pub async fn list_pending_probe_files(pool: &PgPool) -> Result<Vec<PendingProbeFile>, DbError> {
        Ok(
            sqlx::query_as::<_, PendingProbeFile>(pending_probe_select!("", "mf.created_at DESC"))
                .fetch_all(pool)
                .await?,
        )
    }

    /// Pending files restricted to `file_ids`, ordered from earliest to latest.
    pub async fn list_pending_probe_files_by_ids(
        pool: &PgPool,
        file_ids: &[Uuid],
    ) -> Result<Vec<PendingProbeFile>, DbError> {
        if file_ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_as::<_, PendingProbeFile>(pending_probe_select!(
            "mf.id = ANY($1) AND",
            "mf.created_at ASC, mf.id ASC"
        ))
        .bind(file_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Aggregate probe status counts for current media files.
    pub async fn probe_queue_stats(pool: &PgPool) -> Result<ProbeQueueStats, DbError> {
        let stats = sqlx::query_as::<_, ProbeQueueStats>(
            r"
            SELECT
                COUNT(*) FILTER (
                    WHERE mf.probe_status = 'pending'
                      AND (NOT coalesce(sn.is_zero_byte_share, false) OR coalesce(sn.share_valid, true))
                ) AS pending_total,
                COUNT(*) FILTER (
                    WHERE mf.probe_status = 'pending'
                      AND coalesce(sn.is_zero_byte_share, false)
                      AND coalesce(sn.share_valid, true)
                ) AS pending_shares,
                COUNT(*) FILTER (WHERE mf.probe_status = 'probed') AS probed_total,
                COUNT(*) FILTER (WHERE mf.probe_status = 'failed') AS failed_total
            FROM media_files mf
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            WHERE mf.is_current = TRUE
            ",
        )
        .fetch_one(pool)
        .await?;
        Ok(stats)
    }

    /// Puts every failed current file back in the probe queue.
    pub async fn requeue_failed_probes(pool: &PgPool) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE media_files SET probe_status = 'pending', updated_at = now()
            WHERE probe_status = 'failed' AND is_current
            ",
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Marks `probe_status = 'failed'` when probing could not finish cleanly.
    pub async fn mark_probe_failed(pool: &PgPool, media_file_id: Uuid) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE media_files SET probe_status = 'failed', updated_at = now() WHERE id = $1",
        )
        .bind(media_file_id)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Looks up a cached image asset by original upstream `source_url` and notes the use, so a
    /// cleanup leaves it alone until whoever asked has stored the reference.
    pub async fn get_image_asset_by_source(
        pool: &PgPool,
        source_url: &str,
    ) -> Result<Option<ImageAssetRecord>, DbError> {
        let row = sqlx::query_as::<_, ImageAssetRecord>(
            r"
            UPDATE media_image_assets SET last_accessed_at = now()
            WHERE source_url = $1
            RETURNING id, source_url, sha256_hex, mime_type, orig_width, orig_height,
                      prewarmed_widths, thumbhash, last_accessed_at, created_at
            ",
        )
        .bind(source_url)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// [`Self::get_image_asset_by_source`] for a batch of upstream URLs.
    pub async fn list_image_assets_by_sources(
        pool: &PgPool,
        urls: &[String],
    ) -> Result<HashMap<String, ImageAssetRecord>, DbError> {
        if urls.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, ImageAssetRecord>(
            "UPDATE media_image_assets SET last_accessed_at = now() WHERE source_url = ANY($1)
             RETURNING id, source_url, sha256_hex, mime_type, orig_width, orig_height,
                       prewarmed_widths, thumbhash, last_accessed_at, created_at",
        )
        .bind(urls)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.source_url.clone(), row))
            .collect())
    }

    /// Looks up a cached image asset by content `sha256_hex`.
    pub async fn get_image_asset_by_sha256(
        pool: &PgPool,
        sha256_hex: &str,
    ) -> Result<Option<ImageAssetRecord>, DbError> {
        let row = sqlx::query_as::<_, ImageAssetRecord>(
            r"
            SELECT id, source_url, sha256_hex, mime_type, orig_width, orig_height,
                   prewarmed_widths, thumbhash, last_accessed_at, created_at
            FROM media_image_assets
            WHERE sha256_hex = $1
            ORDER BY created_at ASC
            LIMIT 1
            ",
        )
        .bind(sha256_hex)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Upserts a deduplicated image asset entry.
    pub async fn upsert_image_asset(
        pool: &PgPool,
        source_url: &str,
        sha256_hex: &str,
        mime_type: &str,
        orig_width: Option<i32>,
        orig_height: Option<i32>,
        prewarmed_widths: &[i32],
    ) -> Result<ImageAssetRecord, DbError> {
        let row = sqlx::query_as::<_, ImageAssetRecord>(
            r"
            INSERT INTO media_image_assets (
                source_url, sha256_hex, mime_type, orig_width, orig_height, prewarmed_widths
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (source_url) DO UPDATE
            SET sha256_hex = EXCLUDED.sha256_hex,
                mime_type = EXCLUDED.mime_type,
                orig_width = COALESCE(EXCLUDED.orig_width, media_image_assets.orig_width),
                orig_height = COALESCE(EXCLUDED.orig_height, media_image_assets.orig_height),
                prewarmed_widths = (
                    SELECT COALESCE(array_agg(DISTINCT w ORDER BY w), '{}')
                    FROM unnest(media_image_assets.prewarmed_widths || EXCLUDED.prewarmed_widths) AS w
                ),
                last_accessed_at = now()
            RETURNING id, source_url, sha256_hex, mime_type, orig_width, orig_height,
                      prewarmed_widths, thumbhash, last_accessed_at, created_at
            ",
        )
        .bind(source_url)
        .bind(sha256_hex)
        .bind(mime_type)
        .bind(orig_width)
        .bind(orig_height)
        .bind(prewarmed_widths)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Stores a Base64-encoded `ThumbHash` for every `media_image_assets` row sharing `sha256_hex`.
    pub async fn set_image_thumbhash(
        pool: &PgPool,
        sha256_hex: &str,
        thumbhash: &str,
    ) -> Result<u64, DbError> {
        let result = sqlx::query(
            r"
            UPDATE media_image_assets
            SET thumbhash = $2
            WHERE sha256_hex = $1
              AND thumbhash IS DISTINCT FROM $2
            ",
        )
        .bind(sha256_hex)
        .bind(thumbhash)
        .execute(pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Lists distinct `(sha256_hex, mime_type)` assets that do not yet have a `ThumbHash`.
    pub async fn list_image_assets_missing_thumbhash(
        pool: &PgPool,
        exclude_shas: &[String],
        limit: i64,
    ) -> Result<Vec<(String, String)>, DbError> {
        let clamped_limit = limit.clamp(1, 200);
        let rows = sqlx::query_as::<_, (String, String)>(
            r"
            SELECT sha256_hex, MIN(mime_type) AS mime_type
            FROM media_image_assets
            WHERE thumbhash IS NULL
              AND ($1::text[] = '{}' OR NOT (sha256_hex = ANY($1)))
            GROUP BY sha256_hex
            ORDER BY MAX(created_at) DESC
            LIMIT $2
            ",
        )
        .bind(exclude_shas)
        .bind(clamped_limit)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Resolves `sha256_hex -> thumbhash` in a single indexed lookup for Cinema card hydration.
    pub async fn resolve_thumbhash_map(
        pool: &PgPool,
        shas: &[String],
    ) -> Result<HashMap<String, String>, DbError> {
        let unique: Vec<String> = shas
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, (String, String)>(
            r"
            SELECT DISTINCT ON (sha256_hex) sha256_hex, thumbhash
            FROM media_image_assets
            WHERE sha256_hex = ANY($1)
              AND thumbhash IS NOT NULL
            ORDER BY sha256_hex, created_at ASC
            ",
        )
        .bind(&unique)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Searches indexed media items using PG 18 `pg_trgm` + generated pinyin `search_text` column.
    pub async fn search_media_items(
        pool: &PgPool,
        query: Option<&str>,
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
        limit: i64,
    ) -> Result<Vec<MediaSearchSummary>, DbError> {
        let clamped_limit = limit.clamp(1, 200);
        let clean_query = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let items = if let Some(ref q) = clean_query {
            let like_pattern = format!("%{q}%");
            sqlx::query_as::<_, MediaItemRecord>(
                r"
                SELECT id, library_id, media_kind, media_source, media_external_id,
                       title, original_title, release_year, content_rating, overview,
                       poster_path, backdrop_path, origin_countries, genre_ids,
                       pinyin_initials, pinyin_full, rating_douban, rating_tmdb,
                       imdb_id, douban_id, bangumi_id, rating_imdb, rating_community,
                       locked_fields, manual_image_types, metadata_json, created_at, updated_at
                FROM media_items
                WHERE ($1::uuid IS NULL OR library_id = $1)
                  AND ($2::text IS NULL OR media_kind = $2)
                  AND (search_text LIKE $3 OR search_text % $4)
                ORDER BY
                  CASE WHEN search_text LIKE $3 THEN 0 ELSE 1 END ASC,
                  similarity(search_text, $4) DESC,
                  updated_at DESC
                LIMIT $5
                ",
            )
            .bind(library_id)
            .bind(media_kind)
            .bind(&like_pattern)
            .bind(q)
            .bind(clamped_limit)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as::<_, MediaItemRecord>(
                r"
                SELECT id, library_id, media_kind, media_source, media_external_id,
                       title, original_title, release_year, content_rating, overview,
                       poster_path, backdrop_path, origin_countries, genre_ids,
                       pinyin_initials, pinyin_full, rating_douban, rating_tmdb,
                       imdb_id, douban_id, bangumi_id, rating_imdb, rating_community,
                       locked_fields, manual_image_types, metadata_json, created_at, updated_at
                FROM media_items
                WHERE ($1::uuid IS NULL OR library_id = $1)
                  AND ($2::text IS NULL OR media_kind = $2)
                ORDER BY updated_at DESC
                LIMIT $3
                ",
            )
            .bind(library_id)
            .bind(media_kind)
            .bind(clamped_limit)
            .fetch_all(pool)
            .await?
        };

        if items.is_empty() {
            return Ok(Vec::new());
        }

        let item_ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
        let file_rows = sqlx::query_as::<_, (Uuid, i64, Option<Uuid>, Option<Value>, Option<String>)>(
            r"
            SELECT media_item_id,
                   COUNT(*) AS file_count,
                   (array_agg(id ORDER BY washing_score DESC, updated_at DESC))[1] AS primary_file_id,
                   (array_agg(spec_tags ORDER BY washing_score DESC, updated_at DESC))[1] AS best_spec_tags,
                   (array_agg(probe_status ORDER BY washing_score DESC, updated_at DESC))[1] AS probe_status
            FROM media_files
            WHERE media_item_id = ANY($1) AND is_current = TRUE
            GROUP BY media_item_id
            ",
        )
        .bind(&item_ids)
        .fetch_all(pool)
        .await?;

        let mut stats_map = HashMap::with_capacity(file_rows.len());
        for (mid, count, primary_id, tags, probe) in file_rows {
            stats_map.insert(mid, (count, primary_id, tags, probe));
        }

        Ok(items
            .into_iter()
            .map(|item| {
                let (file_count, primary_file_id, best_spec_tags, probe_status) = stats_map
                    .remove(&item.id)
                    .unwrap_or((0, None, Some(json!({})), None));
                MediaSearchSummary {
                    item,
                    file_count,
                    best_spec_tags: best_spec_tags.unwrap_or_else(|| json!({})),
                    primary_file_id,
                    probe_status,
                }
            })
            .collect())
    }

    /// Loads a full media item detail with seasons, episodes, files, and streams in 5 batch queries (`I-09`).
    pub async fn get_media_item_detail(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Option<MediaItemDetail>, DbError> {
        let item = sqlx::query_as::<_, MediaItemRecord>(
            r"
            SELECT id, library_id, media_kind, media_source, media_external_id,
                   title, original_title, release_year, content_rating, overview,
                   poster_path, backdrop_path, origin_countries, genre_ids,
                   pinyin_initials, pinyin_full, rating_douban, rating_tmdb,
                   imdb_id, douban_id, bangumi_id, rating_imdb, rating_community,
                   locked_fields, manual_image_types, metadata_json, created_at, updated_at
            FROM media_items
            WHERE id = $1
            ",
        )
        .bind(media_item_id)
        .fetch_optional(pool)
        .await?;

        let Some(item) = item else {
            return Ok(None);
        };

        let seasons = sqlx::query_as::<_, MediaSeasonRecord>(
            r"
            SELECT id, media_item_id, season_number, title, episode_count, overview, poster_path
            FROM media_seasons
            WHERE media_item_id = $1
            ORDER BY season_number ASC
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;

        let episodes = sqlx::query_as::<_, MediaEpisodeRecord>(
            r"
            SELECT id, media_item_id, season_id, season_number, episode_number,
                   title, air_date, runtime_sec, overview, still_path
            FROM media_episodes
            WHERE media_item_id = $1
            ORDER BY season_number ASC, episode_number ASC
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;

        let files = sqlx::query_as::<_, MediaFileRecord>(
            r"
            SELECT id, media_item_id, episode_id, storage_node_id, local_or_strm_path,
                   size_bytes, washing_score, manual_locked, is_duplicate_candidate,
                   spec_tags, sha1, duration_ms, probe_status, is_current, version_slot,
                   companion_files, created_at, updated_at
            FROM media_files
            WHERE media_item_id = $1 AND is_current = TRUE
            ORDER BY created_at ASC
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;

        let file_ids: Vec<Uuid> = files.iter().map(|f| f.id).collect();
        let streams_by_file =
            crate::playback::PlaybackRepo::list_streams_for_files(pool, &file_ids).await?;

        Ok(Some(MediaItemDetail {
            item,
            seasons,
            episodes,
            files,
            streams_by_file,
        }))
    }

    /// Lists `TMDb` works without a recorded `logo_sha`, most recently updated first so Hero items backfill first.
    pub async fn list_works_due_for_logo(pool: &PgPool) -> Result<Vec<LogoSyncDue>, DbError> {
        let rows = sqlx::query_as::<_, LogoSyncDue>(
            r"
            SELECT media_kind, media_external_id, title, origin_countries
            FROM (
                SELECT DISTINCT ON (media_kind, media_external_id)
                       media_kind,
                       media_external_id,
                       title,
                       COALESCE(origin_countries, '{}'::text[]) AS origin_countries,
                       updated_at
                FROM media_items
                WHERE media_source = 'tmdb'
                  AND NOT (metadata_json ? 'logo_sha')
                ORDER BY media_kind, media_external_id, updated_at DESC
            ) due
            ORDER BY updated_at DESC
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Counts distinct `TMDb` works that do not yet have a recorded `logo_sha`.
    pub async fn count_works_due_for_logo(pool: &PgPool) -> Result<i64, DbError> {
        let count = sqlx::query_scalar::<_, i64>(
            r"
            SELECT COUNT(*)::bigint
            FROM (
                SELECT 1
                FROM media_items
                WHERE media_source = 'tmdb'
                  AND NOT (metadata_json ? 'logo_sha')
                GROUP BY media_kind, media_external_id
            ) due
            ",
        )
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Records the cached `ClearLogo` SHA-256 (or JSON `null` when `TMDb` has no logo) for a work.
    pub async fn set_work_logo_sha(
        pool: &PgPool,
        media_kind: &str,
        media_external_id: &str,
        logo_sha: Option<&str>,
    ) -> Result<(), DbError> {
        let value = logo_sha.map_or(Value::Null, |sha| Value::String(sha.to_owned()));
        sqlx::query(
            r"
            UPDATE media_items
            SET metadata_json = COALESCE(metadata_json, '{}'::jsonb) || jsonb_build_object('logo_sha', $3::jsonb)
            WHERE media_source = 'tmdb' AND media_kind = $1 AND media_external_id = $2
            ",
        )
        .bind(media_kind)
        .bind(media_external_id)
        .bind(value)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Lists distinct `TMDb` series with at least one season missing a poster and not yet checked.
    pub async fn list_series_due_for_season_posters(
        pool: &PgPool,
    ) -> Result<Vec<SeasonPosterSyncDue>, DbError> {
        let rows = sqlx::query_as::<_, SeasonPosterSyncDue>(
            r"
            SELECT mi.media_kind,
                   mi.media_external_id,
                   (array_agg(mi.title ORDER BY mi.updated_at DESC))[1] AS title,
                   array_agg(DISTINCT ms.season_number ORDER BY ms.season_number) AS season_numbers
            FROM media_items mi
            JOIN media_seasons ms ON ms.media_item_id = mi.id
            WHERE mi.media_source = 'tmdb'
              AND mi.media_kind IN ('tv', 'anime')
              AND NULLIF(ms.poster_path, '') IS NULL
              AND NOT (
                  CASE
                      WHEN jsonb_typeof(mi.metadata_json->'season_posters_checked') = 'array'
                          THEN mi.metadata_json->'season_posters_checked'
                      ELSE '[]'::jsonb
                  END @> to_jsonb(ms.season_number)
              )
            GROUP BY mi.media_kind, mi.media_external_id
            ORDER BY MAX(mi.updated_at) DESC
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Counts distinct `TMDb` series with unchecked seasons missing a poster.
    pub async fn count_series_due_for_season_posters(pool: &PgPool) -> Result<i64, DbError> {
        let count = sqlx::query_scalar::<_, i64>(
            r"
            SELECT COUNT(*)::bigint
            FROM (
                SELECT 1
                FROM media_items mi
                JOIN media_seasons ms ON ms.media_item_id = mi.id
                WHERE mi.media_source = 'tmdb'
                  AND mi.media_kind IN ('tv', 'anime')
                  AND NULLIF(ms.poster_path, '') IS NULL
                  AND NOT (
                      CASE
                          WHEN jsonb_typeof(mi.metadata_json->'season_posters_checked') = 'array'
                              THEN mi.metadata_json->'season_posters_checked'
                          ELSE '[]'::jsonb
                      END @> to_jsonb(ms.season_number)
                  )
                GROUP BY mi.media_kind, mi.media_external_id
            ) due
            ",
        )
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Writes missing season poster SHAs for a `TMDb` series and marks successfully checked seasons.
    pub async fn apply_series_season_posters(
        pool: &PgPool,
        media_kind: &str,
        media_external_id: &str,
        season_shas: &[(i32, Option<&str>)],
        mark_checked_seasons: &[i32],
    ) -> Result<u64, DbError> {
        let mut tx = pool.begin().await?;
        let mut updated = 0_u64;
        for (season_number, sha_opt) in season_shas {
            if let Some(sha) = sha_opt {
                let res = sqlx::query(
                    r"
                    UPDATE media_seasons ms
                    SET poster_path = $4
                    FROM media_items mi
                    WHERE ms.media_item_id = mi.id
                      AND mi.media_source = 'tmdb'
                      AND mi.media_kind = $1
                      AND mi.media_external_id = $2
                      AND ms.season_number = $3
                      AND NULLIF(ms.poster_path, '') IS NULL
                    ",
                )
                .bind(media_kind)
                .bind(media_external_id)
                .bind(*season_number)
                .bind(sha)
                .execute(&mut *tx)
                .await?;
                updated += res.rows_affected();
            }
        }
        if !mark_checked_seasons.is_empty() {
            sqlx::query(
                r"
                UPDATE media_items
                SET metadata_json = COALESCE(metadata_json, '{}'::jsonb) || jsonb_build_object(
                    'season_posters_checked',
                    (
                        SELECT COALESCE(jsonb_agg(DISTINCT val ORDER BY val), '[]'::jsonb)
                        FROM (
                            SELECT (elem.value)::int AS val
                            FROM jsonb_array_elements_text(
                                CASE
                                    WHEN jsonb_typeof(metadata_json->'season_posters_checked') = 'array'
                                        THEN metadata_json->'season_posters_checked'
                                    ELSE '[]'::jsonb
                                END
                            ) elem
                            WHERE elem.value ~ '^-?[0-9]+$'
                            UNION
                            SELECT unnest($3::int[]) AS val
                        ) merged
                    )
                )
                WHERE media_source = 'tmdb' AND media_kind = $1 AND media_external_id = $2
                ",
            )
            .bind(media_kind)
            .bind(media_external_id)
            .bind(mark_checked_seasons)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(updated)
    }

    /// Returns indexed media counts grouped by `library_id`.
    pub async fn count_stats_by_library(pool: &PgPool) -> Result<Vec<MediaLibraryStats>, DbError> {
        let rows = sqlx::query_as::<_, MediaLibraryStats>(
            r"
            SELECT library_id, COUNT(*)::bigint AS item_count
            FROM media_items
            GROUP BY library_id
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists all active cloud-backed `media_files`, or the one asked for, joined with metadata and
    /// library paths for STRM export backfill.
    pub async fn list_cloud_media_files_for_strm(
        pool: &PgPool,
        media_file_id: Option<Uuid>,
    ) -> Result<Vec<CloudMediaFileForStrm>, DbError> {
        let rows = sqlx::query_as::<_, CloudMediaFileForStrm>(
            r"
            SELECT
                mf.id AS media_file_id,
                mf.local_or_strm_path,
                sn.name AS remote_file_name,
                mi.media_kind,
                mi.media_source,
                mi.media_external_id,
                mi.title,
                mi.original_title,
                mi.release_year,
                mi.content_rating,
                mi.overview,
                mi.origin_countries,
                mi.genre_ids,
                mi.rating_tmdb,
                mi.imdb_id,
                mi.metadata_json,
                l.name AS library_name,
                l.root_path AS library_root_path,
                me.season_number AS ep_season,
                me.episode_number AS ep_episode,
                me.title AS ep_title,
                me.overview AS ep_overview,
                me.air_date AS ep_air_date,
                me.runtime_sec AS ep_runtime_sec
            FROM media_files mf
            JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            LEFT JOIN libraries l ON l.id = mi.library_id
            LEFT JOIN media_episodes me ON me.id = mf.episode_id
            WHERE mf.storage_node_id IS NOT NULL
              AND CASE WHEN $1::uuid IS NULL THEN mf.is_current ELSE mf.id = $1 END
            ORDER BY mf.created_at ASC
            ",
        )
        .bind(media_file_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Applies AI-translated Simplified Chinese fields onto an existing media work inside a transaction,
    /// strictly honoring `media_items.locked_fields` for `title` and `overview`.
    pub async fn apply_ai_translation_tx(
        tx: &mut Transaction<'_, Postgres>,
        params: &AiTranslationUpdateParams<'_>,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE media_items
            SET title = CASE
                    WHEN $2::text IS NULL OR 'title' = ANY(locked_fields) THEN title
                    ELSE $2
                END,
                pinyin_initials = CASE
                    WHEN $2::text IS NULL OR 'title' = ANY(locked_fields) THEN pinyin_initials
                    ELSE COALESCE($3, pinyin_initials)
                END,
                pinyin_full = CASE
                    WHEN $2::text IS NULL OR 'title' = ANY(locked_fields) THEN pinyin_full
                    ELSE COALESCE($4, pinyin_full)
                END,
                overview = CASE
                    WHEN $5::text IS NULL OR 'overview' = ANY(locked_fields) THEN overview
                    ELSE $5
                END,
                metadata_json = COALESCE($6, metadata_json),
                updated_at = now()
            WHERE id = $1
            ",
        )
        .bind(params.media_item_id)
        .bind(params.title)
        .bind(params.pinyin_initials)
        .bind(params.pinyin_full)
        .bind(params.overview)
        .bind(params.metadata_json)
        .execute(&mut **tx)
        .await?;

        for s in params.seasons {
            sqlx::query(
                r"
                UPDATE media_seasons
                SET title = COALESCE($3, title),
                    overview = COALESCE($4, overview)
                WHERE media_item_id = $1 AND season_number = $2
                ",
            )
            .bind(params.media_item_id)
            .bind(s.season_number)
            .bind(s.title.as_deref())
            .bind(s.overview.as_deref())
            .execute(&mut **tx)
            .await?;
        }

        for ep in params.episodes {
            sqlx::query(
                r"
                UPDATE media_episodes
                SET title = COALESCE($4, title),
                    overview = COALESCE($5, overview)
                WHERE media_item_id = $1 AND season_number = $2 AND episode_number = $3
                ",
            )
            .bind(params.media_item_id)
            .bind(ep.season_number)
            .bind(ep.episode_number)
            .bind(ep.title.as_deref())
            .bind(ep.overview.as_deref())
            .execute(&mut **tx)
            .await?;
        }

        Ok(())
    }
}

/// Season-level translated fields applied by [`MediaRepo::apply_ai_translation_tx`].
#[derive(Debug, Clone)]
pub struct AiSeasonTranslationPatch {
    pub season_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
}

/// Episode-level translated fields applied by [`MediaRepo::apply_ai_translation_tx`].
#[derive(Debug, Clone)]
pub struct AiEpisodeTranslationPatch {
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
}

/// Parameters for persisting AI-translated metadata onto an existing `media_items` hierarchy.
#[derive(Debug, Clone)]
pub struct AiTranslationUpdateParams<'a> {
    pub media_item_id: Uuid,
    pub title: Option<&'a str>,
    pub pinyin_initials: Option<&'a str>,
    pub pinyin_full: Option<&'a str>,
    pub overview: Option<&'a str>,
    pub metadata_json: Option<&'a Value>,
    pub seasons: &'a [AiSeasonTranslationPatch],
    pub episodes: &'a [AiEpisodeTranslationPatch],
}

/// Active cloud-backed file projection row used when generating `.strm` and `.nfo` files.
#[derive(Debug, Clone, FromRow)]
pub struct CloudMediaFileForStrm {
    pub media_file_id: Uuid,
    pub local_or_strm_path: String,
    pub remote_file_name: Option<String>,
    pub media_kind: String,
    pub media_source: String,
    pub media_external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub content_rating: Option<String>,
    pub overview: Option<String>,
    pub origin_countries: Vec<String>,
    pub genre_ids: Vec<i32>,
    pub rating_tmdb: Option<f32>,
    pub imdb_id: Option<String>,
    pub metadata_json: Value,
    pub library_name: Option<String>,
    pub library_root_path: Option<String>,
    pub ep_season: Option<i32>,
    pub ep_episode: Option<i32>,
    pub ep_title: Option<String>,
    pub ep_overview: Option<String>,
    pub ep_air_date: Option<Date>,
    pub ep_runtime_sec: Option<i32>,
}

/// Work title, season and episode numbers, and file path behind a delete label.
type LabelRow = (String, Option<i32>, Option<i32>, Option<String>);

/// `title`, then the season or episode, then the file name when one file is meant.
fn delete_label(
    title: &str,
    season: Option<i32>,
    episode: Option<i32>,
    path: Option<&str>,
) -> String {
    let mut label = match (season, episode) {
        (Some(s), Some(e)) => format!("{title} S{s:02}E{e:02}"),
        (Some(s), None) => format!("{title} 第 {s} 季"),
        _ => title.to_owned(),
    };
    if let Some(name) = path
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .filter(|n| !n.is_empty())
    {
        label.push_str(" · ");
        label.push_str(name);
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_labels_name_the_part_removed() {
        assert_eq!(delete_label("流浪地球2", None, None, None), "流浪地球2");
        assert_eq!(delete_label("繁花", Some(1), None, None), "繁花 第 1 季");
        assert_eq!(delete_label("繁花", Some(1), Some(3), None), "繁花 S01E03");
        assert_eq!(
            delete_label(
                "繁花",
                Some(1),
                Some(3),
                Some("115://acc/剧集/繁花/S01E03.mkv")
            ),
            "繁花 S01E03 · S01E03.mkv"
        );
        assert_eq!(
            delete_label("流浪地球2", None, None, Some("/strm/电影/流浪地球2.strm")),
            "流浪地球2 · 流浪地球2.strm"
        );
    }

    #[test]
    fn share_node_remote_id_round_trips() {
        let rid = share_node_remote_id("swabc123xyz", 3_000_000_000_000_000_001);
        assert_eq!(rid, "share:swabc123xyz:3000000000000000001");
        assert_eq!(
            parse_share_node_file_id(&rid),
            Some(3_000_000_000_000_000_001)
        );
        assert_eq!(parse_share_node_file_id("3000000000000000001"), None);
        assert_eq!(parse_share_node_file_id("share:abc:"), None);
    }

    #[tokio::test]
    #[ignore = "needs DATABASE_URL"]
    async fn logo_sync_queries_handle_empty_and_multi_country_arrays() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = PgPool::connect(&url).await.expect("connect");
        let mut tx = pool.begin().await.expect("begin");
        let lib_id: Uuid = sqlx::query_scalar(
            "INSERT INTO libraries (name, media_kind, root_path) VALUES ($1, 'movie', '/tmp/logo-test') RETURNING id",
        )
        .bind(format!("logo-test-{}", Uuid::now_v7()))
        .fetch_one(&mut *tx)
        .await
        .expect("insert library");
        for (ext_id, countries) in [("logo-empty", vec![]), ("logo-multi", vec!["JP", "US"])] {
            sqlx::query(
                "INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, title, origin_countries, metadata_json) VALUES ($1, 'movie', 'tmdb', $2, 'T', $3, '{}'::jsonb)",
            )
            .bind(lib_id)
            .bind(ext_id)
            .bind(&countries)
            .execute(&mut *tx)
            .await
            .expect("insert media item");
        }
        let rows = sqlx::query_as::<_, LogoSyncDue>(
            r"
            SELECT media_kind, media_external_id, title, origin_countries
            FROM (
                SELECT DISTINCT ON (media_kind, media_external_id)
                       media_kind,
                       media_external_id,
                       title,
                       COALESCE(origin_countries, '{}'::text[]) AS origin_countries,
                       updated_at
                FROM media_items
                WHERE library_id = $1
                  AND media_source = 'tmdb'
                  AND NOT (metadata_json ? 'logo_sha')
                ORDER BY media_kind, media_external_id, updated_at DESC
            ) due
            ORDER BY updated_at DESC
            ",
        )
        .bind(lib_id)
        .fetch_all(&mut *tx)
        .await
        .expect("logo due query");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.title == "T"));
        tx.rollback().await.expect("rollback");
    }
}
