//! Typed `PostgreSQL` repository for media subscriptions and family media requests (`FR-04`).

use std::collections::HashMap;

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Database projection of a `subscriptions` row.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SubscriptionRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub media_source: String,
    pub media_external_id: String,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub overview: Option<String>,
    pub state: String,
    pub washing_preset_ref: Option<String>,
    pub target_season: Option<i32>,
    pub missing_episodes: Vec<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_search_at: Option<OffsetDateTime>,
    /// What the last automatic search came to, for the subscription list.
    pub last_search_note: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Parameters for creating a tracked subscription row.
#[derive(Debug, Clone)]
pub struct NewSubscriptionParams<'a> {
    pub user_id: Uuid,
    pub media_source: &'a str,
    pub media_external_id: &'a str,
    pub media_kind: &'a str,
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    pub release_year: Option<i16>,
    pub poster_path: Option<&'a str>,
    pub overview: Option<&'a str>,
    pub state: &'a str,
    pub target_season: Option<i32>,
    pub missing_episodes: &'a [i32],
}

/// Database projection of a `media_requests` row joined with requester username.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct MediaRequestRecord {
    pub id: Uuid,
    pub requester_id: Uuid,
    pub requester_username: String,
    pub media_source: String,
    pub media_external_id: String,
    pub media_kind: String,
    pub title: String,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub note: Option<String>,
    pub status: String,
    pub reviewer_id: Option<Uuid>,
    pub subscription_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Parameters for inserting a family media request.
#[derive(Debug, Clone)]
pub struct NewMediaRequestParams<'a> {
    pub requester_id: Uuid,
    pub media_source: &'a str,
    pub media_external_id: &'a str,
    pub media_kind: &'a str,
    pub title: &'a str,
    pub release_year: Option<i16>,
    pub poster_path: Option<&'a str>,
    pub note: Option<&'a str>,
}

/// Repository for `subscriptions`, `media_requests`, and library cross-reference lookups.
pub struct DiscoverRepo;

macro_rules! subscription_cols {
    () => {
        "id, user_id, media_source, media_external_id, media_kind, \
         title, original_title, release_year, poster_path, overview, \
         state, washing_preset_ref, target_season, missing_episodes, \
         last_search_at, last_search_note, created_at, updated_at"
    };
}

impl DiscoverRepo {
    /// Maps `(media_external_id, media_kind)` -> `media_items.id` for items already in local libraries.
    pub async fn find_indexed_external_ids(
        pool: &PgPool,
        source: &str,
        external_ids: &[String],
    ) -> Result<HashMap<(String, String), Uuid>, DbError> {
        if external_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query_as::<_, (String, String, Uuid)>(
            r"
            SELECT media_external_id, media_kind, id
            FROM media_items
            WHERE media_source = $1
              AND media_external_id = ANY($2)
            ",
        )
        .bind(source)
        .bind(external_ids)
        .fetch_all(pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(ext_id, kind, id)| ((ext_id, kind), id))
            .collect())
    }

    /// Whether a film has a file in the library.
    pub async fn movie_in_library(
        pool: &PgPool,
        source: &str,
        external_id: &str,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT EXISTS (
                SELECT 1 FROM media_items mi
                JOIN media_files mf ON mf.media_item_id = mi.id AND mf.is_current
                WHERE mi.media_source = $1 AND mi.media_external_id = $2
                  AND mi.media_kind = 'movie')
            ",
        )
        .bind(source)
        .bind(external_id)
        .fetch_one(pool)
        .await?)
    }

    /// Lists indexed episode numbers for a given `media_source`/`media_external_id` and season.
    pub async fn list_indexed_episode_numbers(
        pool: &PgPool,
        source: &str,
        external_id: &str,
        season_number: i32,
    ) -> Result<Vec<i32>, DbError> {
        let rows = sqlx::query_scalar::<_, i32>(
            r"
            SELECT DISTINCT ep.episode_number
            FROM media_episodes ep
            INNER JOIN media_items mi ON mi.id = ep.media_item_id
            INNER JOIN media_files mf ON mf.episode_id = ep.id AND mf.is_current = TRUE
            WHERE mi.media_source = $1
              AND mi.media_external_id = $2
              AND ep.season_number = $3
            ORDER BY ep.episode_number ASC
            ",
        )
        .bind(source)
        .bind(external_id)
        .bind(season_number)
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Lists subscriptions ordered by latest update.
    pub async fn list_subscriptions(
        pool: &PgPool,
        user_id_filter: Option<Uuid>,
        state_filter: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<SubscriptionRecord>, DbError> {
        let safe_limit = limit.clamp(1, 200);
        let clean_state = state_filter.map(str::trim).filter(|s| !s.is_empty());
        let rows = sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "SELECT ",
            subscription_cols!(),
            " FROM subscriptions \
             WHERE ($1::uuid IS NULL OR user_id = $1) \
               AND ($2::text IS NULL OR state = $2) \
             ORDER BY updated_at DESC, id DESC \
             LIMIT $3 OFFSET $4"
        ))
        .bind(user_id_filter)
        .bind(clean_state)
        .bind(safe_limit)
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Fetches a single subscription by primary key.
    pub async fn find_subscription_by_id(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<SubscriptionRecord>, DbError> {
        let row = sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "SELECT ",
            subscription_cols!(),
            " FROM subscriptions WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Creates a subscription if none exists for `(media_source, media_external_id, media_kind, target_season)`,
    /// returning `(record, created_flag)`.
    pub async fn create_or_get_subscription(
        pool: &PgPool,
        params: NewSubscriptionParams<'_>,
    ) -> Result<(SubscriptionRecord, bool), DbError> {
        let existing = sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "SELECT ",
            subscription_cols!(),
            " FROM subscriptions \
             WHERE media_source = $1 \
               AND media_external_id = $2 \
               AND media_kind = $3 \
               AND state <> 'rejected' \
               AND ($4::int IS NULL AND target_season IS NULL OR target_season = $4) \
             ORDER BY created_at DESC LIMIT 1"
        ))
        .bind(params.media_source)
        .bind(params.media_external_id)
        .bind(params.media_kind)
        .bind(params.target_season)
        .fetch_optional(pool)
        .await?;

        if let Some(found) = existing {
            return Ok((found, false));
        }

        let id = Uuid::now_v7();
        let inserted = sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "INSERT INTO subscriptions ( \
                 id, user_id, media_source, media_external_id, media_kind, \
                 title, original_title, release_year, poster_path, overview, \
                 state, target_season, missing_episodes \
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
             RETURNING ",
            subscription_cols!()
        ))
        .bind(id)
        .bind(params.user_id)
        .bind(params.media_source)
        .bind(params.media_external_id)
        .bind(params.media_kind)
        .bind(params.title)
        .bind(params.original_title)
        .bind(params.release_year)
        .bind(params.poster_path)
        .bind(params.overview)
        .bind(params.state)
        .bind(params.target_season)
        .bind(params.missing_episodes)
        .fetch_one(pool)
        .await?;
        Ok((inserted, true))
    }

    /// Updates subscription state and optional missing episode numbers.
    pub async fn update_subscription_state(
        pool: &PgPool,
        id: Uuid,
        state: &str,
        missing_episodes: Option<&[i32]>,
    ) -> Result<Option<SubscriptionRecord>, DbError> {
        let row = sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "UPDATE subscriptions \
             SET state = $2, \
                 missing_episodes = COALESCE($3, missing_episodes), \
                 updated_at = now() \
             WHERE id = $1 \
             RETURNING ",
            subscription_cols!()
        ))
        .bind(id)
        .bind(state)
        .bind(missing_episodes)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Notes what an automatic search came to, without moving the subscription in the list.
    pub async fn note_search(pool: &PgPool, id: Uuid, note: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE subscriptions SET last_search_at = now(), last_search_note = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(note)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Removes a subscription that has everything it asked for. Its download records stay, and
    /// the requests that led to it count as fulfilled: returns their `(id, requester)`.
    pub async fn finish_subscription(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Vec<(Uuid, Uuid)>, DbError> {
        let mut tx = pool.begin().await?;
        let requests = sqlx::query_as(
            r"
            UPDATE media_requests
            SET status = 'fulfilled', subscription_id = NULL, updated_at = now()
            WHERE subscription_id = $1
            RETURNING id, requester_id
            ",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("UPDATE acquisitions SET subscription_id = NULL WHERE subscription_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM subscriptions WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(requests)
    }

    /// Deletes a subscription by ID.
    pub async fn delete_subscription(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM subscriptions WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Every subscription, optionally in one state, newest first; for jobs that must see all.
    pub async fn list_all_subscriptions(
        pool: &PgPool,
        state_filter: Option<&str>,
    ) -> Result<Vec<SubscriptionRecord>, DbError> {
        let clean_state = state_filter.map(str::trim).filter(|s| !s.is_empty());
        Ok(sqlx::query_as::<_, SubscriptionRecord>(concat!(
            "SELECT ",
            subscription_cols!(),
            " FROM subscriptions \
             WHERE ($1::text IS NULL OR state = $1) \
             ORDER BY updated_at DESC, id DESC"
        ))
        .bind(clean_state)
        .fetch_all(pool)
        .await?)
    }

    /// `(external id, subscription id)` of live (not rejected) subscriptions to the given
    /// titles, newest first.
    pub async fn subscription_ids_by_external(
        pool: &PgPool,
        media_source: &str,
        external_ids: &[String],
    ) -> Result<Vec<(String, Uuid)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT media_external_id, id FROM subscriptions
             WHERE media_source = $1 AND media_external_id = ANY($2) AND state <> 'rejected'
             ORDER BY updated_at DESC, id DESC",
        )
        .bind(media_source)
        .bind(external_ids)
        .fetch_all(pool)
        .await?)
    }

    /// External ids among the given titles that the user has requested (not rejected).
    pub async fn requested_external_ids(
        pool: &PgPool,
        requester_id: Uuid,
        media_source: &str,
        external_ids: &[String],
    ) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT media_external_id FROM media_requests
             WHERE requester_id = $1 AND media_source = $2
               AND media_external_id = ANY($3) AND status <> 'rejected'",
        )
        .bind(requester_id)
        .bind(media_source)
        .bind(external_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Number of subscriptions.
    pub async fn count_subscriptions(pool: &PgPool) -> Result<i64, DbError> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM subscriptions")
            .fetch_one(pool)
            .await?)
    }

    /// `(requests, pending requests)`, optionally of one requester.
    pub async fn count_requests(
        pool: &PgPool,
        requester_filter: Option<Uuid>,
    ) -> Result<(i64, i64), DbError> {
        Ok(sqlx::query_as(
            "SELECT COUNT(*), COUNT(*) FILTER (WHERE status = 'pending') FROM media_requests
             WHERE ($1::uuid IS NULL OR requester_id = $1)",
        )
        .bind(requester_filter)
        .fetch_one(pool)
        .await?)
    }

    /// Lists family media requests filtered optionally by requester and status.
    pub async fn list_requests(
        pool: &PgPool,
        requester_filter: Option<Uuid>,
        status_filter: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<MediaRequestRecord>, DbError> {
        let safe_limit = limit.clamp(1, 200);
        let clean_status = status_filter.map(str::trim).filter(|s| !s.is_empty());
        let rows = sqlx::query_as::<_, MediaRequestRecord>(
            r"
            SELECT r.id, r.requester_id, u.username AS requester_username,
                   r.media_source, r.media_external_id, r.media_kind,
                   r.title, r.release_year, r.poster_path, r.note,
                   r.status, r.reviewer_id, r.subscription_id,
                   r.created_at, r.updated_at
            FROM media_requests r
            INNER JOIN users u ON u.id = r.requester_id
            WHERE ($1::uuid IS NULL OR r.requester_id = $1)
              AND ($2::text IS NULL OR r.status = $2)
            ORDER BY r.created_at DESC, r.id DESC
            LIMIT $3 OFFSET $4
            ",
        )
        .bind(requester_filter)
        .bind(clean_status)
        .bind(safe_limit)
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?;
        Ok(rows)
    }

    /// Inserts a new pending family media request.
    pub async fn create_request(
        pool: &PgPool,
        params: NewMediaRequestParams<'_>,
    ) -> Result<MediaRequestRecord, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            r"
            INSERT INTO media_requests (
                id, requester_id, media_source, media_external_id, media_kind,
                title, release_year, poster_path, note, status
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending')
            ",
        )
        .bind(id)
        .bind(params.requester_id)
        .bind(params.media_source)
        .bind(params.media_external_id)
        .bind(params.media_kind)
        .bind(params.title)
        .bind(params.release_year)
        .bind(params.poster_path)
        .bind(params.note)
        .execute(pool)
        .await?;

        Self::find_request_by_id(pool, id)
            .await?
            .ok_or_else(|| DbError::NotFound("刚创建的求片记录未能读取".to_owned()))
    }

    /// Fetches a single request by ID.
    pub async fn find_request_by_id(
        pool: &PgPool,
        id: Uuid,
    ) -> Result<Option<MediaRequestRecord>, DbError> {
        let row = sqlx::query_as::<_, MediaRequestRecord>(
            r"
            SELECT r.id, r.requester_id, u.username AS requester_username,
                   r.media_source, r.media_external_id, r.media_kind,
                   r.title, r.release_year, r.poster_path, r.note,
                   r.status, r.reviewer_id, r.subscription_id,
                   r.created_at, r.updated_at
            FROM media_requests r
            INNER JOIN users u ON u.id = r.requester_id
            WHERE r.id = $1
            ",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(row)
    }

    /// Approves or rejects a media request and links an optional created `subscription_id`.
    pub async fn review_request(
        pool: &PgPool,
        id: Uuid,
        reviewer_id: Uuid,
        status: &str,
        subscription_id: Option<Uuid>,
    ) -> Result<Option<MediaRequestRecord>, DbError> {
        let updated = sqlx::query_scalar::<_, Option<Uuid>>(
            r"
            UPDATE media_requests
            SET status = $2,
                reviewer_id = $3,
                subscription_id = COALESCE($4, subscription_id),
                updated_at = now()
            WHERE id = $1
            RETURNING id
            ",
        )
        .bind(id)
        .bind(status)
        .bind(reviewer_id)
        .bind(subscription_id)
        .fetch_optional(pool)
        .await?;

        if updated.is_none() {
            return Ok(None);
        }
        Self::find_request_by_id(pool, id).await
    }
}
