//! Typed repository for subscription acquisitions: releases a search plugin found and a
//! downloader is fetching (`FR-07` subscription loop).

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// One `acquisitions` row with its subscription title.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AcquisitionRecord {
    pub id: Uuid,
    pub subscription_id: Option<Uuid>,
    /// Title of the subscription, or of the library work being upgraded.
    pub subscription_title: Option<String>,
    pub media_item_id: Option<Uuid>,
    pub season: Option<i32>,
    pub episodes: Vec<i32>,
    pub release_name: String,
    pub size_bytes: Option<i64>,
    #[serde(skip_serializing)]
    pub link: String,
    pub info_hash: Option<String>,
    pub score: Option<i32>,
    pub source: Option<String>,
    pub downloader_plugin_id: String,
    pub downloader_instance_id: Option<Uuid>,
    pub task_id: Option<String>,
    #[serde(skip_serializing)]
    pub target: Value,
    pub status: String,
    pub progress: f32,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
}

/// Parameters for recording a submitted download.
#[derive(Debug, Clone)]
pub struct NewAcquisitionParams<'a> {
    pub subscription_id: Option<Uuid>,
    /// The library work this upgrades, when it is not for a subscription.
    pub media_item_id: Option<Uuid>,
    pub season: Option<i32>,
    pub episodes: &'a [i32],
    pub release_name: &'a str,
    pub size_bytes: Option<i64>,
    pub link: &'a str,
    pub info_hash: Option<&'a str>,
    pub score: Option<i32>,
    pub source: Option<&'a str>,
    pub downloader_plugin_id: &'a str,
    pub downloader_instance_id: Option<Uuid>,
    pub task_id: Option<&'a str>,
    pub target: &'a Value,
}

/// Points booked against a channel and a work.
#[derive(Debug, Clone, Copy)]
pub struct PointSpend<'a> {
    pub release_name: &'a str,
    pub points: i32,
    /// `instance_slug` of the search plugin.
    pub channel: &'a str,
    /// Identity of the work, when known.
    pub work: Option<&'a str>,
}

macro_rules! acquisition_select {
    ($tail:literal) => {
        concat!(
            "SELECT a.id, a.subscription_id, COALESCE(s.title, mi.title) AS subscription_title, ",
            "a.media_item_id, a.season, a.episodes, ",
            "a.release_name, a.size_bytes, a.link, a.info_hash, a.score, a.source, ",
            "a.downloader_plugin_id, a.downloader_instance_id, a.task_id, a.target, a.status, a.progress, ",
            "a.error, a.created_at, a.updated_at, a.finished_at ",
            "FROM acquisitions a LEFT JOIN subscriptions s ON s.id = a.subscription_id ",
            "LEFT JOIN media_items mi ON mi.id = a.media_item_id ",
            $tail
        )
    };
}

/// Stateless repository for `acquisitions`.
pub struct AcquisitionRepo;

impl AcquisitionRepo {
    /// Records a download handed to a downloader. A subscription removed meanwhile is left out.
    pub async fn create(pool: &PgPool, p: &NewAcquisitionParams<'_>) -> Result<Uuid, DbError> {
        let id: Uuid = sqlx::query_scalar(
            r"
            INSERT INTO acquisitions (subscription_id, season, episodes, release_name, size_bytes,
                link, info_hash, score, source, downloader_plugin_id, downloader_instance_id, task_id,
                target, media_item_id)
            VALUES ((SELECT id FROM subscriptions WHERE id = $1),
                    $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                    (SELECT id FROM media_items WHERE id = $14))
            RETURNING id
            ",
        )
        .bind(p.subscription_id)
        .bind(p.season)
        .bind(p.episodes)
        .bind(p.release_name)
        .bind(p.size_bytes)
        .bind(p.link)
        .bind(p.info_hash)
        .bind(p.score)
        .bind(p.source)
        .bind(p.downloader_plugin_id)
        .bind(p.downloader_instance_id)
        .bind(p.task_id)
        .bind(p.target)
        .bind(p.media_item_id)
        .fetch_one(pool)
        .await?;
        Ok(id)
    }

    /// Newest first, optionally for one subscription.
    pub async fn list(
        pool: &PgPool,
        subscription_id: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<AcquisitionRecord>, DbError> {
        Ok(sqlx::query_as::<_, AcquisitionRecord>(acquisition_select!(
            "WHERE ($1::uuid IS NULL OR a.subscription_id = $1) ORDER BY a.created_at DESC, a.id DESC LIMIT $2"
        ))
        .bind(subscription_id)
        .bind(limit.clamp(1, 500))
        .fetch_all(pool)
        .await?)
    }

    /// Downloads still in progress.
    pub async fn list_active(pool: &PgPool) -> Result<Vec<AcquisitionRecord>, DbError> {
        Ok(sqlx::query_as::<_, AcquisitionRecord>(acquisition_select!(
            "WHERE a.status = 'downloading' ORDER BY a.created_at"
        ))
        .fetch_all(pool)
        .await?)
    }

    /// Every acquisition of one subscription (used to avoid repeating attempts).
    pub async fn for_subscription(
        pool: &PgPool,
        subscription_id: Uuid,
    ) -> Result<Vec<AcquisitionRecord>, DbError> {
        Ok(sqlx::query_as::<_, AcquisitionRecord>(acquisition_select!(
            "WHERE a.subscription_id = $1 ORDER BY a.created_at"
        ))
        .bind(subscription_id)
        .fetch_all(pool)
        .await?)
    }

    /// Every upgrade fetched for one library work.
    pub async fn for_media_item(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<AcquisitionRecord>, DbError> {
        Ok(sqlx::query_as::<_, AcquisitionRecord>(acquisition_select!(
            "WHERE a.media_item_id = $1 ORDER BY a.created_at"
        ))
        .bind(media_item_id)
        .fetch_all(pool)
        .await?)
    }

    /// Works upgrades were fetched for since `since`: what is being organized is likely theirs.
    pub async fn recent_upgrade_items(
        pool: &PgPool,
        since: OffsetDateTime,
    ) -> Result<Vec<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT media_item_id FROM acquisitions
             WHERE media_item_id IS NOT NULL AND status <> 'failed' AND updated_at > $1",
        )
        .bind(since)
        .fetch_all(pool)
        .await?)
    }

    /// Updates the progress of a running download.
    pub async fn set_progress(pool: &PgPool, id: Uuid, progress: f32) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE acquisitions SET progress = $2, updated_at = now() WHERE id = $1 AND status = 'downloading'",
        )
        .bind(id)
        .bind(progress)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Ends a download as `done` or `failed`; returns false when it already ended.
    pub async fn finish(
        pool: &PgPool,
        id: Uuid,
        status: &str,
        error: Option<&str>,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            r"
            UPDATE acquisitions
            SET status = $2, error = $3, finished_at = now(), updated_at = now(),
                progress = CASE WHEN $2 = 'done' THEN 100 ELSE progress END
            WHERE id = $1 AND status = 'downloading'
            ",
        )
        .bind(id)
        .bind(status)
        .bind(error)
        .execute(pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Deletes finished records; running downloads are kept.
    pub async fn delete_finished(pool: &PgPool, ids: &[Uuid]) -> Result<u64, DbError> {
        let res =
            sqlx::query("DELETE FROM acquisitions WHERE id = ANY($1) AND status <> 'downloading'")
                .bind(ids)
                .execute(pool)
                .await?;
        Ok(res.rows_affected())
    }

    /// Points spent within the last 24 hours, per channel; `None` holds spends booked before
    /// channels were told apart.
    pub async fn points_spent_today(
        pool: &PgPool,
    ) -> Result<HashMap<Option<String>, i64>, DbError> {
        Ok(sqlx::query_as::<_, (Option<String>, i64)>(
            "SELECT channel, SUM(points) FROM point_spends
             WHERE created_at > now() - INTERVAL '24 hours' GROUP BY channel",
        )
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect())
    }

    /// Points ever spent on one work, per channel.
    pub async fn points_spent_on(
        pool: &PgPool,
        work: &str,
    ) -> Result<HashMap<String, i64>, DbError> {
        Ok(sqlx::query_as::<_, (String, i64)>(
            "SELECT channel, SUM(points) FROM point_spends
             WHERE work = $1 AND channel IS NOT NULL GROUP BY channel",
        )
        .bind(work)
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect())
    }

    /// `(work, channel, release, points)` ever spent on each of `works`.
    pub async fn points_spent_on_each(
        pool: &PgPool,
        works: &[String],
    ) -> Result<Vec<(String, String, String, i64)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT work, channel, release_name, SUM(points) FROM point_spends
             WHERE work = ANY($1) AND channel IS NOT NULL
             GROUP BY work, channel, release_name ORDER BY work, channel, release_name",
        )
        .bind(works)
        .fetch_all(pool)
        .await?)
    }

    /// Books points about to be spent; see [`Self::refund_points`].
    pub async fn spend_points(pool: &PgPool, spend: &PointSpend<'_>) -> Result<Uuid, DbError> {
        Ok(sqlx::query_scalar(
            "INSERT INTO point_spends (release_name, points, channel, work)
             VALUES ($1, $2, $3, $4) RETURNING id",
        )
        .bind(spend.release_name)
        .bind(spend.points)
        .bind(spend.channel)
        .bind(spend.work)
        .fetch_one(pool)
        .await?)
    }

    /// Takes back a booking when the site certainly charged nothing.
    pub async fn refund_points(pool: &PgPool, id: Uuid) -> Result<(), DbError> {
        sqlx::query("DELETE FROM point_spends WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Remembers that better versions of a season (`-1` for a film) were looked for just now.
    pub async fn mark_upgrade_checked(
        pool: &PgPool,
        media_item_id: Uuid,
        season: i32,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO upgrade_checks (media_item_id, season)
             SELECT id, $2 FROM media_items WHERE id = $1
             ON CONFLICT (media_item_id, season) DO UPDATE SET checked_at = now()",
        )
        .bind(media_item_id)
        .bind(season)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Works and seasons (`-1` for a film) holding an unlocked file below `stop_score`, longest
    /// unchecked first. Only `TMDb` works: channels are asked by that id.
    pub async fn upgrade_candidates(
        pool: &PgPool,
        stop_score: i32,
        checked_before: OffsetDateTime,
        limit: i64,
    ) -> Result<Vec<(Uuid, i32)>, DbError> {
        Ok(sqlx::query_as::<_, (Uuid, i32)>(
            r"
            SELECT w.id, w.season FROM (
                SELECT DISTINCT mi.id, COALESCE(ep.season_number, -1) AS season
                FROM media_files mf
                JOIN media_items mi ON mi.id = mf.media_item_id
                LEFT JOIN media_episodes ep ON ep.id = mf.episode_id
                WHERE mf.is_current AND NOT mf.manual_locked AND mf.washing_score < $1
                  AND mi.media_source = 'tmdb'
                  AND (mi.media_kind = 'movie') = (ep.id IS NULL)
                  AND COALESCE(ep.season_number, 1) > 0
            ) w
            LEFT JOIN upgrade_checks c ON c.media_item_id = w.id AND c.season = w.season
            WHERE c.checked_at IS NULL OR c.checked_at < $2
            ORDER BY c.checked_at NULLS FIRST, w.id, w.season
            LIMIT $3
            ",
        )
        .bind(stop_score)
        .bind(checked_before)
        .bind(limit)
        .fetch_all(pool)
        .await?)
    }
}
