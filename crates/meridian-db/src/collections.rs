//! Film series built from `metadata_json.collection`, the `TMDb` collection a movie belongs to.
//!
//! Scraping writes `{id, name, poster_path, backdrop_path}` (or `null`). The background sync
//! fills the key in for movies scraped without it and adds `poster_sha` / `backdrop_sha`, the
//! cached images. A series is listed once the caller can see two of its films.

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::DbError;

/// A film series as the caller sees it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct CollectionSummary {
    pub tmdb_id: i64,
    pub name: String,
    pub item_count: i64,
    /// Cached image key: the series' own poster, else that of its earliest film.
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub first_year: Option<i16>,
    pub last_year: Option<i16>,
    pub rating: Option<f32>,
    #[serde(skip)]
    pub total: i64,
}

/// A series whose images are not cached yet.
#[derive(Debug, Clone, FromRow)]
pub struct CollectionImagesDue {
    pub tmdb_id: i64,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
}

/// Narrowing for [`CollectionRepo::list`].
#[derive(Debug, Clone, Copy)]
pub struct CollectionFilter<'a> {
    pub tmdb_id: Option<i64>,
    pub query: Option<&'a str>,
    /// Series with fewer visible films are left out.
    pub min_items: i64,
    pub offset: i64,
    pub limit: i64,
}

impl Default for CollectionFilter<'_> {
    fn default() -> Self {
        Self {
            tmdb_id: None,
            query: None,
            min_items: 2,
            offset: 0,
            limit: 60,
        }
    }
}

pub struct CollectionRepo;

impl CollectionRepo {
    /// One page of the series visible to the caller by name, with the total count.
    pub async fn list(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        filter: CollectionFilter<'_>,
    ) -> Result<(Vec<CollectionSummary>, i64), DbError> {
        let pattern = filter
            .query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(crate::organize::like_contains);
        let rows = sqlx::query_as::<_, CollectionSummary>(
            r"
            WITH films AS (
                SELECT (metadata_json->'collection'->>'id')::bigint AS tmdb_id,
                       metadata_json->'collection' AS c, media_external_id, poster_path,
                       backdrop_path, release_year, rating_tmdb, updated_at
                FROM media_items
                WHERE metadata_json->'collection'->>'id' IS NOT NULL
                  AND ($1::uuid[] = '{}' OR library_id = ANY($1))
                  AND ($2::bigint IS NULL OR (metadata_json->'collection'->>'id')::bigint = $2)
            ), series AS (
                SELECT tmdb_id,
                       (array_agg(c->>'name' ORDER BY updated_at DESC))[1] AS name,
                       COUNT(DISTINCT media_external_id)::bigint AS item_count,
                       COALESCE(MAX(c->>'poster_sha'),
                                (array_agg(poster_path ORDER BY release_year NULLS LAST)
                                 FILTER (WHERE poster_path <> ''))[1]) AS poster_path,
                       COALESCE(MAX(c->>'backdrop_sha'),
                                (array_agg(backdrop_path ORDER BY release_year NULLS LAST)
                                 FILTER (WHERE backdrop_path <> ''))[1]) AS backdrop_path,
                       MIN(release_year) AS first_year, MAX(release_year) AS last_year,
                       AVG(NULLIF(rating_tmdb, 0))::real AS rating
                FROM films GROUP BY tmdb_id
            )
            SELECT *, COUNT(*) OVER ()::bigint AS total FROM series
            WHERE item_count >= $3 AND ($4::text IS NULL OR name ILIKE $4)
            ORDER BY name, tmdb_id OFFSET $5 LIMIT $6
            ",
        )
        .bind(allowed_library_ids)
        .bind(filter.tmdb_id)
        .bind(filter.min_items)
        .bind(pattern)
        .bind(filter.offset.max(0))
        .bind(filter.limit.max(1))
        .fetch_all(pool)
        .await?;
        let total = rows.first().map_or(0, |r| r.total);
        Ok((rows, total))
    }

    /// The series `tmdb_id` if the caller can see any of its films.
    pub async fn get(
        pool: &PgPool,
        allowed_library_ids: &[Uuid],
        tmdb_id: i64,
    ) -> Result<Option<CollectionSummary>, DbError> {
        let filter = CollectionFilter {
            tmdb_id: Some(tmdb_id),
            min_items: 1,
            limit: 1,
            ..Default::default()
        };
        let (rows, _) = Self::list(pool, allowed_library_ids, filter).await?;
        Ok(rows.into_iter().next())
    }

    /// `TMDb` ids of movies scraped before series were recorded.
    pub async fn movies_due(pool: &PgPool, limit: i64) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT DISTINCT media_external_id FROM media_items
            WHERE media_kind = 'movie' AND media_source = 'tmdb'
              AND NOT metadata_json ? 'collection'
            LIMIT $1
            ",
        )
        .bind(limit)
        .fetch_all(pool)
        .await?)
    }

    /// Records the series of a movie; `Value::Null` means it belongs to none.
    pub async fn set_for_movie(
        pool: &PgPool,
        tmdb_movie_id: &str,
        collection: &Value,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE media_items
            SET metadata_json = metadata_json || jsonb_build_object('collection', $2::jsonb)
            WHERE media_kind = 'movie' AND media_source = 'tmdb' AND media_external_id = $1
            ",
        )
        .bind(tmdb_movie_id)
        .bind(collection)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Series with at least one film missing its cached series images.
    pub async fn images_due(
        pool: &PgPool,
        limit: i64,
    ) -> Result<Vec<CollectionImagesDue>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT (metadata_json->'collection'->>'id')::bigint AS tmdb_id,
                   MAX(metadata_json->'collection'->>'poster_path') AS poster_path,
                   MAX(metadata_json->'collection'->>'backdrop_path') AS backdrop_path
            FROM media_items
            WHERE metadata_json->'collection'->>'id' IS NOT NULL
            GROUP BY 1
            HAVING bool_or(NOT metadata_json->'collection' ? 'poster_sha')
               AND COUNT(DISTINCT media_external_id) > 1
            LIMIT $1
            ",
        )
        .bind(limit)
        .fetch_all(pool)
        .await?)
    }

    /// Stores the cached images of a series on each of its films.
    pub async fn set_images(
        pool: &PgPool,
        tmdb_id: i64,
        poster_sha: Option<&str>,
        backdrop_sha: Option<&str>,
    ) -> Result<(), DbError> {
        sqlx::query(
            r"
            UPDATE media_items
            SET metadata_json = jsonb_set(metadata_json, '{collection}',
                                          metadata_json->'collection' || $2::jsonb)
            WHERE metadata_json->'collection'->>'id' IS NOT NULL
              AND (metadata_json->'collection'->>'id')::bigint = $1
            ",
        )
        .bind(tmdb_id)
        .bind(json!({ "poster_sha": poster_sha, "backdrop_sha": backdrop_sha }))
        .execute(pool)
        .await?;
        Ok(())
    }
}
