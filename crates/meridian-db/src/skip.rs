//! FR-05 skip intro / credits rules (`media_skip_rules`) and the per-file marker sources.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::DbError;

/// Skip rule for a whole work (`season_number = None`) or one season.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SkipRuleRecord {
    pub media_item_id: Uuid,
    pub season_number: Option<i32>,
    pub intro_start_ms: i32,
    pub intro_end_ms: i32,
    pub credits_ms: i32,
}

/// Everything needed to resolve one file's skip markers, gathered in a single query.
#[derive(Debug, Clone, FromRow)]
pub struct SkipSourceRow {
    pub duration_ms: Option<i64>,
    pub ep_intro_start_ms: Option<i32>,
    pub ep_intro_end_ms: Option<i32>,
    pub ep_outro_start_ms: Option<i32>,
    pub season_intro_start_ms: Option<i32>,
    pub season_intro_end_ms: Option<i32>,
    pub season_credits_ms: Option<i32>,
    pub item_intro_start_ms: Option<i32>,
    pub item_intro_end_ms: Option<i32>,
    pub item_credits_ms: Option<i32>,
    pub chapters_json: Option<Value>,
}

pub struct SkipRepo;

impl SkipRepo {
    /// Lists a work's rules (whole-work rule first, then seasons ascending).
    pub async fn list_for_item(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<SkipRuleRecord>, DbError> {
        Ok(sqlx::query_as::<_, SkipRuleRecord>(
            r"
            SELECT media_item_id, season_number, intro_start_ms, intro_end_ms, credits_ms
            FROM media_skip_rules
            WHERE media_item_id = $1
            ORDER BY season_number ASC NULLS FIRST
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?)
    }

    /// Creates or replaces a rule; an all-zero rule deletes it instead.
    pub async fn save(pool: &PgPool, rule: &SkipRuleRecord) -> Result<(), DbError> {
        if rule.intro_end_ms <= rule.intro_start_ms && rule.credits_ms == 0 {
            sqlx::query(
                "DELETE FROM media_skip_rules WHERE media_item_id = $1 AND season_number IS NOT DISTINCT FROM $2",
            )
            .bind(rule.media_item_id)
            .bind(rule.season_number)
            .execute(pool)
            .await?;
            return Ok(());
        }
        sqlx::query(
            r"
            INSERT INTO media_skip_rules
                (media_item_id, season_number, intro_start_ms, intro_end_ms, credits_ms)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (media_item_id, season_number) DO UPDATE SET
                intro_start_ms = EXCLUDED.intro_start_ms,
                intro_end_ms = EXCLUDED.intro_end_ms,
                credits_ms = EXCLUDED.credits_ms,
                updated_at = now()
            ",
        )
        .bind(rule.media_item_id)
        .bind(rule.season_number)
        .bind(rule.intro_start_ms)
        .bind(rule.intro_end_ms)
        .bind(rule.credits_ms)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Gathers episode markers, season / whole-work rules and probed chapters for one media file.
    pub async fn sources_for_file(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Option<SkipSourceRow>, DbError> {
        Ok(sqlx::query_as::<_, SkipSourceRow>(
            r"
            SELECT COALESCE(mf.duration_ms, pc.duration_ms) AS duration_ms,
                   e.intro_start_ms AS ep_intro_start_ms,
                   e.intro_end_ms AS ep_intro_end_ms,
                   e.outro_start_ms AS ep_outro_start_ms,
                   rs.intro_start_ms AS season_intro_start_ms,
                   rs.intro_end_ms AS season_intro_end_ms,
                   rs.credits_ms AS season_credits_ms,
                   ri.intro_start_ms AS item_intro_start_ms,
                   ri.intro_end_ms AS item_intro_end_ms,
                   ri.credits_ms AS item_credits_ms,
                   pc.chapters_json
            FROM media_files mf
            LEFT JOIN media_episodes e ON e.id = mf.episode_id
            LEFT JOIN media_skip_rules rs
                   ON rs.media_item_id = mf.media_item_id
                  AND e.season_number IS NOT NULL
                  AND rs.season_number = e.season_number
            LEFT JOIN media_skip_rules ri
                   ON ri.media_item_id = mf.media_item_id AND ri.season_number IS NULL
            LEFT JOIN media_probe_cache pc
                   ON pc.sha1 = mf.sha1 AND pc.size_bytes = mf.size_bytes
            WHERE mf.id = $1
            ",
        )
        .bind(media_file_id)
        .fetch_optional(pool)
        .await?)
    }
}
