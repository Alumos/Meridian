//! Scores from other sites: `IMDb` on `media_items`, Rotten Tomatoes in `tomatoes_ratings`.

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::DbError;

/// Longest a Rotten Tomatoes score may be kept, set by the terms of `MDBList`.
const TOMATOES_DAYS: i32 = 7;

/// What is needed to look a work up elsewhere.
#[derive(Debug, sqlx::FromRow)]
pub struct RatingTarget {
    pub library_id: Uuid,
    pub is_movie: bool,
    /// `None` for works that do not come from `TMDb`.
    pub tmdb_id: Option<String>,
}

pub struct RatingRepo;

impl RatingRepo {
    pub async fn target(pool: &PgPool, item_id: Uuid) -> Result<Option<RatingTarget>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT library_id, media_kind = 'movie' AS is_movie,
                   CASE WHEN media_source = 'tmdb' THEN media_external_id END AS tmdb_id
            FROM media_items WHERE id = $1
            ",
        )
        .bind(item_id)
        .fetch_optional(pool)
        .await?)
    }

    /// `IMDb` ids of every work in the libraries.
    pub async fn imdb_ids(pool: &PgPool) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT imdb_id FROM media_items WHERE imdb_id IS NOT NULL AND imdb_id <> ''",
        )
        .fetch_all(pool)
        .await?)
    }

    /// Whether a work added since `since` has an `IMDb` id but no score yet.
    pub async fn has_new_without_imdb(
        pool: &PgPool,
        since: OffsetDateTime,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT EXISTS(
                SELECT 1 FROM media_items
                WHERE created_at >= $1 AND rating_imdb IS NULL
                  AND imdb_id IS NOT NULL AND imdb_id <> ''
            )
            ",
        )
        .bind(since)
        .fetch_one(pool)
        .await?)
    }

    /// Stores `IMDb` scores; returns how many works changed. `updated_at` stays as it is, or
    /// every daily change would push old works to the top of "recently updated".
    pub async fn set_imdb(
        pool: &PgPool,
        imdb_ids: &[String],
        ratings: &[f32],
    ) -> Result<u64, DbError> {
        let res = sqlx::query(
            r"
            UPDATE media_items mi SET rating_imdb = r.rating
            FROM UNNEST($1::text[], $2::real[]) AS r(imdb_id, rating)
            WHERE mi.imdb_id = r.imdb_id AND mi.rating_imdb IS DISTINCT FROM r.rating
            ",
        )
        .bind(imdb_ids)
        .bind(ratings)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// The stored critic score: `None` when it has to be fetched, `Some(None)` when there is none.
    pub async fn tomatoes(
        pool: &PgPool,
        is_movie: bool,
        tmdb_id: i64,
    ) -> Result<Option<Option<i16>>, DbError> {
        Ok(sqlx::query_scalar(
            r"
            SELECT critics FROM tomatoes_ratings
            WHERE is_movie = $1 AND tmdb_id = $2
              AND fetched_at > now() - make_interval(days => $3)
            ",
        )
        .bind(is_movie)
        .bind(tmdb_id)
        .bind(TOMATOES_DAYS)
        .fetch_optional(pool)
        .await?)
    }

    /// Works without a usable stored score, newest first, with their total number.
    pub async fn without_tomatoes(
        pool: &PgPool,
        limit: i64,
    ) -> Result<(Vec<(bool, i64)>, i64), DbError> {
        let rows: Vec<(bool, i64, i64)> = sqlx::query_as(
            r"
            SELECT w.is_movie, w.tmdb_id, count(*) OVER ()
            FROM (
                SELECT media_kind = 'movie' AS is_movie, media_external_id::bigint AS tmdb_id,
                       max(created_at) AS added
                FROM media_items
                WHERE media_source = 'tmdb' AND media_external_id ~ '^[0-9]{1,18}$'
                GROUP BY 1, 2
            ) w
            WHERE NOT EXISTS (
                SELECT 1 FROM tomatoes_ratings t
                WHERE t.is_movie = w.is_movie AND t.tmdb_id = w.tmdb_id
                  AND t.fetched_at > now() - make_interval(days => $1)
            )
            ORDER BY w.added DESC, w.tmdb_id
            LIMIT $2
            ",
        )
        .bind(TOMATOES_DAYS)
        .bind(limit)
        .fetch_all(pool)
        .await?;
        let total = rows.first().map_or(0, |r| r.2);
        Ok((rows.into_iter().map(|r| (r.0, r.1)).collect(), total))
    }

    pub async fn save_tomatoes(
        pool: &PgPool,
        is_movie: bool,
        scores: &[(i64, Option<i16>)],
    ) -> Result<(), DbError> {
        let (ids, critics): (Vec<i64>, Vec<Option<i16>>) = scores.iter().copied().unzip();
        sqlx::query(
            r"
            INSERT INTO tomatoes_ratings (is_movie, tmdb_id, critics)
            SELECT $1, * FROM UNNEST($2::bigint[], $3::smallint[])
            ON CONFLICT (is_movie, tmdb_id) DO UPDATE
            SET critics = EXCLUDED.critics, fetched_at = now()
            ",
        )
        .bind(is_movie)
        .bind(ids)
        .bind(critics)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Deletes scores that may no longer be kept.
    pub async fn purge_tomatoes(pool: &PgPool) -> Result<u64, DbError> {
        let res = sqlx::query(
            "DELETE FROM tomatoes_ratings WHERE fetched_at <= now() - make_interval(days => $1)",
        )
        .bind(TOMATOES_DAYS)
        .execute(pool)
        .await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, DbConfig};

    /// Runs on an empty throwaway database:
    /// `MERIDIAN_RATING_TEST_DATABASE_URL=… cargo test -p meridian-db -- --ignored ratings`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_RATING_TEST_DATABASE_URL"]
    async fn scores_are_stored_and_expire() {
        let url = std::env::var("MERIDIAN_RATING_TEST_DATABASE_URL").unwrap();
        let db = Database::connect_and_migrate(&DbConfig::new(url))
            .await
            .unwrap();
        let pool = db.pool();
        let started = OffsetDateTime::now_utc() - time::Duration::hours(1);
        let library: Uuid = sqlx::query_scalar(
            "INSERT INTO libraries (name, media_kind, root_path) VALUES ('a', 'movie', '/a') \
             RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let item: Uuid = sqlx::query_scalar(
            "INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, \
             title, imdb_id) VALUES ($1, 'movie', 'tmdb', '603', 'x', 'tt0133093') RETURNING id",
        )
        .bind(library)
        .fetch_one(pool)
        .await
        .unwrap();

        let target = RatingRepo::target(pool, item).await.unwrap().unwrap();
        assert!(target.is_movie && target.library_id == library);
        assert_eq!(target.tmdb_id.as_deref(), Some("603"));

        assert_eq!(RatingRepo::imdb_ids(pool).await.unwrap(), ["tt0133093"]);
        let new = || RatingRepo::has_new_without_imdb(pool, started);
        assert!(new().await.unwrap());
        let ids = ["tt0133093".to_owned(), "tt0000001".to_owned()];
        let set = || RatingRepo::set_imdb(pool, &ids, &[8.7, 5.7]);
        assert_eq!(set().await.unwrap(), 1);
        // The same score again changes nothing.
        assert_eq!(set().await.unwrap(), 0);
        assert!(!new().await.unwrap());

        let missing = || RatingRepo::without_tomatoes(pool, 10);
        assert_eq!(missing().await.unwrap(), (vec![(true, 603)], 1));
        let stored = |is_movie| RatingRepo::tomatoes(pool, is_movie, 603);
        assert_eq!(stored(true).await.unwrap(), None);
        for critics in [None, Some(83)] {
            RatingRepo::save_tomatoes(pool, true, &[(603, critics)])
                .await
                .unwrap();
            assert_eq!(stored(true).await.unwrap(), Some(critics));
        }
        assert_eq!(missing().await.unwrap(), (vec![], 0));
        // A show may have the same number as a movie.
        assert_eq!(stored(false).await.unwrap(), None);

        assert_eq!(RatingRepo::purge_tomatoes(pool).await.unwrap(), 0);
        sqlx::query("UPDATE tomatoes_ratings SET fetched_at = now() - interval '8 days'")
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(stored(true).await.unwrap(), None);
        assert_eq!(missing().await.unwrap().1, 1);
        assert_eq!(RatingRepo::purge_tomatoes(pool).await.unwrap(), 1);
    }
}
