//! Typed `PostgreSQL` repository for unified Web Cinema & Emby/Jellyfin playback,
//! progress synchronization, continue-watching feeds, next-up episodes, and direct 302 targets.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;
use crate::media::{MediaEpisodeRecord, MediaItemRecord, MediaStreamRecord};

/// Stored playback progress row in `playback_progress`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PlaybackProgressRecord {
    pub user_id: Uuid,
    pub media_file_id: Uuid,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub is_played: bool,
    pub last_client: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Playable file joined with its parent media work and 115 `storage_nodes` coordinates.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PlayableFileInfo {
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub title: String,
    pub media_kind: String,
    pub local_or_strm_path: String,
    pub size_bytes: i64,
    pub duration_ms: Option<i64>,
    pub washing_score: i32,
    pub spec_tags: Value,
    pub probe_status: String,
    pub storage_account_id: Option<Uuid>,
    pub pickcode: Option<String>,
    pub remote_id: Option<String>,
    pub remote_name: Option<String>,
    pub sha1: Option<String>,
    /// Set for 0-byte share nodes (`FR-02`): played through share direct links instead of a pickcode.
    pub share_code: Option<String>,
    pub share_receive_code: Option<String>,
    pub is_zero_byte_share: bool,
    pub share_valid: bool,
}

/// What a media file shows, for matching bullet comments (danmaku) to it.
#[derive(Debug, Clone, FromRow)]
pub struct DanmakuIdentityRow {
    pub library_id: Uuid,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
}

/// Hydrated "Continue Watching" item shared between Web Cinema and Emby `/Items/Resume`.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ContinueWatchingItem {
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating_tmdb: Option<f32>,
    pub media_file_id: Uuid,
    pub episode_id: Option<Uuid>,
    pub season_id: Option<Uuid>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub still_path: Option<String>,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub is_played: bool,
    pub is_favorite: bool,
    pub last_client: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbhash: Option<String>,
}

/// Hydrated "Next Up" unplayed episode following recent series progress.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct NextUpEpisodeItem {
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub media_kind: String,
    pub series_title: String,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub season_id: Uuid,
    pub episode_id: Uuid,
    pub season_number: i32,
    pub episode_number: i32,
    pub episode_title: Option<String>,
    pub overview: Option<String>,
    pub still_path: Option<String>,
    pub runtime_sec: Option<i32>,
    pub media_file_id: Uuid,
    pub is_favorite: bool,
    pub duration_ms: Option<i64>,
    #[serde(skip)]
    pub last_watched_at: OffsetDateTime,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbhash: Option<String>,
}

/// Cinema card item combining metadata, primary file specs, and caller's progress state.
#[derive(Debug, Clone, Serialize)]
pub struct CinemaItemCard {
    #[serde(flatten)]
    pub item: MediaItemRecord,
    pub library_name: String,
    pub file_count: i64,
    pub episode_count_indexed: i64,
    pub primary_file_id: Option<Uuid>,
    pub primary_duration_ms: Option<i64>,
    pub best_spec_tags: Value,
    pub probe_status: Option<String>,
    pub resume_file_id: Option<Uuid>,
    pub resume_position_ms: i64,
    pub resume_duration_ms: i64,
    pub unplayed_episode_count: i32,
    pub is_played: bool,
    pub is_favorite: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_thumbhash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_thumbhash: Option<String>,
}

/// A `TMDb` person as credited in some work's `metadata_json`.
#[derive(Debug, Clone, FromRow)]
pub struct CreditedPerson {
    pub name: String,
    pub profile_path: Option<String>,
}

/// Optional narrowing for [`PlaybackRepo::list_cinema_items`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CinemaItemFilters<'a> {
    /// Only items this user marked as favorite.
    pub favorites_of: Option<Uuid>,
    /// Filter by the caller’s watched state before pagination.
    pub played: Option<bool>,
    /// Only items whose `metadata_json.genres` contains this exact name.
    pub genre: Option<&'a str>,
    /// Only items crediting this `TMDb` person (cast or crew).
    pub person_tmdb_id: Option<i64>,
    /// Only films of this `TMDb` collection.
    pub collection_tmdb_id: Option<i64>,
    /// Only items released in this exact year (`Years=` in Emby).
    pub year: Option<i16>,
    /// Only items whose trimmed `content_rating` is one of these (`OfficialRatings=` in Emby).
    pub official_ratings: Option<&'a [String]>,
    /// Optional explicit sort direction override (`Some(true)` = ascending, `Some(false)` = descending).
    pub ascending: Option<bool>,
}

/// Aggregate Emby catalog counts (`GET /Items/Counts`).
#[derive(Debug, Clone, Copy, Default, FromRow)]
pub struct EmbyItemCounts {
    pub movie_count: i64,
    pub series_count: i64,
    pub episode_count: i64,
}

/// Per-library counts for Emby `CollectionFolder` (`ChildCount` / `RecursiveItemCount`).
#[derive(Debug, Clone, Copy, Default, FromRow)]
pub struct EmbyLibraryCounts {
    pub library_id: Uuid,
    pub work_count: i64,
    pub episode_count: i64,
}

/// Distinct filter facets for Emby `/Items/Filters` and `/Items/Filters2`.
#[derive(Debug, Clone, Default)]
pub struct EmbyFilterFacets {
    pub genres: Vec<String>,
    pub years: Vec<i16>,
    pub official_ratings: Vec<String>,
}

/// Genre name with the number of visible items carrying it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct GenreCount {
    pub name: String,
    pub item_count: i64,
}

/// Season record augmented with the parent series' library/backdrop/rating context.
#[derive(Debug, Clone, FromRow)]
pub struct EmbySeasonLookup {
    pub season_id: Uuid,
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub series_title: String,
    pub season_number: i32,
    pub season_title: Option<String>,
    pub overview: Option<String>,
    pub poster_path: Option<String>,
    pub episode_count: i32,
    pub series_poster_path: Option<String>,
    pub series_backdrop_path: Option<String>,
}

/// Episode record augmented with parent series/library context and best current file ID.
#[derive(Debug, Clone, FromRow)]
pub struct EmbyEpisodeLookup {
    pub episode_id: Uuid,
    pub season_id: Uuid,
    pub media_item_id: Uuid,
    pub library_id: Uuid,
    pub series_title: String,
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub runtime_sec: Option<i32>,
    pub still_path: Option<String>,
    pub series_poster_path: Option<String>,
    pub series_backdrop_path: Option<String>,
    pub primary_file_id: Option<Uuid>,
    pub duration_ms: Option<i64>,
    pub is_favorite: bool,
    pub last_played_at: Option<OffsetDateTime>,
    pub position_ms: i64,
    pub is_played: bool,
}

/// Watched and favorite status for a season's playable episodes.
#[derive(Debug, Clone, Default, FromRow)]
pub struct SeasonUserStats {
    pub playable_episodes: i32,
    pub unplayed_episodes: i32,
    pub is_played: bool,
    pub is_favorite: bool,
}

fn push_item_played_sql(qb: &mut QueryBuilder<Postgres>, user_id: Uuid) {
    qb.push(
        "CASE WHEN mi.media_kind = 'movie' THEN EXISTS (\
            SELECT 1 FROM media_files f JOIN playback_progress p ON p.media_file_id = f.id \
            WHERE f.media_item_id = mi.id AND f.is_current AND p.is_played AND p.user_id = ",
    )
    .push_bind(user_id)
    .push(
        ") ELSE (\
            SELECT COALESCE(bool_and(e.played), FALSE) FROM (\
                SELECT bool_or(COALESCE(p.is_played, FALSE)) AS played \
                FROM media_files f LEFT JOIN playback_progress p ON p.media_file_id = f.id AND p.user_id = ",
    )
    .push_bind(user_id)
    .push(
        " WHERE f.media_item_id = mi.id AND f.is_current AND f.episode_id IS NOT NULL \
                GROUP BY f.episode_id\
            ) e\
        ) END",
    );
}

#[allow(clippy::too_many_arguments)]
fn push_cinema_where(
    qb: &mut QueryBuilder<Postgres>,
    user_id: Uuid,
    allowed_library_ids: &[Uuid],
    library_id: Option<Uuid>,
    clean_kind: Option<&str>,
    clean_query: Option<&str>,
    like_pattern: Option<&str>,
    filters: CinemaItemFilters<'_>,
) {
    qb.push(" WHERE TRUE");
    if !allowed_library_ids.is_empty() {
        qb.push(" AND mi.library_id = ANY(")
            .push_bind(allowed_library_ids)
            .push(")");
    }
    if let Some(lib_id) = library_id {
        qb.push(" AND mi.library_id = ").push_bind(lib_id);
    }
    if let Some(kind) = clean_kind {
        if kind == "series" {
            qb.push(" AND mi.media_kind IN ('tv', 'anime')");
        } else {
            qb.push(" AND mi.media_kind = ").push_bind(kind);
        }
    }
    if let (Some(q), Some(like)) = (clean_query, like_pattern) {
        qb.push(" AND (mi.search_text LIKE ")
            .push_bind(like)
            .push(" OR mi.search_text % ")
            .push_bind(q)
            .push(")");
    }
    if let Some(fav_uid) = filters.favorites_of {
        qb.push(" AND EXISTS (SELECT 1 FROM user_favorites uf WHERE uf.user_id = ")
            .push_bind(fav_uid)
            .push(" AND uf.media_item_id = mi.id)");
    }
    if let Some(genre) = filters.genre {
        qb.push(" AND mi.metadata_json->'genres' ? ")
            .push_bind(genre);
    }
    if let Some(person_id) = filters.person_tmdb_id {
        qb.push(" AND (mi.metadata_json->'cast' @> jsonb_build_array(jsonb_build_object('id', ")
            .push_bind(person_id)
            .push("::bigint)) OR mi.metadata_json->'crew' @> jsonb_build_array(jsonb_build_object('id', ")
            .push_bind(person_id)
            .push("::bigint)))");
    }
    if let Some(played) = filters.played {
        qb.push(" AND ").push_bind(played).push(" = (");
        push_item_played_sql(qb, user_id);
        qb.push(")");
    }
    if let Some(year) = filters.year {
        qb.push(" AND mi.release_year = ").push_bind(year);
    }
    if let Some(ratings) = filters.official_ratings {
        qb.push(" AND btrim(mi.content_rating) = ANY(")
            .push_bind(ratings)
            .push(")");
    }
    if let Some(collection_id) = filters.collection_tmdb_id {
        qb.push(" AND (mi.metadata_json->'collection'->>'id')::bigint = ")
            .push_bind(collection_id);
    }
}

macro_rules! season_played_join {
    () => {
        "LEFT JOIN LATERAL (
             SELECT count(*)::int AS playable_episodes,
                    (count(*) FILTER (WHERE NOT episodes.played))::int AS unplayed_episodes
             FROM (
                 SELECT bool_or(COALESCE(pp.is_played, FALSE)) AS played
                 FROM media_episodes ep JOIN media_files f ON f.episode_id = ep.id AND f.is_current
                 LEFT JOIN playback_progress pp ON pp.media_file_id = f.id AND pp.user_id = $1
                 WHERE ep.season_id = ms.id GROUP BY ep.id
             ) episodes
         ) watched ON TRUE"
    };
}

macro_rules! episode_projection {
    () => {
        r"
            SELECT ep.id AS episode_id,
                   ep.season_id,
                   ep.media_item_id,
                   mi.library_id,
                   mi.title AS series_title,
                   ep.season_number,
                   ep.episode_number,
                   ep.title,
                   ep.overview,
                   ep.runtime_sec,
                   ep.still_path,
                   mi.poster_path AS series_poster_path,
                   mi.backdrop_path AS series_backdrop_path,
                   mf.id AS primary_file_id,
                   mf.duration_ms,
                   COALESCE(pp.position_ms, 0) AS position_ms,
                   COALESCE(watched.is_played, FALSE) AS is_played,
                   watched.last_played_at,
                   EXISTS (SELECT 1 FROM user_episode_favorites uf WHERE uf.user_id = $1 AND uf.episode_id = ep.id) AS is_favorite
            FROM media_episodes ep
            INNER JOIN media_items mi ON mi.id = ep.media_item_id
            LEFT JOIN LATERAL (
                SELECT f.id, f.duration_ms
                FROM media_files f
                WHERE f.episode_id = ep.id AND f.is_current = TRUE
                ORDER BY f.washing_score DESC, f.updated_at DESC
                LIMIT 1
            ) mf ON TRUE
            LEFT JOIN playback_progress pp ON pp.media_file_id = mf.id AND pp.user_id = $1
            LEFT JOIN LATERAL (
                SELECT bool_or(p.is_played) AS is_played,
                       max(p.updated_at) FILTER (WHERE p.is_played) AS last_played_at
                FROM media_files f JOIN playback_progress p ON p.media_file_id = f.id
                WHERE f.episode_id = ep.id AND f.is_current AND p.user_id = $1
            ) watched ON TRUE
        "
    };
}

macro_rules! season_projection {
    () => {
        r"
            SELECT ms.id AS season_id,
                   ms.media_item_id,
                   mi.library_id,
                   mi.title AS series_title,
                   ms.season_number,
                   ms.title AS season_title,
                   ms.overview,
                   ms.poster_path,
                   ms.episode_count,
                   mi.poster_path AS series_poster_path,
                   mi.backdrop_path AS series_backdrop_path
            FROM media_seasons ms
            INNER JOIN media_items mi ON mi.id = ms.media_item_id
        "
    };
}

macro_rules! playable_file_select {
    ($where_clause:literal) => {
        concat!(
            "SELECT mf.id AS media_file_id, mf.media_item_id, mi.library_id, mf.episode_id, \
                    mi.title, mi.media_kind, mf.local_or_strm_path, mf.size_bytes, mf.duration_ms, \
                    mf.washing_score, mf.spec_tags, mf.probe_status, \
                    sn.account_id AS storage_account_id, sn.pickcode, sn.remote_id, \
                    sn.name AS remote_name, \
                    NULLIF(btrim(COALESCE(mf.sha1, sn.sha1)), '') AS sha1, \
                    sn.share_code, sn.share_receive_code, \
                    COALESCE(sn.is_zero_byte_share, FALSE) AS is_zero_byte_share, \
                    COALESCE(sn.share_valid, TRUE) AS share_valid \
             FROM media_files mf \
             INNER JOIN media_items mi ON mi.id = mf.media_item_id \
             LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id ",
            $where_clause
        )
    };
}

macro_rules! media_stream_cols {
    () => {
        "id, media_file_id, stream_index, stream_type, codec_name, codec_profile, \
         language, title, width, height, frame_rate, bit_depth, color_transfer, \
         dynamic_range, dv_profile, channels, channel_layout, is_default, \
         is_forced, is_text_subtitle, bit_rate, sample_rate, pixel_format, \
         codec_level, aspect_ratio, color_space, color_primaries, is_interlaced"
    };
}

macro_rules! next_up_cols {
    () => {
        "mi.id AS media_item_id, mi.library_id, mi.media_kind, mi.title AS series_title, \
         mi.poster_path, mi.backdrop_path, ep.season_id, ep.id AS episode_id, \
         ep.season_number, ep.episode_number, ep.title AS episode_title, ep.overview, \
         ep.still_path, ep.runtime_sec, mf.id AS media_file_id, mf.duration_ms, \
         EXISTS (SELECT 1 FROM user_episode_favorites uf WHERE uf.user_id = $1 AND uf.episode_id = ep.id) AS is_favorite"
    };
}

async fn hydrate_thumbhashes<T>(
    pool: &PgPool,
    rows: &mut [T],
    key_fn: impl Fn(&T) -> Option<&str>,
    set_fn: impl Fn(&mut T, Option<String>),
) -> Result<(), DbError> {
    if rows.is_empty() {
        return Ok(());
    }
    let shas: Vec<String> = rows.iter().filter_map(&key_fn).map(str::to_owned).collect();
    let thumbs = crate::media::MediaRepo::resolve_thumbhash_map(pool, &shas).await?;
    for row in rows {
        if let Some(key) = key_fn(row) {
            set_fn(row, thumbs.get(key).cloned());
        }
    }
    Ok(())
}

/// Scope and state filters for child entries in the Emby catalog.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmbyChildFilters<'a> {
    pub parent_id: Option<Uuid>,
    pub favorite: Option<bool>,
    pub played: Option<bool>,
    pub search_term: Option<&'a str>,
}

struct CountedEpisode {
    episode: Option<EmbyEpisodeLookup>,
    total: i64,
}

impl<'r> FromRow<'r, PgRow> for CountedEpisode {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            episode: row
                .try_get::<Option<Uuid>, _>("episode_id")?
                .map(|_| EmbyEpisodeLookup::from_row(row))
                .transpose()?,
            total: row.try_get("total")?,
        })
    }
}

struct CountedSeason {
    entry: Option<(EmbySeasonLookup, SeasonUserStats)>,
    total: i64,
}

impl<'r> FromRow<'r, PgRow> for CountedSeason {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            entry: row
                .try_get::<Option<Uuid>, _>("season_id")?
                .map(|_| {
                    Ok::<_, sqlx::Error>((
                        EmbySeasonLookup::from_row(row)?,
                        SeasonUserStats::from_row(row)?,
                    ))
                })
                .transpose()?,
            total: row.try_get("total")?,
        })
    }
}

/// Repository for unified playback progress, Web Cinema feeds, and Emby entity queries.
pub struct PlaybackRepo;

impl PlaybackRepo {
    /// Upserts a user's playback progress for `media_file_id`.
    ///
    /// Automatically sets `is_played = true` when position reaches >= 90% of `duration_ms` unless
    /// `explicit_played` overrides it.
    pub async fn upsert_progress(
        pool: &PgPool,
        user_id: Uuid,
        media_file_id: Uuid,
        position_ms: i64,
        duration_ms: i64,
        explicit_played: Option<bool>,
        last_client: &str,
    ) -> Result<PlaybackProgressRecord, DbError> {
        let safe_pos = position_ms.max(0);
        let safe_dur = duration_ms.max(0);
        let auto_played = safe_dur > 0 && safe_pos.saturating_mul(100) / safe_dur >= 90;
        let effective_played = explicit_played.unwrap_or(auto_played);

        let row = sqlx::query_as::<_, PlaybackProgressRecord>(
            r"
            INSERT INTO playback_progress (
                user_id, media_file_id, position_ms, duration_ms, is_played, last_client
            )
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (user_id, media_file_id) DO UPDATE
            SET position_ms = EXCLUDED.position_ms,
                duration_ms = GREATEST(EXCLUDED.duration_ms, playback_progress.duration_ms),
                is_played = EXCLUDED.is_played,
                last_client = EXCLUDED.last_client,
                updated_at = now()
            RETURNING user_id, media_file_id, position_ms, duration_ms, is_played, last_client, updated_at
            ",
        )
        .bind(user_id)
        .bind(media_file_id)
        .bind(safe_pos)
        .bind(safe_dur)
        .bind(effective_played)
        .bind(last_client)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Marks either a specific file/episode or all current files of a media item played or unplayed.
    pub async fn set_item_played(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
        specific_file_id: Option<Uuid>,
        is_played: bool,
        last_client: &str,
    ) -> Result<u64, DbError> {
        let rows = if let Some(fid) = specific_file_id {
            sqlx::query_as::<_, (Uuid, i64)>(
                "SELECT id, COALESCE(duration_ms, 0) FROM media_files WHERE id = $1",
            )
            .bind(fid)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as::<_, (Uuid, i64)>(
                r"
                SELECT id, COALESCE(duration_ms, 0)
                FROM media_files
                WHERE media_item_id = $1 AND is_current = TRUE
                ",
            )
            .bind(media_item_id)
            .fetch_all(pool)
            .await?
        };

        let mut updated = 0u64;
        for (fid, dur_ms) in rows {
            Self::upsert_progress(pool, user_id, fid, 0, dur_ms, Some(is_played), last_client)
                .await?;
            updated += 1;
        }
        Ok(updated)
    }

    /// Resolves a `PlayableFileInfo` directly by `media_files.id`.
    pub async fn get_playable_file(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Option<PlayableFileInfo>, DbError> {
        let row = sqlx::query_as::<_, PlayableFileInfo>(playable_file_select!("WHERE mf.id = $1"))
            .bind(media_file_id)
            .fetch_optional(pool)
            .await?;
        Ok(row)
    }

    /// Batch-resolves [`PlayableFileInfo`] rows keyed by `media_files.id`.
    pub async fn list_playable_files_by_ids(
        pool: &PgPool,
        media_file_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PlayableFileInfo>, DbError> {
        if media_file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows =
            sqlx::query_as::<_, PlayableFileInfo>(playable_file_select!("WHERE mf.id = ANY($1)"))
                .bind(media_file_ids)
                .fetch_all(pool)
                .await?;
        Ok(rows.into_iter().map(|r| (r.media_file_id, r)).collect())
    }

    /// Title, year and episode of a media file, for danmaku matching.
    pub async fn danmaku_identity(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Option<DanmakuIdentityRow>, DbError> {
        let row = sqlx::query_as::<_, DanmakuIdentityRow>(
            r"
            SELECT mi.library_id,
                   mi.media_kind,
                   mi.title,
                   mi.original_title,
                   mi.release_year,
                   me.season_number,
                   me.episode_number
            FROM media_files mf
            INNER JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN media_episodes me ON me.id = mf.episode_id
            WHERE mf.id = $1
            ",
        )
        .bind(media_file_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Lists one playable copy per account for files matching `sha1` (playback pool candidates).
    pub async fn list_sha1_copies(
        pool: &PgPool,
        sha1: &str,
    ) -> Result<Vec<(Uuid, String)>, DbError> {
        let clean = sha1.trim();
        if clean.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, (Uuid, String)>(
            r"
            SELECT DISTINCT ON (account_id) account_id, pickcode
            FROM storage_nodes
            WHERE LOWER(btrim(sha1)) = LOWER(btrim($1))
              AND sha1 IS NOT NULL
              AND is_dir = FALSE
              AND pickcode IS NOT NULL
              AND btrim(pickcode) <> ''
            ORDER BY account_id, synced_at DESC
            ",
        )
        .bind(clean)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Picks a large file the account can serve for a speed test: an owned pickcode, else a share node.
    ///
    /// Returns `(pickcode, share_code, share_receive_code, share_remote_id)`.
    pub async fn pick_speedtest_sample(
        pool: &PgPool,
        account_id: Uuid,
    ) -> Result<Option<(Option<String>, Option<String>, Option<String>, String)>, DbError> {
        let row = sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>, String)>(
            r"
            SELECT pickcode, share_code, share_receive_code, remote_id
            FROM storage_nodes
            WHERE is_dir = FALSE
              AND size_bytes >= 67108864
              AND (
                    (account_id = $1 AND pickcode IS NOT NULL AND btrim(pickcode) <> '')
                 OR (is_zero_byte_share = TRUE AND share_valid = TRUE)
              )
            ORDER BY (account_id = $1 AND pickcode IS NOT NULL) DESC, synced_at DESC
            LIMIT 1
            ",
        )
        .bind(account_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Adds served bytes and new streams to today's (China Standard Time) usage ledger.
    pub async fn add_account_usage(
        pool: &PgPool,
        account_id: Uuid,
        served_bytes: i64,
        new_streams: i32,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO playback_account_usage (account_id, usage_day, served_bytes, stream_count)
            VALUES ($1, (now() AT TIME ZONE 'Asia/Shanghai')::date, $2, $3)
            ON CONFLICT (account_id, usage_day) DO UPDATE
            SET served_bytes = playback_account_usage.served_bytes + EXCLUDED.served_bytes,
                stream_count = playback_account_usage.stream_count + EXCLUDED.stream_count
            ",
        )
        .bind(account_id)
        .bind(served_bytes.max(0))
        .bind(new_streams.max(0))
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Returns today's (China Standard Time) `(served_bytes, stream_count)` per account.
    pub async fn list_today_usage(pool: &PgPool) -> Result<HashMap<Uuid, (i64, i32)>, DbError> {
        let rows = sqlx::query_as::<_, (Uuid, i64, i32)>(
            r"
            SELECT account_id, served_bytes, stream_count
            FROM playback_account_usage
            WHERE usage_day = (now() AT TIME ZONE 'Asia/Shanghai')::date
            ",
        )
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, bytes, count)| (id, (bytes, count)))
            .collect())
    }

    /// Resolves a playable file given any of `media_files.id`, `media_episodes.id`, or `media_items.id`.
    pub async fn resolve_playable_file_by_any_id(
        pool: &PgPool,
        any_id: Uuid,
    ) -> Result<Option<PlayableFileInfo>, DbError> {
        if let Some(exact) = Self::get_playable_file(pool, any_id).await? {
            return Ok(Some(exact));
        }

        let row = sqlx::query_as::<_, PlayableFileInfo>(playable_file_select!(
            "WHERE mf.is_current = TRUE \
               AND (mf.episode_id = $1 OR mf.media_item_id = $1) \
             ORDER BY mf.washing_score DESC, mf.updated_at DESC LIMIT 1"
        ))
        .bind(any_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Lists normalized audio/video/subtitle streams for `media_file_id`.
    pub async fn list_streams_for_file(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Vec<MediaStreamRecord>, DbError> {
        let rows = sqlx::query_as::<_, MediaStreamRecord>(concat!(
            "SELECT ",
            media_stream_cols!(),
            " FROM media_streams WHERE media_file_id = $1 ORDER BY stream_index ASC"
        ))
        .bind(media_file_id)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Batch-loads normalized audio/video/subtitle streams keyed by `media_file_id`.
    pub async fn list_streams_for_files(
        pool: &PgPool,
        media_file_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<MediaStreamRecord>>, DbError> {
        if media_file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, MediaStreamRecord>(concat!(
            "SELECT ",
            media_stream_cols!(),
            " FROM media_streams WHERE media_file_id = ANY($1) \
             ORDER BY media_file_id ASC, stream_index ASC"
        ))
        .bind(media_file_ids)
        .fetch_all(pool)
        .await?;
        let mut by_file: HashMap<Uuid, Vec<MediaStreamRecord>> = HashMap::new();
        for row in rows {
            by_file.entry(row.media_file_id).or_default().push(row);
        }
        Ok(by_file)
    }

    /// Loads all persisted playback progress rows for files under `media_item_id` for `user_id`.
    pub async fn list_progress_for_item(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
    ) -> Result<HashMap<Uuid, PlaybackProgressRecord>, DbError> {
        let rows = sqlx::query_as::<_, PlaybackProgressRecord>(
            r"
            SELECT pp.user_id, pp.media_file_id, pp.position_ms, pp.duration_ms,
                   pp.is_played, pp.last_client, pp.updated_at
            FROM playback_progress pp
            INNER JOIN media_files mf ON mf.id = pp.media_file_id
            WHERE pp.user_id = $1
              AND mf.media_item_id = $2
              AND mf.is_current = TRUE
            ",
        )
        .bind(user_id)
        .bind(media_item_id)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.media_file_id, r)).collect())
    }

    /// Lists unfinished items currently being watched by `user_id`, filtered by RBAC libraries.
    pub async fn list_continue_watching(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        limit: i64,
    ) -> Result<Vec<ContinueWatchingItem>, DbError> {
        let clamped_limit = limit.clamp(1, 50);
        let mut rows = sqlx::query_as::<_, ContinueWatchingItem>(
            r"
            SELECT mi.id AS media_item_id,
                   mi.library_id,
                   mi.media_kind,
                   mi.title,
                   mi.original_title,
                   mi.release_year,
                   mi.poster_path,
                   mi.backdrop_path,
                   mi.rating_tmdb,
                   mf.id AS media_file_id,
                   mf.episode_id,
                   ep.season_id,
                   ep.season_number,
                   ep.episode_number,
                   ep.title AS episode_title,
                   ep.still_path,
                   pp.position_ms,
                   GREATEST(pp.duration_ms, COALESCE(mf.duration_ms, 0)) AS duration_ms,
                   pp.is_played,
                   pp.last_client,
                   pp.updated_at,
                   CASE WHEN mf.episode_id IS NULL THEN EXISTS (
                       SELECT 1 FROM user_favorites uf WHERE uf.user_id = $1 AND uf.media_item_id = mi.id
                   ) ELSE EXISTS (
                       SELECT 1 FROM user_episode_favorites uf WHERE uf.user_id = $1 AND uf.episode_id = mf.episode_id
                   ) END AS is_favorite
            FROM playback_progress pp
            INNER JOIN media_files mf ON mf.id = pp.media_file_id AND mf.is_current = TRUE
            INNER JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN media_episodes ep ON ep.id = mf.episode_id
            WHERE pp.user_id = $1
              AND pp.is_played = FALSE
              AND pp.position_ms > 0
              AND ($2::uuid[] = '{}' OR mi.library_id = ANY($2))
            ORDER BY pp.updated_at DESC
            LIMIT $3
            ",
        )
        .bind(user_id)
        .bind(allowed_library_ids)
        .bind(clamped_limit)
        .fetch_all(pool)
        .await?;
        hydrate_thumbhashes(
            pool,
            &mut rows,
            |r| {
                r.still_path
                    .as_deref()
                    .or(r.backdrop_path.as_deref())
                    .or(r.poster_path.as_deref())
            },
            |r, th| r.thumbhash = th,
        )
        .await?;
        Ok(rows)
    }

    /// Lists next unplayed episodes for series recently watched by `user_id`.
    pub async fn list_next_up(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        limit: i64,
    ) -> Result<Vec<NextUpEpisodeItem>, DbError> {
        let clamped_limit = limit.clamp(1, 50);
        let mut rows = sqlx::query_as::<_, NextUpEpisodeItem>(concat!(
            "WITH watched_series AS (
                SELECT mf.media_item_id,
                       MAX(pp.updated_at) AS last_watched_at,
                       MAX(ep.season_number * 100000 + ep.episode_number) AS last_seq
                FROM playback_progress pp
                INNER JOIN media_files mf ON mf.id = pp.media_file_id AND mf.is_current = TRUE
                INNER JOIN media_episodes ep ON ep.id = mf.episode_id
                WHERE pp.user_id = $1 AND (pp.is_played OR pp.position_ms > 0)
                GROUP BY mf.media_item_id
            ),
            candidates AS (
                SELECT DISTINCT ON (mi.id) ",
            next_up_cols!(),
            ", ws.last_watched_at
                FROM watched_series ws
                INNER JOIN media_items mi ON mi.id = ws.media_item_id
                INNER JOIN media_episodes ep ON ep.media_item_id = mi.id
                INNER JOIN media_files mf ON mf.episode_id = ep.id AND mf.is_current = TRUE
                LEFT JOIN playback_progress pp ON pp.media_file_id = mf.id AND pp.user_id = $1
                WHERE ($2::uuid[] = '{}' OR mi.library_id = ANY($2))
                  AND ep.season_number > 0
                  AND COALESCE(pp.is_played, FALSE) = FALSE
                  AND (ep.season_number * 100000 + ep.episode_number) >= ws.last_seq
                ORDER BY mi.id, ep.season_number ASC, ep.episode_number ASC, mf.washing_score DESC
            )
            SELECT media_item_id, library_id, media_kind, series_title, poster_path, backdrop_path,
                   season_id, episode_id, season_number, episode_number, episode_title, overview,
                   still_path, runtime_sec, media_file_id, duration_ms, is_favorite, last_watched_at
            FROM candidates
            ORDER BY last_watched_at DESC
            LIMIT $3"
        ))
        .bind(user_id)
        .bind(allowed_library_ids)
        .bind(clamped_limit)
        .fetch_all(pool)
        .await?;
        Self::hydrate_next_up_thumbhashes(pool, &mut rows).await?;
        Ok(rows)
    }

    async fn hydrate_next_up_thumbhashes(
        pool: &PgPool,
        rows: &mut [NextUpEpisodeItem],
    ) -> Result<(), DbError> {
        hydrate_thumbhashes(
            pool,
            rows,
            |r| {
                r.still_path
                    .as_deref()
                    .or(r.backdrop_path.as_deref())
                    .or(r.poster_path.as_deref())
            },
            |r, th| r.thumbhash = th,
        )
        .await
    }

    /// Fetches the next unplayed episode for a specific series without global limit truncation.
    pub async fn next_up_for_series(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        series_id: Uuid,
    ) -> Result<Option<NextUpEpisodeItem>, DbError> {
        let mut row = sqlx::query_as::<_, NextUpEpisodeItem>(concat!(
            "WITH progress_cursor AS (
                SELECT MAX(ep.season_number * 100000 + ep.episode_number) AS last_seq,
                       MAX(pp.updated_at) AS last_watched_at
                FROM playback_progress pp
                INNER JOIN media_files mf ON mf.id = pp.media_file_id AND mf.is_current = TRUE
                INNER JOIN media_episodes ep ON ep.id = mf.episode_id
                WHERE pp.user_id = $1
                  AND mf.media_item_id = $3
                  AND (pp.is_played OR pp.position_ms > 0)
            )
            SELECT ",
            next_up_cols!(),
            ", COALESCE(pc.last_watched_at, now()) AS last_watched_at FROM media_items mi
            CROSS JOIN progress_cursor pc
            INNER JOIN media_episodes ep ON ep.media_item_id = mi.id
            INNER JOIN media_files mf ON mf.episode_id = ep.id AND mf.is_current = TRUE
            LEFT JOIN playback_progress pp ON pp.media_file_id = mf.id AND pp.user_id = $1
            WHERE mi.id = $3
              AND ($2::uuid[] = '{}' OR mi.library_id = ANY($2))
              AND ep.season_number > 0
              AND COALESCE(pp.is_played, FALSE) = FALSE
              AND (pc.last_seq IS NULL OR (ep.season_number * 100000 + ep.episode_number) >= pc.last_seq)
            ORDER BY ep.season_number ASC, ep.episode_number ASC, mf.washing_score DESC
            LIMIT 1"
        ))
        .bind(user_id)
        .bind(allowed_library_ids)
        .bind(series_id)
        .fetch_optional(pool)
        .await?;

        if let Some(ref mut item) = row {
            Self::hydrate_next_up_thumbhashes(pool, std::slice::from_mut(item)).await?;
        }
        Ok(row)
    }

    /// Marks or unmarks a media item as the user's favorite; returns the resulting state.
    pub async fn set_favorite(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
        favorite: bool,
    ) -> Result<bool, DbError> {
        if favorite {
            sqlx::query(
                "INSERT INTO user_favorites (user_id, media_item_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(user_id)
            .bind(media_item_id)
            .execute(pool)
            .await?;
        } else {
            sqlx::query("DELETE FROM user_favorites WHERE user_id = $1 AND media_item_id = $2")
                .bind(user_id)
                .bind(media_item_id)
                .execute(pool)
                .await?;
        }
        Ok(favorite)
    }

    /// Returns whether the user marked this media item as favorite.
    pub async fn is_favorite(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM user_favorites WHERE user_id = $1 AND media_item_id = $2)",
        )
        .bind(user_id)
        .bind(media_item_id)
        .fetch_one(pool)
        .await?)
    }

    /// Marks or unmarks a season as a favorite for one user.
    pub async fn set_season_favorite(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
        favorite: bool,
    ) -> Result<(), DbError> {
        let sql = if favorite {
            "INSERT INTO user_season_favorites (user_id, season_id) VALUES ($1, $2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM user_season_favorites WHERE user_id = $1 AND season_id = $2"
        };
        sqlx::query(sql)
            .bind(user_id)
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Marks or unmarks an episode as a favorite for one user.
    pub async fn set_episode_favorite(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
        favorite: bool,
    ) -> Result<(), DbError> {
        let sql = if favorite {
            "INSERT INTO user_episode_favorites (user_id, episode_id) VALUES ($1, $2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM user_episode_favorites WHERE user_id = $1 AND episode_id = $2"
        };
        sqlx::query(sql)
            .bind(user_id)
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Reports whether the episode is a favorite of the user.
    pub async fn is_episode_favorite(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM user_episode_favorites WHERE user_id = $1 AND episode_id = $2)")
            .bind(user_id).bind(id).fetch_one(pool).await?)
    }

    /// Sets watched status on every current file of one season.
    pub async fn set_season_played(
        pool: &PgPool,
        user_id: Uuid,
        season_id: Uuid,
        played: bool,
        last_client: &str,
    ) -> Result<u64, DbError> {
        Self::set_child_played(pool, user_id, season_id, true, played, last_client).await
    }

    /// Sets watched status on every current version of one episode.
    pub async fn set_episode_played(
        pool: &PgPool,
        user_id: Uuid,
        episode_id: Uuid,
        played: bool,
        last_client: &str,
    ) -> Result<u64, DbError> {
        Self::set_child_played(pool, user_id, episode_id, false, played, last_client).await
    }

    async fn set_child_played(
        pool: &PgPool,
        user_id: Uuid,
        id: Uuid,
        season: bool,
        played: bool,
        last_client: &str,
    ) -> Result<u64, DbError> {
        let updated = sqlx::query(r"
            INSERT INTO playback_progress (user_id, media_file_id, position_ms, duration_ms, is_played, last_client)
            SELECT $1, f.id, 0, GREATEST(f.duration_ms, 0), $4, $5
            FROM media_files f JOIN media_episodes e ON e.id = f.episode_id
            WHERE f.is_current AND CASE WHEN $3 THEN e.season_id = $2 ELSE e.id = $2 END
            ON CONFLICT (user_id, media_file_id) DO UPDATE
            SET position_ms = 0, is_played = EXCLUDED.is_played, last_client = EXCLUDED.last_client,
                duration_ms = GREATEST(EXCLUDED.duration_ms, playback_progress.duration_ms), updated_at = now()
        ").bind(user_id).bind(id).bind(season).bind(played).bind(last_client).execute(pool).await?;
        Ok(updated.rows_affected())
    }

    /// Returns (playable episodes, unwatched episodes, played) for a work.
    pub async fn get_item_play_stats(
        pool: &PgPool,
        user_id: Uuid,
        item_id: Uuid,
    ) -> Result<(i32, i32, bool), DbError> {
        Ok(Self::item_play_stats(pool, user_id, &[item_id])
            .await?
            .remove(&item_id)
            .unwrap_or_default())
    }

    async fn item_play_stats(
        pool: &PgPool,
        user_id: Uuid,
        item_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, (i32, i32, bool)>, DbError> {
        let rows = sqlx::query_as::<_, (Uuid, i32, i32, bool)>(r"
            WITH slots AS (
                SELECT f.media_item_id, f.episode_id, bool_or(COALESCE(p.is_played, FALSE)) AS played
                FROM media_files f LEFT JOIN playback_progress p ON p.media_file_id = f.id AND p.user_id = $1
                WHERE f.media_item_id = ANY($2) AND f.is_current
                GROUP BY f.media_item_id, f.episode_id
            )
            SELECT mi.id, count(s.episode_id)::int, (count(s.episode_id) FILTER (WHERE NOT s.played))::int,
                   CASE WHEN mi.media_kind = 'movie' THEN COALESCE(bool_or(s.played), FALSE)
                        ELSE COALESCE(bool_and(s.played) FILTER (WHERE s.episode_id IS NOT NULL), FALSE) END
            FROM media_items mi LEFT JOIN slots s ON s.media_item_id = mi.id
            WHERE mi.id = ANY($2) GROUP BY mi.id
        ").bind(user_id).bind(item_ids).fetch_all(pool).await?;
        Ok(rows
            .into_iter()
            .map(|(id, total, unwatched, played)| (id, (total, unwatched, played)))
            .collect())
    }

    /// Returns favorite and watched counts for each season of a work.
    pub async fn list_season_user_stats(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
    ) -> Result<HashMap<Uuid, SeasonUserStats>, DbError> {
        let rows = sqlx::query_as::<_, (Uuid, i32, i32, bool, bool)>(concat!(r"
            SELECT ms.id, watched.playable_episodes, watched.unplayed_episodes,
                   watched.playable_episodes > 0 AND watched.unplayed_episodes = 0,
                   EXISTS (SELECT 1 FROM user_season_favorites uf WHERE uf.user_id = $1 AND uf.season_id = ms.id)
            FROM media_seasons ms ", season_played_join!(), r"
            WHERE ms.media_item_id = $2
        ")).bind(user_id).bind(media_item_id).fetch_all(pool).await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, playable_episodes, unplayed_episodes, is_played, is_favorite)| {
                    (
                        id,
                        SeasonUserStats {
                            playable_episodes,
                            unplayed_episodes,
                            is_played,
                            is_favorite,
                        },
                    )
                },
            )
            .collect())
    }

    /// Lists genres across visible items (optionally one library / kind), most common first.
    pub async fn list_genres(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<Vec<GenreCount>, DbError> {
        Self::list_metadata_terms(pool, "genres", allowed_library_ids, library_id, media_kind).await
    }

    /// Lists free-form tags (`metadata_json.tags`) across visible items, most common first.
    pub async fn list_tags(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<Vec<GenreCount>, DbError> {
        Self::list_metadata_terms(pool, "tags", allowed_library_ids, library_id, media_kind).await
    }

    /// Counts the strings of one `metadata_json` array key across visible items.
    async fn list_metadata_terms(
        pool: &PgPool,
        key: &str,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<Vec<GenreCount>, DbError> {
        Ok(sqlx::query_as::<_, GenreCount>(
            r"
            SELECT g.name, COUNT(*)::bigint AS item_count
            FROM media_items mi
            CROSS JOIN LATERAL jsonb_array_elements_text(
                CASE WHEN jsonb_typeof(mi.metadata_json->$4::text) = 'array'
                     THEN mi.metadata_json->$4::text ELSE '[]'::jsonb END
            ) AS g(name)
            WHERE ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
              AND ($2::uuid IS NULL OR mi.library_id = $2)
              AND ($3::text IS NULL OR ($3 = 'series' AND mi.media_kind IN ('tv', 'anime')) OR mi.media_kind = $3)
              AND btrim(g.name) <> ''
            GROUP BY g.name
            ORDER BY item_count DESC, g.name ASC
            ",
        )
        .bind(allowed_library_ids)
        .bind(library_id)
        .bind(media_kind)
        .bind(key)
        .fetch_all(pool)
        .await?)
    }

    /// Queries paginated Cinema item cards with batch-hydrated file specs and caller progress.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_cinema_items(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
        query: Option<&str>,
        sort: &str,
        offset: i64,
        limit: i64,
        filters: CinemaItemFilters<'_>,
    ) -> Result<(Vec<CinemaItemCard>, i64), DbError> {
        let safe_offset = offset.max(0);
        let safe_limit = limit.max(1);
        let clean_kind = media_kind.map(str::trim).filter(|s| !s.is_empty());
        let clean_query = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let order_key = match sort {
            "rating" | "year" | "title" | "created" => sort,
            _ => "updated",
        };

        let (total, items) = Self::fetch_cinema_item_rows(
            pool,
            user_id,
            allowed_library_ids,
            library_id,
            clean_kind,
            clean_query.as_deref(),
            order_key,
            safe_offset,
            safe_limit,
            filters,
        )
        .await?;

        if items.is_empty() {
            return Ok((Vec::new(), total));
        }

        let cards = Self::hydrate_cinema_cards(pool, user_id, items).await?;
        Ok((cards, total))
    }

    /// Counts visible works by their stored kind without hydrating cards.
    pub async fn count_items_by_kind(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
    ) -> Result<HashMap<String, i64>, DbError> {
        let rows = sqlx::query_as::<_, (String, i64)>(
            "SELECT media_kind, COUNT(*) FROM media_items
             WHERE ($1::uuid[] = '{}' OR library_id = ANY($1)) GROUP BY media_kind",
        )
        .bind(allowed_library_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Counts visible movies, series, and episodes for Emby `GET /Items/Counts`.
    pub async fn emby_item_counts(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        favorite_only: bool,
    ) -> Result<EmbyItemCounts, DbError> {
        let row = sqlx::query_as::<_, EmbyItemCounts>(
            r"
            SELECT
                (SELECT COUNT(*)::bigint
                 FROM media_items mi
                 WHERE mi.media_kind = 'movie'
                   AND ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
                   AND (NOT $3::bool OR EXISTS (
                       SELECT 1 FROM user_favorites uf
                       WHERE uf.user_id = $2 AND uf.media_item_id = mi.id
                   ))) AS movie_count,
                (SELECT COUNT(*)::bigint
                 FROM media_items mi
                 WHERE mi.media_kind IN ('tv', 'anime')
                   AND ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
                   AND (NOT $3::bool OR EXISTS (
                       SELECT 1 FROM user_favorites uf
                       WHERE uf.user_id = $2 AND uf.media_item_id = mi.id
                   ))) AS series_count,
                (SELECT COUNT(*)::bigint
                 FROM media_episodes ep
                 INNER JOIN media_items mi ON mi.id = ep.media_item_id
                 WHERE ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
                   AND (NOT $3::bool OR EXISTS (
                       SELECT 1 FROM user_episode_favorites uf
                       WHERE uf.user_id = $2 AND uf.episode_id = ep.id
                   ))) AS episode_count
            ",
        )
        .bind(allowed_library_ids)
        .bind(user_id)
        .bind(favorite_only)
        .fetch_one(pool)
        .await?;
        Ok(row)
    }

    /// Per-library work and episode counts for Emby `CollectionFolder` (`ChildCount` / `RecursiveItemCount`).
    pub async fn emby_library_counts(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, EmbyLibraryCounts>, DbError> {
        let rows = sqlx::query_as::<_, EmbyLibraryCounts>(
            r"
            SELECT mi.library_id,
                   COUNT(DISTINCT mi.id)::bigint AS work_count,
                   COUNT(ep.id)::bigint AS episode_count
            FROM media_items mi
            LEFT JOIN media_episodes ep ON ep.media_item_id = mi.id
            WHERE ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
            GROUP BY mi.library_id
            ",
        )
        .bind(allowed_library_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.library_id, r)).collect())
    }

    /// Distinct genres, years, and official ratings for Emby `/Items/Filters` & `/Items/Filters2`.
    pub async fn list_emby_filter_facets(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<EmbyFilterFacets, DbError> {
        let genres = Self::list_genres(pool, allowed_library_ids, library_id, media_kind).await?;
        let years = Self::list_years(pool, allowed_library_ids, library_id, media_kind).await?;
        let official_ratings =
            Self::list_official_ratings(pool, allowed_library_ids, library_id, media_kind).await?;
        Ok(EmbyFilterFacets {
            genres: genres.into_iter().map(|g| g.name).collect(),
            years,
            official_ratings,
        })
    }

    /// Distinct release years of visible items, newest first.
    pub async fn list_years(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<Vec<i16>, DbError> {
        Ok(sqlx::query_scalar::<_, i16>(
            r"
            SELECT DISTINCT mi.release_year
            FROM media_items mi
            WHERE mi.release_year IS NOT NULL
              AND ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
              AND ($2::uuid IS NULL OR mi.library_id = $2)
              AND ($3::text IS NULL OR ($3 = 'series' AND mi.media_kind IN ('tv', 'anime')) OR mi.media_kind = $3)
            ORDER BY mi.release_year DESC
            ",
        )
        .bind(allowed_library_ids)
        .bind(library_id)
        .bind(media_kind)
        .fetch_all(pool)
        .await?)
    }

    /// Distinct non-empty official ratings of visible items, alphabetical.
    pub async fn list_official_ratings(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        media_kind: Option<&str>,
    ) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar::<_, String>(
            r"
            SELECT DISTINCT btrim(mi.content_rating)
            FROM media_items mi
            WHERE mi.content_rating IS NOT NULL AND btrim(mi.content_rating) <> ''
              AND ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
              AND ($2::uuid IS NULL OR mi.library_id = $2)
              AND ($3::text IS NULL OR ($3 = 'series' AND mi.media_kind IN ('tv', 'anime')) OR mi.media_kind = $3)
            ORDER BY 1 ASC
            ",
        )
        .bind(allowed_library_ids)
        .bind(library_id)
        .bind(media_kind)
        .fetch_all(pool)
        .await?)
    }

    /// Selects the most recently updated works and exact counts for the given library IDs.
    pub async fn list_library_shelf_cards(
        pool: &PgPool,
        user_id: Uuid,
        library_ids: &[Uuid],
        limit: i64,
    ) -> Result<HashMap<Uuid, (i64, Vec<CinemaItemCard>)>, DbError> {
        #[derive(sqlx::FromRow)]
        struct ShelfRow {
            #[sqlx(flatten)]
            item: MediaItemRecord,
            total: i64,
        }
        if library_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, ShelfRow>(
            r"SELECT mi.*, ranked.total
              FROM (
                  SELECT id, library_id, COUNT(*) OVER (PARTITION BY library_id) AS total,
                         ROW_NUMBER() OVER (PARTITION BY library_id ORDER BY updated_at DESC) AS rank
                  FROM media_items WHERE library_id = ANY($1)
              ) ranked JOIN media_items mi ON mi.id = ranked.id
              WHERE ranked.rank <= $2 ORDER BY ranked.library_id, ranked.rank",
        ).bind(library_ids).bind(limit.clamp(1, 200)).fetch_all(pool).await?;
        if rows.is_empty() {
            return Ok(HashMap::new());
        }
        let mut shelves = HashMap::new();
        let items = rows
            .into_iter()
            .map(|row| {
                shelves
                    .entry(row.item.library_id)
                    .or_insert_with(|| (row.total, Vec::new()));
                row.item
            })
            .collect();
        for card in Self::hydrate_cinema_cards(pool, user_id, items).await? {
            if let Some((_, cards)) = shelves.get_mut(&card.item.library_id) {
                cards.push(card);
            }
        }
        Ok(shelves)
    }

    /// Works in the caller's libraries most like `target_id`, best first: shared genres, shared
    /// cast, same origin country, release within five years, and same movie/series kind each add
    /// weight. Works sharing neither a genre nor a cast member are never returned.
    pub async fn list_similar_cinema_items(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        target_id: Uuid,
        limit: i64,
    ) -> Result<Vec<CinemaItemCard>, DbError> {
        let rows = sqlx::query_as::<_, MediaItemRecord>(
            r"
            WITH t AS (
                SELECT id, media_kind, genre_ids, origin_countries, release_year,
                       ARRAY(SELECT c->>'id' FROM jsonb_array_elements(
                           CASE WHEN jsonb_typeof(metadata_json->'cast') = 'array'
                                THEN metadata_json->'cast' ELSE '[]'::jsonb END) c
                             WHERE c->>'id' IS NOT NULL) AS cast_ids,
                       ARRAY(SELECT jsonb_array_elements_text(
                           CASE WHEN jsonb_typeof(metadata_json->'genres') = 'array'
                                THEN metadata_json->'genres' ELSE '[]'::jsonb END)) AS genres
                FROM media_items WHERE id = $2
            )
            SELECT mi.id, mi.library_id, mi.media_kind, mi.media_source, mi.media_external_id,
                   mi.title, mi.original_title, mi.release_year, mi.content_rating, mi.overview,
                   mi.poster_path, mi.backdrop_path, mi.origin_countries, mi.genre_ids,
                   mi.pinyin_initials, mi.pinyin_full, mi.rating_douban, mi.rating_tmdb,
                   mi.imdb_id, mi.douban_id, mi.bangumi_id, mi.rating_imdb, mi.rating_community,
                   mi.locked_fields, mi.manual_image_types, mi.metadata_json, mi.created_at, mi.updated_at
            FROM media_items mi
            CROSS JOIN t
            CROSS JOIN LATERAL (
                SELECT GREATEST(
                           cardinality(ARRAY(SELECT unnest(mi.genre_ids) INTERSECT SELECT unnest(t.genre_ids))),
                           (SELECT count(*) FROM jsonb_array_elements_text(
                               CASE WHEN jsonb_typeof(mi.metadata_json->'genres') = 'array'
                                    THEN mi.metadata_json->'genres' ELSE '[]'::jsonb END) g
                             WHERE g = ANY(t.genres))
                       ) AS genres,
                       (SELECT count(*) FROM jsonb_array_elements(
                           CASE WHEN jsonb_typeof(mi.metadata_json->'cast') = 'array'
                                THEN mi.metadata_json->'cast' ELSE '[]'::jsonb END) c
                         WHERE c->>'id' = ANY(t.cast_ids)) AS shared_cast
            ) s
            WHERE mi.id <> t.id
              AND ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
              AND (s.genres > 0 OR s.shared_cast > 0)
            ORDER BY
              3 * s.genres + 4 * s.shared_cast
                + CASE WHEN mi.origin_countries && t.origin_countries THEN 2 ELSE 0 END
                + CASE WHEN abs(mi.release_year - t.release_year) <= 5 THEN 1 ELSE 0 END
                + CASE WHEN (mi.media_kind = 'movie') = (t.media_kind = 'movie') THEN 2 ELSE 0 END
                DESC,
              mi.rating_tmdb DESC NULLS LAST,
              mi.updated_at DESC
            LIMIT $3
            ",
        )
        .bind(allowed_library_ids)
        .bind(target_id)
        .bind(limit.clamp(1, 100))
        .fetch_all(pool)
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        Self::hydrate_cinema_cards(pool, user_id, rows).await
    }

    /// Name and profile image path of a `TMDb` person credited (cast or crew) on any visible work.
    pub async fn find_credited_person(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        tmdb_person_id: i64,
    ) -> Result<Option<CreditedPerson>, DbError> {
        Ok(sqlx::query_as::<_, CreditedPerson>(
            r"
            SELECT c->>'name' AS name, NULLIF(c->>'profile_path', '') AS profile_path
            FROM media_items mi
            CROSS JOIN LATERAL jsonb_array_elements(
                (CASE WHEN jsonb_typeof(mi.metadata_json->'cast') = 'array'
                      THEN mi.metadata_json->'cast' ELSE '[]'::jsonb END)
                || (CASE WHEN jsonb_typeof(mi.metadata_json->'crew') = 'array'
                         THEN mi.metadata_json->'crew' ELSE '[]'::jsonb END)) c
            WHERE ($1::uuid[] = '{}' OR mi.library_id = ANY($1))
              AND (mi.metadata_json->'cast' @> jsonb_build_array(jsonb_build_object('id', $2::bigint))
                   OR mi.metadata_json->'crew' @> jsonb_build_array(jsonb_build_object('id', $2::bigint))
                   OR mi.metadata_json->'cast' @> jsonb_build_array(jsonb_build_object('id', $2::bigint::text))
                   OR mi.metadata_json->'crew' @> jsonb_build_array(jsonb_build_object('id', $2::bigint::text)))
              AND c->>'id' = $2::bigint::text
              AND COALESCE(c->>'name', '') <> ''
            ORDER BY (c->>'profile_path') IS NULL, mi.updated_at DESC
            LIMIT 1
            ",
        )
        .bind(allowed_library_ids)
        .bind(tmdb_person_id)
        .fetch_optional(pool)
        .await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_cinema_item_rows(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        library_id: Option<Uuid>,
        clean_kind: Option<&str>,
        clean_query: Option<&str>,
        order_key: &str,
        safe_offset: i64,
        safe_limit: i64,
        filters: CinemaItemFilters<'_>,
    ) -> Result<(i64, Vec<MediaItemRecord>), DbError> {
        let like_pattern = clean_query.map(|q| format!("%{q}%"));
        let total: i64 = {
            let mut qb = QueryBuilder::new("SELECT COUNT(*)::bigint FROM media_items mi");
            push_cinema_where(
                &mut qb,
                user_id,
                allowed_library_ids,
                library_id,
                clean_kind,
                clean_query,
                like_pattern.as_deref(),
                filters,
            );
            qb.build_query_scalar().fetch_one(pool).await?
        };

        let mut rows_qb = QueryBuilder::new(
            "SELECT id, library_id, media_kind, media_source, media_external_id, \
                    title, original_title, release_year, content_rating, overview, \
                    poster_path, backdrop_path, origin_countries, genre_ids, \
                    pinyin_initials, pinyin_full, rating_douban, rating_tmdb, \
                    imdb_id, douban_id, bangumi_id, rating_imdb, rating_community, \
                    locked_fields, manual_image_types, metadata_json, created_at, updated_at \
             FROM media_items mi",
        );
        push_cinema_where(
            &mut rows_qb,
            user_id,
            allowed_library_ids,
            library_id,
            clean_kind,
            clean_query,
            like_pattern.as_deref(),
            filters,
        );
        if let (Some(q), Some(like)) = (clean_query, like_pattern.as_deref()) {
            rows_qb
                .push(" ORDER BY CASE WHEN mi.search_text LIKE ")
                .push_bind(like)
                .push(" THEN 0 ELSE 1 END ASC, similarity(mi.search_text, ")
                .push_bind(q)
                .push(") DESC, mi.updated_at DESC");
        } else {
            let order_sql = match (order_key, filters.ascending) {
                ("rating", Some(true)) => "mi.rating_tmdb ASC NULLS LAST, mi.updated_at DESC",
                ("rating", _) => "mi.rating_tmdb DESC NULLS LAST, mi.updated_at DESC",
                ("year", Some(true)) => "mi.release_year ASC NULLS LAST, mi.updated_at DESC",
                ("year", _) => "mi.release_year DESC NULLS LAST, mi.updated_at DESC",
                ("title", Some(false)) => "mi.title DESC, mi.updated_at DESC",
                ("title", _) => "mi.title ASC, mi.updated_at DESC",
                ("created", Some(true)) => "mi.created_at ASC, mi.updated_at DESC",
                ("created", _) => "mi.created_at DESC, mi.updated_at DESC",
                ("updated", Some(true)) => "mi.updated_at ASC",
                _ => "mi.updated_at DESC",
            };
            rows_qb.push(" ORDER BY ").push(order_sql);
        }
        rows_qb
            .push(" OFFSET ")
            .push_bind(safe_offset)
            .push(" LIMIT ")
            .push_bind(safe_limit);
        let rows: Vec<MediaItemRecord> = rows_qb.build_query_as().fetch_all(pool).await?;
        Ok((total, rows))
    }

    #[allow(clippy::too_many_lines)] // Keep the queries and their card mapping together.
    async fn hydrate_cinema_cards(
        pool: &PgPool,
        user_id: Uuid,
        items: Vec<MediaItemRecord>,
    ) -> Result<Vec<CinemaItemCard>, DbError> {
        let item_ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
        let lib_ids: Vec<Uuid> = items
            .iter()
            .map(|item| item.library_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let libs = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, name FROM libraries WHERE id = ANY($1)",
        )
        .bind(&lib_ids)
        .fetch_all(pool);
        let episodes = sqlx::query_as::<_, (Uuid, i64)>(
            r"
            SELECT media_item_id, COUNT(*)::bigint
            FROM media_episodes
            WHERE media_item_id = ANY($1)
            GROUP BY media_item_id
            ",
        )
        .bind(&item_ids)
        .fetch_all(pool);
        let (lib_rows, ep_counts_rows, mut file_stats) = tokio::try_join!(
            async { Ok::<_, DbError>(libs.await?) },
            async { Ok::<_, DbError>(episodes.await?) },
            Self::load_cinema_file_stats(pool, &item_ids),
        )?;
        let lib_names: HashMap<Uuid, String> = lib_rows.into_iter().collect();
        let ep_counts: HashMap<Uuid, i64> = ep_counts_rows.into_iter().collect();
        let progress = sqlx::query_as::<_, (Uuid, Uuid, i64, i64, bool)>(
            r"
            SELECT DISTINCT ON (mf.media_item_id)
                   mf.media_item_id,
                   mf.id AS media_file_id,
                   pp.position_ms,
                   GREATEST(pp.duration_ms, COALESCE(mf.duration_ms, 0)) AS duration_ms,
                   pp.is_played
            FROM playback_progress pp
            INNER JOIN media_files mf ON mf.id = pp.media_file_id AND mf.is_current = TRUE
            WHERE pp.user_id = $1 AND mf.media_item_id = ANY($2)
            ORDER BY mf.media_item_id, pp.updated_at DESC
            ",
        )
        .bind(user_id)
        .bind(&item_ids)
        .fetch_all(pool);
        let favorites = sqlx::query_scalar::<_, Uuid>(
            "SELECT media_item_id FROM user_favorites WHERE user_id = $1 AND media_item_id = ANY($2)",
        )
        .bind(user_id)
        .bind(&item_ids)
        .fetch_all(pool);
        let image_shas: Vec<String> = items
            .iter()
            .flat_map(|item| [item.poster_path.as_deref(), item.backdrop_path.as_deref()])
            .flatten()
            .map(str::to_owned)
            .collect();
        let (prog_rows, favorite_rows, mut played_stats, thumb_map) = tokio::try_join!(
            async { Ok::<_, DbError>(progress.await?) },
            async { Ok::<_, DbError>(favorites.await?) },
            Self::item_play_stats(pool, user_id, &item_ids),
            crate::media::MediaRepo::resolve_thumbhash_map(pool, &image_shas),
        )?;
        let favorite_ids: HashSet<_> = favorite_rows.into_iter().collect();
        let mut prog_map = HashMap::with_capacity(prog_rows.len());
        for (mid, fid, pos, dur, played) in prog_rows {
            prog_map.insert(mid, (fid, pos, dur, played));
        }
        let cards = items
            .into_iter()
            .map(|item| {
                let library_name = lib_names
                    .get(&item.library_id)
                    .cloned()
                    .unwrap_or_else(|| "默认媒体库".to_owned());
                let (
                    file_count,
                    primary_file_id,
                    primary_duration_ms,
                    best_spec_tags,
                    probe_status,
                ) = file_stats
                    .remove(&item.id)
                    .unwrap_or((0, None, None, Some(json!({})), None));
                let episode_count_indexed = ep_counts.get(&item.id).copied().unwrap_or(0);
                let is_favorite = favorite_ids.contains(&item.id);
                let (resume_file_id, resume_position_ms, resume_duration_ms) =
                    if let Some((fid, pos, dur, _)) = prog_map.remove(&item.id) {
                        (Some(fid), pos, dur)
                    } else {
                        (None, 0, primary_duration_ms.unwrap_or(0))
                    };
                let (_, unplayed_episode_count, is_played) =
                    played_stats.remove(&item.id).unwrap_or_default();
                let poster_thumbhash = item
                    .poster_path
                    .as_deref()
                    .and_then(|sha| thumb_map.get(sha).cloned());
                let backdrop_thumbhash = item
                    .backdrop_path
                    .as_deref()
                    .and_then(|sha| thumb_map.get(sha).cloned());
                CinemaItemCard {
                    item,
                    library_name,
                    file_count,
                    episode_count_indexed,
                    primary_file_id,
                    primary_duration_ms,
                    best_spec_tags: best_spec_tags.unwrap_or_else(|| json!({})),
                    probe_status,
                    resume_file_id,
                    resume_position_ms,
                    resume_duration_ms,
                    unplayed_episode_count,
                    is_played,
                    is_favorite,
                    poster_thumbhash,
                    backdrop_thumbhash,
                }
            })
            .collect();

        Ok(cards)
    }

    #[allow(clippy::type_complexity)]
    async fn load_cinema_file_stats(
        pool: &PgPool,
        item_ids: &[Uuid],
    ) -> Result<
        HashMap<
            Uuid,
            (
                i64,
                Option<Uuid>,
                Option<i64>,
                Option<Value>,
                Option<String>,
            ),
        >,
        DbError,
    > {
        let file_rows = sqlx::query_as::<
            _,
            (
                Uuid,
                i64,
                Option<Uuid>,
                Option<i64>,
                Option<Value>,
                Option<String>,
            ),
        >(
            r"
            SELECT DISTINCT ON (media_item_id) media_item_id,
                   COUNT(*) OVER (PARTITION BY media_item_id) AS file_count,
                   id, duration_ms, spec_tags, probe_status
            FROM media_files
            WHERE media_item_id = ANY($1) AND is_current = TRUE
            ORDER BY media_item_id, washing_score DESC, (probe_status = 'probed') DESC, updated_at DESC
            ",
        )
        .bind(item_ids)
        .fetch_all(pool)
        .await?;

        let probed_file_ids: Vec<Uuid> = file_rows
            .iter()
            .filter_map(|(_, _, fid, _, _, probe)| {
                (probe.as_deref() == Some("probed"))
                    .then_some(*fid)
                    .flatten()
            })
            .collect();

        let stream_patches = load_probed_stream_patches(pool, &probed_file_ids).await?;

        let mut file_stats = HashMap::with_capacity(file_rows.len());
        for (mid, count, primary_id, dur, mut tags, probe) in file_rows {
            if let Some(fid) = primary_id
                && let Some((channels, bit_depth, dv_fallback)) = stream_patches.get(&fid)
                && let Some(obj) = tags.get_or_insert_with(|| json!({})).as_object_mut()
            {
                if let Some(ch) = channels
                    && !obj.contains_key("audio_channels")
                {
                    obj.insert("audio_channels".to_owned(), Value::String(ch.clone()));
                }
                if let Some(bd) = bit_depth
                    && !obj.contains_key("bit_depth")
                {
                    obj.insert("bit_depth".to_owned(), Value::String(bd.clone()));
                }
                if let Some(dv) = dv_fallback
                    && !obj.contains_key("dynamic_range")
                {
                    obj.insert("dynamic_range".to_owned(), Value::String(dv.clone()));
                }
            }
            file_stats.insert(mid, (count, primary_id, dur, tags, probe));
        }
        Ok(file_stats)
    }

    /// Maps upstream image path suffixes (e.g. `"/abc.jpg"`) stored in `metadata_json.cast`
    /// to cached `sha256_hex` keys in `media_image_assets`.
    pub async fn resolve_image_sha_map_for_paths(
        pool: &PgPool,
        paths: &[String],
    ) -> Result<HashMap<String, String>, DbError> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, (String, Option<String>)>(
            r"
            SELECT req.p AS path_suffix,
                   (
                       SELECT a.sha256_hex
                       FROM media_image_assets a
                       WHERE a.source_url LIKE '%' || req.p
                       ORDER BY a.created_at ASC
                       LIMIT 1
                   ) AS sha256_hex
            FROM unnest($1::text[]) AS req(p)
            ",
        )
        .bind(paths)
        .fetch_all(pool)
        .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for (suffix, sha_opt) in rows {
            if let Some(sha) = sha_opt
                && !sha.is_empty()
            {
                map.insert(suffix, sha);
            }
        }
        Ok(map)
    }

    /// Fetches a season record plus parent series context by `media_seasons.id`.
    pub async fn get_season_lookup(
        pool: &PgPool,
        season_id: Uuid,
    ) -> Result<Option<EmbySeasonLookup>, DbError> {
        let row = sqlx::query_as::<_, EmbySeasonLookup>(concat!(
            season_projection!(),
            " WHERE ms.id = $1"
        ))
        .bind(season_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Lists hydrated episodes for a series (optionally filtered by season) with caller progress.
    pub async fn list_emby_episodes_for_series(
        pool: &PgPool,
        user_id: Uuid,
        media_item_id: Uuid,
        season_id: Option<Uuid>,
        season_number: Option<i32>,
    ) -> Result<Vec<EmbyEpisodeLookup>, DbError> {
        let rows = sqlx::query_as::<_, EmbyEpisodeLookup>(concat!(
            episode_projection!(),
            r"
            WHERE ep.media_item_id = $2
              AND ($3::uuid IS NULL OR ep.season_id = $3)
              AND ($4::int IS NULL OR ep.season_number = $4)
            ORDER BY ep.season_number ASC, ep.episode_number ASC
            "
        ))
        .bind(user_id)
        .bind(media_item_id)
        .bind(season_id)
        .bind(season_number)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches a single hydrated episode by `media_episodes.id`.
    pub async fn get_emby_episode_lookup(
        pool: &PgPool,
        user_id: Uuid,
        episode_id: Uuid,
    ) -> Result<Option<EmbyEpisodeLookup>, DbError> {
        let row = sqlx::query_as::<_, EmbyEpisodeLookup>(concat!(
            episode_projection!(),
            r"
            WHERE ep.id = $2
            "
        ))
        .bind(user_id)
        .bind(episode_id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Lists episodes by parent, title, and user state before pagination.
    pub async fn list_emby_episodes_filtered(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        filters: EmbyChildFilters<'_>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<EmbyEpisodeLookup>, i64), DbError> {
        let rows = sqlx::query_as::<_, CountedEpisode>(concat!(r"
            WITH filtered AS (
                SELECT * FROM (", episode_projection!(), r"
                    WHERE ($2::uuid[] = '{}' OR mi.library_id = ANY($2))
                      AND ($3::uuid IS NULL OR $3 IN (mi.library_id, mi.id, ep.season_id))
                      AND ($6::text IS NULL OR strpos(lower(COALESCE(ep.title, '')), lower($6)) > 0
                          OR strpos(lower(mi.title), lower($6)) > 0)
                ) e WHERE ($4::bool IS NULL OR e.is_favorite = $4)
                    AND ($5::bool IS NULL OR e.is_played = $5)
            )
            SELECT page.*, counts.total FROM (SELECT count(*) AS total FROM filtered) counts
            LEFT JOIN LATERAL (
                SELECT * FROM filtered ORDER BY series_title, season_number, episode_number, episode_id
                OFFSET $7 LIMIT $8
            ) page ON TRUE
            ORDER BY page.series_title, page.season_number, page.episode_number, page.episode_id
        ")).bind(user_id).bind(allowed_library_ids).bind(filters.parent_id)
            .bind(filters.favorite).bind(filters.played).bind(filters.search_term)
            .bind(offset.max(0)).bind(limit.max(1)).fetch_all(pool).await?;
        let total = rows.first().map_or(0, |r| r.total);
        Ok((rows.into_iter().filter_map(|r| r.episode).collect(), total))
    }

    /// Lists seasons by parent, title, and user state before pagination.
    pub async fn list_emby_seasons_filtered(
        pool: &PgPool,
        user_id: Uuid,
        allowed_library_ids: &[Uuid],
        filters: EmbyChildFilters<'_>,
        offset: i64,
        limit: i64,
    ) -> Result<(Vec<(EmbySeasonLookup, SeasonUserStats)>, i64), DbError> {
        let rows = sqlx::query_as::<_, CountedSeason>(concat!(r"
            WITH season_rows AS (", season_projection!(), r"
                WHERE ($2::uuid[] = '{}' OR mi.library_id = ANY($2))
                  AND ($3::uuid IS NULL OR $3 IN (mi.library_id, mi.id))
                  AND ($6::text IS NULL OR strpos(lower(COALESCE(ms.title, '')), lower($6)) > 0
                      OR strpos(lower(mi.title), lower($6)) > 0)
            ), states AS (
                SELECT s.*, watched.playable_episodes, watched.unplayed_episodes,
                       watched.playable_episodes > 0 AND watched.unplayed_episodes = 0 AS is_played,
                       EXISTS (SELECT 1 FROM user_season_favorites uf WHERE uf.user_id = $1 AND uf.season_id = ms.id) AS is_favorite
                FROM season_rows s JOIN media_seasons ms ON ms.id = s.season_id ", season_played_join!(), r"
            ), filtered AS (
                SELECT * FROM states WHERE ($4::bool IS NULL OR is_favorite = $4)
                    AND ($5::bool IS NULL OR is_played = $5)
            )
            SELECT page.*, counts.total FROM (SELECT count(*) AS total FROM filtered) counts
            LEFT JOIN LATERAL (
                SELECT * FROM filtered ORDER BY series_title, season_number, season_id OFFSET $7 LIMIT $8
            ) page ON TRUE ORDER BY page.series_title, page.season_number, page.season_id
        ")).bind(user_id).bind(allowed_library_ids).bind(filters.parent_id)
            .bind(filters.favorite).bind(filters.played).bind(filters.search_term)
            .bind(offset.max(0)).bind(limit.max(1)).fetch_all(pool).await?;
        let total = rows.first().map_or(0, |r| r.total);
        Ok((rows.into_iter().filter_map(|r| r.entry).collect(), total))
    }

    /// Resolves the best cached image SHA-256 hex for any entity ID (`media_items`, `media_seasons`, `media_episodes`).
    pub async fn resolve_entity_image_sha(
        pool: &PgPool,
        entity_id: Uuid,
        image_type: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        let lower = image_type.to_ascii_lowercase();
        let sha_opt: Option<Option<String>> = if lower == "logo" {
            sqlx::query_scalar::<_, Option<String>>(
                r"
                SELECT COALESCE(
                    (SELECT NULLIF(metadata_json->>'logo_sha', '') FROM media_items WHERE id = $1),
                    (SELECT NULLIF(mi.metadata_json->>'logo_sha', '') FROM media_seasons ms JOIN media_items mi ON mi.id = ms.media_item_id WHERE ms.id = $1),
                    (SELECT NULLIF(mi.metadata_json->>'logo_sha', '') FROM media_episodes ep JOIN media_items mi ON mi.id = ep.media_item_id WHERE ep.id = $1)
                )
                ",
            )
            .bind(entity_id)
            .fetch_optional(pool)
            .await?
        } else if lower == "backdrop" || lower == "thumb" || lower == "art" {
            sqlx::query_scalar::<_, Option<String>>(
                r"
                SELECT COALESCE(
                    (SELECT backdrop_path FROM media_items WHERE id = $1),
                    (SELECT mi.backdrop_path FROM media_seasons ms JOIN media_items mi ON mi.id = ms.media_item_id WHERE ms.id = $1),
                    (SELECT ep.still_path FROM media_episodes ep WHERE ep.id = $1),
                    (SELECT mi.backdrop_path FROM media_episodes ep JOIN media_items mi ON mi.id = ep.media_item_id WHERE ep.id = $1)
                )
                ",
            )
            .bind(entity_id)
            .fetch_optional(pool)
            .await?
        } else {
            sqlx::query_scalar::<_, Option<String>>(
                r"
                SELECT COALESCE(
                    (SELECT poster_path FROM media_items WHERE id = $1),
                    (SELECT COALESCE(NULLIF(ms.poster_path, ''), mi.poster_path) FROM media_seasons ms JOIN media_items mi ON mi.id = ms.media_item_id WHERE ms.id = $1),
                    (SELECT COALESCE(ep.still_path, mi.poster_path) FROM media_episodes ep JOIN media_items mi ON mi.id = ep.media_item_id WHERE ep.id = $1)
                )
                ",
            )
            .bind(entity_id)
            .fetch_optional(pool)
            .await?
        };

        let Some(Some(sha)) = sha_opt else {
            return Ok(None);
        };
        let Some(asset) = crate::media::MediaRepo::get_image_asset_by_sha256(pool, &sha).await?
        else {
            return Ok(None);
        };
        Ok(Some((asset.sha256_hex, asset.mime_type)))
    }

    /// Re-exports `MediaEpisodeRecord` helper for listing episodes by item.
    pub async fn list_raw_episodes_for_item(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<MediaEpisodeRecord>, DbError> {
        let rows = sqlx::query_as::<_, MediaEpisodeRecord>(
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
        Ok(rows)
    }
}

type StreamSpecPatch = (Option<String>, Option<String>, Option<String>);

async fn load_probed_stream_patches(
    pool: &PgPool,
    probed_file_ids: &[Uuid],
) -> Result<HashMap<Uuid, StreamSpecPatch>, DbError> {
    let mut stream_patches: HashMap<Uuid, StreamSpecPatch> = HashMap::new();
    if probed_file_ids.is_empty() {
        return Ok(stream_patches);
    }
    let stream_rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            Option<i16>,
            Option<String>,
            Option<i16>,
            Option<i16>,
        ),
    >(
        r"
        SELECT media_file_id, stream_type, channels, channel_layout, bit_depth, dv_profile
        FROM media_streams
        WHERE media_file_id = ANY($1)
        ORDER BY media_file_id, stream_index ASC
        ",
    )
    .bind(probed_file_ids)
    .fetch_all(pool)
    .await?;

    for (fid, stype, channels, layout, bit_depth, dv_profile) in stream_rows {
        let entry = stream_patches.entry(fid).or_default();
        if stype == "video" {
            if entry.1.is_none()
                && let Some(depth) = bit_depth
            {
                if depth >= 12 {
                    entry.1 = Some("12bit".to_owned());
                } else if depth >= 10 {
                    entry.1 = Some("10bit".to_owned());
                }
            }
            if entry.2.is_none() && dv_profile.is_some() {
                entry.2 = Some("DV".to_owned());
            }
        } else if stype == "audio" && entry.0.is_none() {
            entry.0 = normalize_stream_channels(layout.as_deref(), channels);
        }
    }
    Ok(stream_patches)
}

fn normalize_stream_channels(layout: Option<&str>, channels: Option<i16>) -> Option<String> {
    if let Some(raw) = layout {
        let head = raw.trim().split('(').next().unwrap_or("").trim();
        let lower = head.to_ascii_lowercase();
        match lower.as_str() {
            "7.1" | "6.1" | "5.1" | "2.1" => return Some(lower),
            "stereo" | "2.0" | "downmix" => return Some("2.0".to_owned()),
            "mono" | "1.0" => return Some("1.0".to_owned()),
            _ => {}
        }
    }
    match channels {
        Some(8) => Some("7.1".to_owned()),
        Some(7) => Some("6.1".to_owned()),
        Some(6) => Some("5.1".to_owned()),
        Some(3) => Some("2.1".to_owned()),
        Some(2) => Some("2.0".to_owned()),
        Some(1) => Some("1.0".to_owned()),
        _ => None,
    }
}

/// What a media file shows, for the now-playing board.
#[derive(Debug, Clone, FromRow)]
pub struct PlayingFileLabel {
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub title: String,
    pub poster_path: Option<String>,
    pub duration_ms: Option<i64>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
}

impl PlayingFileLabel {
    /// `S01E02 · 标题`, or `None` for a film.
    #[must_use]
    pub fn episode_label(&self) -> Option<String> {
        let (season, episode) = (self.season_number?, self.episode_number?);
        let code = format!("S{season:02}E{episode:02}");
        Some(
            match self
                .episode_title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                Some(title) => format!("{code} · {title}"),
                None => code,
            },
        )
    }
}

impl PlaybackRepo {
    pub async fn describe_files(
        pool: &PgPool,
        file_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PlayingFileLabel>, DbError> {
        if file_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, PlayingFileLabel>(
            r"
            SELECT mf.id AS media_file_id, mi.id AS media_item_id, mi.title, mi.poster_path,
                   mf.duration_ms, ep.season_number, ep.episode_number, ep.title AS episode_title
            FROM media_files mf
            INNER JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN media_episodes ep ON ep.id = mf.episode_id
            WHERE mf.id = ANY($1)
            ",
        )
        .bind(file_ids)
        .fetch_all(pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.media_file_id, r)).collect())
    }

    /// The best current file of the episode after the one `media_file_id` plays.
    pub async fn next_episode_file(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Option<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT nf.id
            FROM media_files cur
            INNER JOIN media_episodes ce ON ce.id = cur.episode_id
            INNER JOIN media_episodes ne ON ne.media_item_id = ce.media_item_id
                 AND ne.season_number > 0
                 AND (ne.season_number, ne.episode_number) > (ce.season_number, ce.episode_number)
            INNER JOIN media_files nf ON nf.episode_id = ne.id AND nf.is_current = TRUE
            WHERE cur.id = $1
            ORDER BY ne.season_number, ne.episode_number, nf.washing_score DESC
            LIMIT 1
            ",
        )
        .bind(media_file_id)
        .fetch_optional(pool)
        .await?)
    }
}

#[cfg(test)]
mod emby_db_tests {
    use super::*;
    use crate::{LibraryPreviewRepo, MIGRATOR, MediaRepo};

    #[tokio::test]
    #[ignore = "requires a separately created PostgreSQL 18 test database"]
    #[allow(clippy::too_many_lines)]
    async fn emby_state_and_scoped_delete_on_pg18() {
        let url = std::env::var("MERIDIAN_EMBY_TEST_DATABASE_URL")
            .expect("explicit isolated database URL");
        let pool = PgPool::connect(&url).await.unwrap();
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            name.starts_with("meridian_test_emby_"),
            "refusing to write to a non-test database"
        );
        MIGRATOR.run(&pool).await.unwrap();
        let user: Uuid = sqlx::query_scalar("INSERT INTO users (username,password_hash,role) VALUES ('emby-test','unused','member') RETURNING id").fetch_one(&pool).await.unwrap();
        let lib: Uuid = sqlx::query_scalar("INSERT INTO libraries (name,media_kind,root_path) VALUES ('EmbTest','tv','/fixtures') RETURNING id").fetch_one(&pool).await.unwrap();
        let artwork = "a".repeat(64);
        let still = "b".repeat(64);
        let item: Uuid = sqlx::query_scalar("INSERT INTO media_items (library_id,media_kind,media_source,media_external_id,title,poster_path) VALUES ($1,'tv','manual','series','Show',$2) RETURNING id").bind(lib).bind(&artwork).fetch_one(&pool).await.unwrap();
        let movie: Uuid = sqlx::query_scalar("INSERT INTO media_items (library_id,media_kind,media_source,media_external_id,title,poster_path) VALUES ($1,'movie','manual','movie','Movie',$2) RETURNING id").bind(lib).bind(&artwork).fetch_one(&pool).await.unwrap();
        let season: Uuid = sqlx::query_scalar(
            "INSERT INTO media_seasons (media_item_id,season_number) VALUES ($1,1) RETURNING id",
        )
        .bind(item)
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut episodes = Vec::new();
        let mut files = Vec::new();
        for n in 1_i32..=2 {
            let ep: Uuid = sqlx::query_scalar("INSERT INTO media_episodes (media_item_id,season_id,season_number,episode_number,title,still_path) VALUES ($1,$2,1,$3,'Episode',$4) RETURNING id").bind(item).bind(season).bind(n).bind((n == 1).then_some(&still)).fetch_one(&pool).await.unwrap();
            let file: Uuid = sqlx::query_scalar("INSERT INTO media_files (media_item_id,episode_id,local_or_strm_path) VALUES ($1,$2,$3) RETURNING id").bind(item).bind(ep).bind(format!("/fixtures/{n}.strm")).fetch_one(&pool).await.unwrap();
            episodes.push(ep);
            files.push(file);
        }
        sqlx::query("INSERT INTO media_files (media_item_id,local_or_strm_path) VALUES ($1,'/fixtures/movie.strm')").bind(movie).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO organize_logs (source_path,media_item_id,media_file_id,status) VALUES ('fixture',$1,$2,'indexed')").bind(item).bind(files[0]).execute(&pool).await.unwrap();
        for sha in [&artwork, &still] {
            crate::MediaRepo::upsert_image_asset(
                &pool,
                &format!("https://example.com/{sha}.jpg"),
                sha,
                "image/jpeg",
                None,
                None,
                &[],
            )
            .await
            .unwrap();
        }
        PlaybackRepo::set_favorite(&pool, user, movie, true)
            .await
            .unwrap();
        PlaybackRepo::set_item_played(&pool, user, movie, None, true, "emby_compat")
            .await
            .unwrap();
        PlaybackRepo::set_season_favorite(&pool, user, season, true)
            .await
            .unwrap();
        PlaybackRepo::set_episode_favorite(&pool, user, episodes[1], true)
            .await
            .unwrap();
        PlaybackRepo::set_episode_played(&pool, user, episodes[0], true, "emby_compat")
            .await
            .unwrap();
        assert_eq!(
            PlaybackRepo::get_item_play_stats(&pool, user, item)
                .await
                .unwrap(),
            (2, 1, false)
        );
        assert_eq!(
            PlaybackRepo::list_next_up(&pool, user, &[lib], 10)
                .await
                .unwrap()[0]
                .episode_id,
            episodes[1]
        );
        assert!(
            PlaybackRepo::list_next_up(&pool, user, &[lib], 10)
                .await
                .unwrap()[0]
                .is_favorite
        );
        let kids = EmbyChildFilters {
            parent_id: Some(season),
            favorite: Some(true),
            played: Some(false),
            ..Default::default()
        };
        let (rows, total) =
            PlaybackRepo::list_emby_episodes_filtered(&pool, user, &[lib], kids, 0, 10)
                .await
                .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].episode_id, episodes[1]);
        let (rows, total) =
            PlaybackRepo::list_emby_episodes_filtered(&pool, user, &[lib], kids, 10, 10)
                .await
                .unwrap();
        assert!(rows.is_empty());
        assert_eq!(total, 1);
        let kids = EmbyChildFilters {
            parent_id: Some(item),
            favorite: Some(true),
            played: Some(false),
            ..Default::default()
        };
        let (rows, total) =
            PlaybackRepo::list_emby_seasons_filtered(&pool, user, &[lib], kids, 0, 10)
                .await
                .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].1.unplayed_episodes, 1);
        assert_eq!(
            PlaybackRepo::list_season_user_stats(&pool, user, item)
                .await
                .unwrap()[&season]
                .unplayed_episodes,
            1
        );
        let filters = CinemaItemFilters {
            favorites_of: Some(user),
            played: Some(true),
            ..Default::default()
        };
        for q in [None, Some("Movie")] {
            let (cards, total) = PlaybackRepo::list_cinema_items(
                &pool,
                user,
                &[lib],
                None,
                None,
                q,
                "updated",
                0,
                50,
                filters,
            )
            .await
            .unwrap();
            assert_eq!(total, 1);
            assert_eq!(cards[0].item.id, movie);
            assert!(cards[0].is_played && cards[0].is_favorite);
        }
        PlaybackRepo::set_season_played(&pool, user, season, true, "emby_compat")
            .await
            .unwrap();
        assert_eq!(
            PlaybackRepo::get_item_play_stats(&pool, user, item)
                .await
                .unwrap(),
            (2, 0, true)
        );
        let scope = MediaRepo::resolve_delete_scope(&pool, episodes[0])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            MediaRepo::list_delete_target_files(&pool, &scope)
                .await
                .unwrap()[0]
                .media_file_id,
            files[0]
        );
        let images = MediaRepo::collect_candidate_image_shas(&pool, &scope, false)
            .await
            .unwrap();
        let account: Uuid = sqlx::query_scalar("INSERT INTO storage_accounts (driver_type,display_name,account_role) VALUES ('p115','test','primary') RETURNING id").fetch_one(&pool).await.unwrap();
        let mut nodes = Vec::new();
        for (file, id, share) in [
            (files[0], "share:test:1", "test"),
            (files[1], "share:test:2", "test"),
        ] {
            let node: Uuid = sqlx::query_scalar("INSERT INTO storage_nodes (account_id,remote_id,share_code,name,is_dir,is_zero_byte_share,size_bytes) VALUES ($1,$2,$3,$2,FALSE,TRUE,42) RETURNING id").bind(account).bind(id).bind(share).fetch_one(&pool).await.unwrap();
            sqlx::query("UPDATE media_files SET storage_node_id = $2, probe_status = 'failed' WHERE id = $1").bind(file).bind(node).execute(&pool).await.unwrap();
            nodes.push(node);
        }
        let listed = LibraryPreviewRepo::episodes(&pool, item).await.unwrap();
        assert_eq!(
            listed.iter().map(|e| e.id).collect::<Vec<_>>(),
            episodes[..2]
        );
        assert!(listed.iter().all(|e| e.from_share && e.unreadable));
        let (logs, purged) = MediaRepo::commit_media_delete(
            &pool,
            &scope,
            &files[..1],
            &[],
            &nodes[..1],
            &[],
            &images,
            true,
        )
        .await
        .unwrap();
        assert_eq!(logs, 1);
        let deleted = MediaRepo::list_deleted_share_fingerprints(&pool, "test")
            .await
            .unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted["share:test:1"].size_bytes, 42);
        assert_eq!(purged, [still]);
        assert!(
            MediaRepo::resolve_delete_scope(&pool, episodes[0])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            MediaRepo::resolve_delete_scope(&pool, episodes[1])
                .await
                .unwrap()
                .is_some()
        );
        let scope = MediaRepo::resolve_delete_scope(&pool, item)
            .await
            .unwrap()
            .unwrap();
        let images = MediaRepo::collect_candidate_image_shas(&pool, &scope, true)
            .await
            .unwrap();
        let (_, purged) = MediaRepo::commit_media_delete(
            &pool,
            &scope,
            &files[1..],
            &[],
            &nodes[1..],
            &[],
            &images,
            false,
        )
        .await
        .unwrap();
        let deleted = MediaRepo::list_deleted_share_fingerprints(&pool, "test")
            .await
            .unwrap();
        assert_eq!(deleted.len(), 1, "upkeep deletes are not remembered");
        assert!(purged.is_empty());
        assert!(
            MediaRepo::get_image_asset_by_sha256(&pool, &artwork)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            MediaRepo::resolve_delete_scope(&pool, season)
                .await
                .unwrap()
                .is_none()
        );
    }
}
