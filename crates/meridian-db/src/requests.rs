//! Typed repository for media requests: family members ask for a film or a season, an
//! administrator decides, and the request ends when the library has it.

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// A `media_requests` row with what the lists show next to it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct MediaRequestRecord {
    pub id: Uuid,
    pub requester_id: Uuid,
    pub requester_username: String,
    pub media_source: String,
    pub media_external_id: String,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    /// `None` for a film.
    pub season: Option<i32>,
    /// From the requester.
    pub note: Option<String>,
    /// From the administrator.
    pub reply: Option<String>,
    pub status: String,
    /// What was last done to fetch it.
    pub activity: Option<String>,
    pub subscription_id: Option<Uuid>,
    /// What the last automatic search of the subscription came to.
    pub search_note: Option<String>,
    /// The work in the library, whether or not all of the season is there.
    pub media_item_id: Option<Uuid>,
    pub library_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl MediaRequestRecord {
    #[must_use]
    pub fn is_movie(&self) -> bool {
        self.media_kind == "movie"
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "approved")
    }
}

/// Parameters for a new pending request.
#[derive(Debug, Clone)]
pub struct NewMediaRequestParams<'a> {
    pub requester_id: Uuid,
    pub media_source: &'a str,
    pub media_external_id: &'a str,
    pub media_kind: &'a str,
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    pub release_year: Option<i16>,
    pub poster_path: Option<&'a str>,
    pub season: Option<i32>,
    pub note: Option<&'a str>,
}

/// Whose requests to read, and in which state.
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestFilter<'a> {
    pub requester: Option<Uuid>,
    /// `pending`, `approved`, `rejected` or `fulfilled`.
    pub status: Option<&'a str>,
}

/// How many requests there are, and how many in each state.
#[derive(Debug, Clone, Copy, Default, FromRow, Serialize)]
pub struct RequestCounts {
    pub total: i64,
    pub pending: i64,
    pub approved: i64,
    pub rejected: i64,
    pub fulfilled: i64,
}

/// A film or season somebody still waits for.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct WantedWork {
    pub media_source: String,
    pub media_external_id: String,
    pub is_movie: bool,
    pub season: Option<i32>,
}

/// One person's open request for a title, as the discovery page marks it.
#[derive(Debug, Clone, FromRow)]
pub struct OpenRequest {
    pub media_external_id: String,
    pub is_movie: bool,
    pub season: Option<i32>,
}

macro_rules! request_select {
    ($tail:literal) => {
        concat!(
            "SELECT r.id, r.requester_id, u.username AS requester_username, ",
            "r.media_source, r.media_external_id, r.media_kind, r.title, r.original_title, ",
            "r.release_year, r.poster_path, r.season, r.note, r.reply, r.status, r.activity, ",
            "r.subscription_id, s.last_search_note AS search_note, ",
            "mi.id AS media_item_id, mi.library_id, r.created_at, r.updated_at ",
            "FROM media_requests r JOIN users u ON u.id = r.requester_id ",
            "LEFT JOIN subscriptions s ON s.id = r.subscription_id ",
            "LEFT JOIN LATERAL (SELECT i.id, i.library_id FROM media_items i ",
            "WHERE i.media_source = r.media_source AND i.media_external_id = r.media_external_id ",
            "AND (i.media_kind = 'movie') = (r.media_kind = 'movie') ",
            "ORDER BY i.created_at LIMIT 1) mi ON TRUE ",
            $tail
        )
    };
}

/// Stateless repository for `media_requests`.
pub struct RequestRepo;

impl RequestRepo {
    /// Newest first; what still needs a decision comes before the rest.
    pub async fn list(
        pool: &PgPool,
        filter: RequestFilter<'_>,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<MediaRequestRecord>, DbError> {
        Ok(sqlx::query_as(request_select!(
            "WHERE ($1::uuid IS NULL OR r.requester_id = $1) AND ($2::text IS NULL OR r.status = $2) \
             ORDER BY (r.status = 'pending') DESC, r.created_at DESC, r.id DESC LIMIT $3 OFFSET $4"
        ))
        .bind(filter.requester)
        .bind(filter.status)
        .bind(limit.clamp(1, 200))
        .bind(offset.max(0))
        .fetch_all(pool)
        .await?)
    }

    pub async fn counts(pool: &PgPool, requester: Option<Uuid>) -> Result<RequestCounts, DbError> {
        Ok(sqlx::query_as(
            "SELECT COUNT(*) AS total,
                    COUNT(*) FILTER (WHERE status = 'pending') AS pending,
                    COUNT(*) FILTER (WHERE status = 'approved') AS approved,
                    COUNT(*) FILTER (WHERE status = 'rejected') AS rejected,
                    COUNT(*) FILTER (WHERE status = 'fulfilled') AS fulfilled
             FROM media_requests WHERE ($1::uuid IS NULL OR requester_id = $1)",
        )
        .bind(requester)
        .fetch_one(pool)
        .await?)
    }

    pub async fn find(pool: &PgPool, id: Uuid) -> Result<Option<MediaRequestRecord>, DbError> {
        Ok(sqlx::query_as(request_select!("WHERE r.id = $1"))
            .bind(id)
            .fetch_optional(pool)
            .await?)
    }

    /// Adds a pending request; `None` when the person already has an open one for it.
    pub async fn create(
        pool: &PgPool,
        p: &NewMediaRequestParams<'_>,
    ) -> Result<Option<Uuid>, DbError> {
        Ok(sqlx::query_scalar(
            "INSERT INTO media_requests (requester_id, media_source, media_external_id, media_kind,
                 title, original_title, release_year, poster_path, season, note, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending')
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(p.requester_id)
        .bind(p.media_source)
        .bind(p.media_external_id)
        .bind(p.media_kind)
        .bind(p.title)
        .bind(p.original_title)
        .bind(p.release_year)
        .bind(p.poster_path)
        .bind(p.season)
        .bind(p.note)
        .fetch_optional(pool)
        .await?)
    }

    /// Changes the season and what both sides wrote. The season stays while a subscription
    /// looks for it.
    pub async fn edit(
        pool: &PgPool,
        id: Uuid,
        season: Option<i32>,
        note: Option<&str>,
        reply: Option<&str>,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "UPDATE media_requests
             SET season = CASE WHEN media_kind = 'movie' OR subscription_id IS NOT NULL
                               THEN season ELSE $2 END,
                 note = $3, reply = $4, updated_at = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(season)
        .bind(note)
        .bind(reply)
        .execute(pool)
        .await
        .map_err(open_conflict)?;
        Ok(res.rows_affected() > 0)
    }

    /// Approves `id` and every other pending request for the same film or season, linking them
    /// to what fetches it. Returns the changed ids.
    pub async fn approve(
        pool: &PgPool,
        id: Uuid,
        reviewer: Option<Uuid>,
        subscription_id: Option<Uuid>,
        activity: Option<&str>,
    ) -> Result<Vec<Uuid>, DbError> {
        let approve = "UPDATE media_requests r
             SET status = 'approved', reviewer_id = COALESCE($2, r.reviewer_id), activity = $4, updated_at = now(),
                 reply = CASE WHEN r.status <> 'rejected' THEN r.reply END,
                 subscription_id = COALESCE((SELECT id FROM subscriptions WHERE id = $3), r.subscription_id)
             FROM media_requests k
             WHERE k.id = $1 AND r.media_source = k.media_source
               AND r.media_external_id = k.media_external_id
               AND (r.media_kind = 'movie') = (k.media_kind = 'movie')
               AND r.season IS NOT DISTINCT FROM k.season
               AND (r.id = k.id OR r.status IN ('pending', 'approved'))
             RETURNING r.id";
        sqlx::query_scalar(approve)
            .bind(id)
            .bind(reviewer)
            .bind(subscription_id)
            .bind(activity)
            .fetch_all(pool)
            .await
            .map_err(open_conflict)
    }

    /// Ends `id` as `rejected` or `fulfilled`, or makes it `pending` again. What was said when it
    /// was turned down goes once it no longer is.
    pub async fn set_status(
        pool: &PgPool,
        id: Uuid,
        reviewer: Uuid,
        status: &str,
        reply: Option<&str>,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "UPDATE media_requests
             SET status = $2, reviewer_id = $3, activity = NULL,
                 reply = COALESCE($4, CASE WHEN status <> 'rejected' OR $2 = 'rejected' THEN reply END),
                 subscription_id = NULL, updated_at = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .bind(reviewer)
        .bind(reply)
        .execute(pool)
        .await
        .map_err(open_conflict)?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
        let res = sqlx::query("DELETE FROM media_requests WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Every film and season with an open request.
    pub async fn wanted_works(pool: &PgPool) -> Result<Vec<WantedWork>, DbError> {
        Ok(sqlx::query_as(
            "SELECT DISTINCT media_source, media_external_id, media_kind = 'movie' AS is_movie, season
             FROM media_requests WHERE status IN ('pending', 'approved')",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Ends the open requests for a work the library now has.
    pub async fn fulfill(
        pool: &PgPool,
        work: &WantedWork,
    ) -> Result<Vec<MediaRequestRecord>, DbError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE media_requests
             SET status = 'fulfilled', subscription_id = NULL, activity = NULL, updated_at = now()
             WHERE media_source = $1 AND media_external_id = $2 AND (media_kind = 'movie') = $3
               AND season IS NOT DISTINCT FROM $4 AND status IN ('pending', 'approved')
             RETURNING id",
        )
        .bind(&work.media_source)
        .bind(&work.media_external_id)
        .bind(work.is_movie)
        .bind(work.season)
        .fetch_all(pool)
        .await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_as(request_select!("WHERE r.id = ANY($1)"))
            .bind(ids)
            .fetch_all(pool)
            .await?)
    }

    /// Open requests of one person for the given titles.
    pub async fn open_of(
        pool: &PgPool,
        requester: Uuid,
        media_source: &str,
        external_ids: &[String],
    ) -> Result<Vec<OpenRequest>, DbError> {
        Ok(sqlx::query_as(
            "SELECT media_external_id, media_kind = 'movie' AS is_movie, season FROM media_requests
             WHERE requester_id = $1 AND media_source = $2 AND media_external_id = ANY($3)
               AND status IN ('pending', 'approved') ORDER BY season",
        )
        .bind(requester)
        .bind(media_source)
        .bind(external_ids)
        .fetch_all(pool)
        .await?)
    }
}

fn open_conflict(err: sqlx::Error) -> DbError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            DbError::Conflict("已有一条相同的求片还没处理完".to_owned())
        }
        _ => DbError::Sqlx(err),
    }
}
