//! `TMDb` season totals and airing position of series, compared with the episodes in the
//! library to show how complete each series is.

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::DbError;

/// Episode total of one `TMDb` season, announced but unaired episodes included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonTotal {
    pub season_number: i32,
    pub episode_count: i32,
    pub air_date: Option<String>,
}

/// Stored snapshot of a series.
#[derive(Debug, Clone, FromRow)]
pub struct SeriesProgressRecord {
    pub tmdb_id: i64,
    /// `TMDb` status, such as `Returning Series` or `Ended`.
    pub status: Option<String>,
    #[sqlx(json)]
    pub seasons: Vec<SeasonTotal>,
    /// Season and episode number of the latest aired episode.
    pub last_season: Option<i32>,
    pub last_episode: Option<i32>,
    /// Season, episode number and air date of the next announced episode.
    pub next_season: Option<i32>,
    pub next_episode: Option<i32>,
    pub next_air_date: Option<Date>,
    pub fetched_at: OffsetDateTime,
}

/// A subscription of one season of a series.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SeasonSubscription {
    pub id: Uuid,
    pub target_season: i32,
    pub state: String,
}

pub struct SeriesProgressRepo;

impl SeriesProgressRepo {
    /// Stores the snapshot of `record.tmdb_id`, replacing the previous one.
    pub async fn upsert(pool: &PgPool, record: &SeriesProgressRecord) -> Result<(), DbError> {
        sqlx::query(
            r"
            INSERT INTO series_progress (
                tmdb_id, status, seasons, last_season, last_episode,
                next_season, next_episode, next_air_date, fetched_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
            ON CONFLICT (tmdb_id) DO UPDATE
            SET status = EXCLUDED.status,
                seasons = EXCLUDED.seasons,
                last_season = EXCLUDED.last_season,
                last_episode = EXCLUDED.last_episode,
                next_season = EXCLUDED.next_season,
                next_episode = EXCLUDED.next_episode,
                next_air_date = EXCLUDED.next_air_date,
                fetched_at = now()
            ",
        )
        .bind(record.tmdb_id)
        .bind(record.status.as_deref())
        .bind(Json(&record.seasons))
        .bind(record.last_season)
        .bind(record.last_episode)
        .bind(record.next_season)
        .bind(record.next_episode)
        .bind(record.next_air_date)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Snapshots of the given series; series never fetched are left out.
    pub async fn by_ids(
        pool: &PgPool,
        tmdb_ids: &[i64],
    ) -> Result<Vec<SeriesProgressRecord>, DbError> {
        Ok(sqlx::query_as::<_, SeriesProgressRecord>(
            r"
            SELECT tmdb_id, status, seasons, last_season, last_episode,
                   next_season, next_episode, next_air_date, fetched_at
            FROM series_progress
            WHERE tmdb_id = ANY($1)
            ",
        )
        .bind(tmdb_ids)
        .fetch_all(pool)
        .await?)
    }

    /// `TMDb` series in the library whose snapshot is missing or due: daily while the series
    /// airs, weekly once it has ended. Missing ones come first.
    pub async fn due_ids(pool: &PgPool, limit: i64) -> Result<Vec<i64>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT ids.tmdb_id
            FROM (
                SELECT DISTINCT media_external_id::bigint AS tmdb_id
                FROM media_items
                WHERE media_source = 'tmdb' AND media_kind IN ('tv', 'anime')
                  AND media_external_id ~ '^[0-9]{1,18}$'
            ) ids
            LEFT JOIN series_progress sp ON sp.tmdb_id = ids.tmdb_id
            WHERE sp.tmdb_id IS NULL
               OR sp.fetched_at < now() - interval '7 days'
               OR (coalesce(sp.status, '') NOT IN ('Ended', 'Canceled')
                   AND sp.fetched_at < now() - interval '20 hours')
            ORDER BY sp.fetched_at NULLS FIRST
            LIMIT $1
            ",
        )
        .bind(limit)
        .fetch_all(pool)
        .await?)
    }

    /// `(media_item_id, season_number, episode_number)` of every regular episode of the given
    /// titles that has a current file.
    pub async fn indexed_episodes(
        pool: &PgPool,
        item_ids: &[Uuid],
    ) -> Result<Vec<(Uuid, i32, i32)>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT DISTINCT e.media_item_id, e.season_number, e.episode_number
            FROM media_episodes e
            JOIN media_files f ON f.episode_id = e.id AND f.is_current
            WHERE e.media_item_id = ANY($1) AND e.season_number > 0
            ",
        )
        .bind(item_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Live season subscriptions of a `TMDb` series, newest first.
    pub async fn season_subscriptions(
        pool: &PgPool,
        tmdb_id: i64,
        media_kind: &str,
    ) -> Result<Vec<SeasonSubscription>, DbError> {
        Ok(sqlx::query_as::<_, SeasonSubscription>(
            r"
            SELECT id, target_season, state
            FROM subscriptions
            WHERE media_source = 'tmdb' AND media_external_id = $1::text
              AND media_kind = $2 AND target_season IS NOT NULL AND state <> 'rejected'
            ORDER BY created_at DESC
            ",
        )
        .bind(tmdb_id.to_string())
        .bind(media_kind)
        .fetch_all(pool)
        .await?)
    }
}
