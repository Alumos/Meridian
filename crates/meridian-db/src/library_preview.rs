//! Admin library preview: per-library counts and title cards with how each title's files
//! entered the library (saved into the drive, indexed from a 115 share, or local files).

use serde::Serialize;
use serde_json::Value;
// The SQL below only splices in constants and an `ORDER BY` picked from a fixed list.
use sqlx::{AssertSqlSafe, FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{DbError, ShareKey};

/// Per-title file aggregate shared by the overview and the item list. Only current versions
/// count; `ingest` is `share`, `cloud`, `local` or `mixed`.
const TITLE_FILES_CTE: &str = r"
    title_files AS (
        SELECT mf.media_item_id,
               count(*) AS files,
               count(*) FILTER (WHERE sn.is_zero_byte_share) AS share_files,
               count(*) FILTER (WHERE sn.id IS NOT NULL AND NOT sn.is_zero_byte_share) AS cloud_files,
               count(*) FILTER (WHERE sn.id IS NULL) AS local_files,
               count(*) FILTER (WHERE sn.is_zero_byte_share AND NOT sn.share_valid) AS expired_files,
               count(DISTINCT mf.episode_id) AS episodes,
               coalesce(sum(mf.size_bytes), 0)::bigint AS size_bytes,
               max(mf.created_at) AS added_at
        FROM media_files mf
        LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
        WHERE mf.is_current
        GROUP BY mf.media_item_id
    ),
    titles AS (
        SELECT mi.id, mi.library_id, mi.media_kind, mi.title, mi.original_title,
               mi.release_year, mi.poster_path, mi.backdrop_path, mi.rating_tmdb,
               mi.media_source, mi.media_external_id, mi.search_text,
               tf.files, tf.share_files, tf.cloud_files, tf.local_files, tf.expired_files,
               tf.episodes, tf.size_bytes, tf.added_at,
               CASE
                   WHEN tf.share_files = tf.files THEN 'share'
                   WHEN tf.cloud_files = tf.files THEN 'cloud'
                   WHEN tf.local_files = tf.files THEN 'local'
                   ELSE 'mixed'
               END AS ingest
        FROM media_items mi
        JOIN title_files tf ON tf.media_item_id = mi.id
    )";

/// Counts of one library.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct LibraryPreviewSummary {
    pub id: Uuid,
    pub name: String,
    /// `movie`, `tv` or `anime`.
    pub media_kind: String,
    pub titles: i64,
    pub movies: i64,
    pub series: i64,
    pub episodes: i64,
    pub files: i64,
    pub size_bytes: i64,
    /// Titles with at least one file of each kind.
    pub share_titles: i64,
    pub cloud_titles: i64,
    pub local_titles: i64,
    /// Titles with an expired share file.
    pub expired_titles: i64,
    /// Hash of the generated cover, when the library has one.
    pub cover_sha256: Option<String>,
    /// Artwork of the most recently added title, as a fallback.
    pub cover_path: Option<String>,
}

/// One title card.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct LibraryPreviewItem {
    pub id: Uuid,
    pub library_id: Uuid,
    pub media_kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub poster_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub rating_tmdb: Option<f32>,
    pub media_source: String,
    pub media_external_id: String,
    pub files: i64,
    pub share_files: i64,
    pub cloud_files: i64,
    pub local_files: i64,
    pub expired_files: i64,
    pub episodes: i64,
    pub seasons: i64,
    pub size_bytes: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
    pub ingest: String,
    /// Release tags of the largest current file (`resolution`, `dynamic_range` …).
    pub best_spec_tags: Value,
    /// Drive accounts the files are on.
    pub account_ids: Vec<Uuid>,
}

/// Filters of the title list.
#[derive(Debug, Clone, Default)]
pub struct LibraryPreviewFilter<'a> {
    pub library_id: Option<Uuid>,
    /// `share`, `cloud`, `local` or `mixed`.
    pub ingest: Option<&'a str>,
    /// `movie`, `tv` or `anime`.
    pub media_kind: Option<&'a str>,
    pub q: Option<&'a str>,
    /// `added` (default), `title`, `year`, `rating` or `size`.
    pub sort: Option<&'a str>,
    pub page: i64,
    pub page_size: i64,
}

/// A file of a title that is served from a 115 share.
#[derive(Debug, Clone, FromRow)]
pub struct ShareBackedFile {
    pub media_file_id: Uuid,
    pub local_or_strm_path: String,
    pub node_id: Uuid,
    pub account_id: Uuid,
    pub remote_id: String,
    pub share_code: String,
    pub share_receive_code: Option<String>,
    pub share_valid: bool,
    pub node_name: String,
    pub sha1: Option<String>,
    pub size_bytes: i64,
    pub library_name: String,
    pub library_root_path: String,
    pub library_target_root_cid: Option<String>,
    pub item_title: String,
    pub item_year: Option<i16>,
}

/// The drive file a share file was saved as.
#[derive(Debug, Clone)]
pub struct SavedCloudFile<'a> {
    pub remote_id: &'a str,
    pub parent_cid: &'a str,
    pub pickcode: Option<&'a str>,
    pub sha1: Option<&'a str>,
    pub name: &'a str,
    pub size_bytes: i64,
}

pub struct LibraryPreviewRepo;

/// One episode in the library, for deleting it on its own.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct LibraryPreviewEpisode {
    pub id: Uuid,
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    /// Some of its files are read from a 115 share.
    pub from_share: bool,
    /// None of its files could be probed: they are probably damaged.
    pub unreadable: bool,
}

impl LibraryPreviewRepo {
    /// Counts of every library, in library order (libraries without titles included).
    pub async fn summaries(pool: &PgPool) -> Result<Vec<LibraryPreviewSummary>, DbError> {
        let sql = format!(
            r"
            WITH {TITLE_FILES_CTE}
            SELECT l.id, l.name, l.media_kind,
                   count(t.id) AS titles,
                   count(t.id) FILTER (WHERE t.media_kind = 'movie') AS movies,
                   count(t.id) FILTER (WHERE t.media_kind <> 'movie') AS series,
                   coalesce(sum(t.episodes) FILTER (WHERE t.media_kind <> 'movie'), 0)::bigint AS episodes,
                   coalesce(sum(t.files), 0)::bigint AS files,
                   coalesce(sum(t.size_bytes), 0)::bigint AS size_bytes,
                   count(t.id) FILTER (WHERE t.share_files > 0) AS share_titles,
                   count(t.id) FILTER (WHERE t.cloud_files > 0) AS cloud_titles,
                   count(t.id) FILTER (WHERE t.local_files > 0) AS local_titles,
                   count(t.id) FILTER (WHERE t.expired_files > 0) AS expired_titles,
                   btrim(l.cover_sha256) AS cover_sha256,
                   (array_agg(coalesce(t.backdrop_path, t.poster_path) ORDER BY t.added_at DESC)
                       FILTER (WHERE coalesce(t.backdrop_path, t.poster_path) IS NOT NULL))[1]
                       AS cover_path
            FROM libraries l
            LEFT JOIN titles t ON t.library_id = l.id
            GROUP BY l.id
            ORDER BY l.created_at, l.name
            "
        );
        Ok(
            sqlx::query_as::<_, LibraryPreviewSummary>(AssertSqlSafe(sql))
                .fetch_all(pool)
                .await?,
        )
    }

    /// One page of title cards and the total number of matching titles.
    pub async fn items(
        pool: &PgPool,
        f: &LibraryPreviewFilter<'_>,
    ) -> Result<(Vec<LibraryPreviewItem>, i64), DbError> {
        let order = match f.sort.unwrap_or("added") {
            "title" => "t.title ASC, t.id",
            "year" => "t.release_year DESC NULLS LAST, t.title",
            "rating" => "t.rating_tmdb DESC NULLS LAST, t.title",
            "size" => "t.size_bytes DESC, t.title",
            _ => "t.added_at DESC, t.id",
        };
        let page_size = f.page_size.clamp(1, 120);
        let offset = (f.page.max(1) - 1) * page_size;
        let q =
            f.q.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("%{}%", s.to_lowercase()));
        let sql = format!(
            r"
            WITH {TITLE_FILES_CTE}
            SELECT t.id, t.library_id, t.media_kind, t.title, t.original_title, t.release_year,
                   t.poster_path, t.backdrop_path, t.rating_tmdb, t.media_source,
                   t.media_external_id, t.files, t.share_files, t.cloud_files, t.local_files,
                   t.expired_files, t.episodes,
                   (SELECT count(*) FROM media_seasons s
                    WHERE s.media_item_id = t.id AND s.season_number > 0) AS seasons,
                   t.size_bytes, t.added_at, t.ingest,
                   coalesce(best.spec_tags, '{{}}'::jsonb) AS best_spec_tags,
                   ARRAY(SELECT DISTINCT sn.account_id FROM media_files mf
                         JOIN storage_nodes sn ON sn.id = mf.storage_node_id
                         WHERE mf.media_item_id = t.id AND mf.is_current) AS account_ids,
                   count(*) OVER () AS total
            FROM titles t
            LEFT JOIN LATERAL (
                SELECT spec_tags FROM media_files
                WHERE media_item_id = t.id AND is_current
                ORDER BY size_bytes DESC
                LIMIT 1
            ) best ON TRUE
            WHERE ($1::uuid IS NULL OR t.library_id = $1)
              AND ($2::text IS NULL OR t.ingest = $2
                   OR ($2 = 'share' AND t.share_files > 0)
                   OR ($2 = 'cloud' AND t.cloud_files > 0)
                   OR ($2 = 'local' AND t.local_files > 0)
                   OR ($2 = 'expired' AND t.expired_files > 0))
              AND ($3::text IS NULL OR t.media_kind = $3)
              AND ($4::text IS NULL OR t.search_text LIKE $4
                   OR t.media_external_id = trim(both '%' from $4))
            ORDER BY {order}
            LIMIT $5 OFFSET $6
            "
        );
        let rows = sqlx::query_as::<_, PreviewItemRow>(AssertSqlSafe(sql))
            .bind(f.library_id)
            .bind(f.ingest)
            .bind(f.media_kind)
            .bind(q)
            .bind(page_size)
            .bind(offset)
            .fetch_all(pool)
            .await?;
        let total = rows.first().map_or(0, |r| r.total);
        Ok((rows.into_iter().map(|r| r.item).collect(), total))
    }

    /// Episodes of a series that have files, specials last.
    pub async fn episodes(
        pool: &PgPool,
        item_id: Uuid,
    ) -> Result<Vec<LibraryPreviewEpisode>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT e.id, e.season_number, e.episode_number, e.title,
                   bool_or(COALESCE(n.is_zero_byte_share, FALSE)) AS from_share,
                   bool_and(f.probe_status = 'failed' AND f.local_or_strm_path NOT ILIKE '%.iso'
                            AND COALESCE(n.name, '') NOT ILIKE '%.iso') AS unreadable
            FROM media_episodes e
            JOIN media_files f ON f.episode_id = e.id
            LEFT JOIN storage_nodes n ON n.id = f.storage_node_id
            WHERE e.media_item_id = $1
            GROUP BY e.id
            ORDER BY e.season_number = 0, e.season_number, e.episode_number
            ",
        )
        .bind(item_id)
        .fetch_all(pool)
        .await?)
    }

    /// Files served from a 115 share: those of `item_id`, or those of `share`.
    pub async fn share_backed_files(
        pool: &PgPool,
        item_id: Option<Uuid>,
        share: Option<&ShareKey>,
    ) -> Result<Vec<ShareBackedFile>, DbError> {
        Ok(sqlx::query_as::<_, ShareBackedFile>(
            r"
            SELECT mf.id AS media_file_id, mf.local_or_strm_path, sn.id AS node_id,
                   sn.account_id, sn.remote_id, sn.share_code, sn.share_receive_code,
                   sn.share_valid, sn.name AS node_name, sn.sha1, sn.size_bytes,
                   l.name AS library_name, l.root_path AS library_root_path,
                   l.target_root_cid AS library_target_root_cid,
                   mi.title AS item_title, mi.release_year AS item_year
            FROM media_files mf
            JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            JOIN media_items mi ON mi.id = mf.media_item_id
            JOIN libraries l ON l.id = mi.library_id
            WHERE mf.is_current AND sn.is_zero_byte_share AND sn.share_code IS NOT NULL
              AND ((mf.media_item_id = $1 AND $2::uuid IS NULL)
                   OR (sn.account_id = $2 AND sn.share_code = $3))
            ORDER BY mf.local_or_strm_path
            ",
        )
        .bind(item_id)
        .bind(share.map(|s| s.account_id))
        .bind(share.map(|s| s.share_code.as_str()))
        .fetch_all(pool)
        .await?)
    }

    /// Points the media files of the share node `share_node_id` at the drive file `saved`
    /// and removes the share node, in one transaction.
    pub async fn relink_to_saved_file(
        pool: &PgPool,
        share_node_id: Uuid,
        account_id: Uuid,
        saved: &SavedCloudFile<'_>,
    ) -> Result<(), DbError> {
        let mut tx = pool.begin().await?;
        let parent: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM storage_nodes WHERE account_id = $1 AND remote_id = $2 AND is_dir",
        )
        .bind(account_id)
        .bind(saved.parent_cid)
        .fetch_optional(&mut *tx)
        .await?;
        let node_id: Uuid = sqlx::query_scalar(
            r"
            INSERT INTO storage_nodes (
                account_id, parent_node_id, remote_id, pickcode, sha1, name, is_dir, size_bytes
            )
            VALUES ($1, $2, $3, $4, $5, $6, FALSE, $7)
            ON CONFLICT (account_id, remote_id) DO UPDATE
            SET parent_node_id = COALESCE(EXCLUDED.parent_node_id, storage_nodes.parent_node_id),
                pickcode = COALESCE(EXCLUDED.pickcode, storage_nodes.pickcode),
                sha1 = COALESCE(EXCLUDED.sha1, storage_nodes.sha1),
                name = EXCLUDED.name,
                size_bytes = EXCLUDED.size_bytes,
                share_code = NULL,
                share_receive_code = NULL,
                is_zero_byte_share = FALSE,
                share_valid = TRUE,
                synced_at = now()
            RETURNING id
            ",
        )
        .bind(account_id)
        .bind(parent)
        .bind(saved.remote_id)
        .bind(saved.pickcode)
        .bind(saved.sha1)
        .bind(saved.name)
        .bind(saved.size_bytes)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE media_files SET storage_node_id = $1, updated_at = now() WHERE storage_node_id = $2",
        )
        .bind(node_id)
        .bind(share_node_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM storage_nodes WHERE id = $1")
            .bind(share_node_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[derive(FromRow)]
struct PreviewItemRow {
    #[sqlx(flatten)]
    item: LibraryPreviewItem,
    total: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only check against a real database: `DATABASE_URL=… cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs DATABASE_URL"]
    async fn preview_queries_run_against_a_real_database() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let pool = PgPool::connect(&url).await.expect("connect");
        let libs = LibraryPreviewRepo::summaries(&pool)
            .await
            .expect("summaries");
        for l in &libs {
            assert!(
                l.cover_sha256
                    .as_deref()
                    .is_none_or(|s| s.len() == 64 && s == s.trim())
            );
            println!(
                "{} titles={} movies={} series={} eps={} files={} share={} cloud={} local={} cover={:?}",
                l.name,
                l.titles,
                l.movies,
                l.series,
                l.episodes,
                l.files,
                l.share_titles,
                l.cloud_titles,
                l.local_titles,
                l.cover_sha256
            );
        }
        for ingest in [None, Some("share"), Some("cloud")] {
            let f = LibraryPreviewFilter {
                ingest,
                page: 1,
                page_size: 3,
                ..LibraryPreviewFilter::default()
            };
            let (items, total) = LibraryPreviewRepo::items(&pool, &f).await.expect("items");
            println!("ingest={ingest:?} total={total}");
            for i in &items {
                println!(
                    "  {} [{}] files={} share={} seasons={} spec={}",
                    i.title, i.ingest, i.files, i.share_files, i.seasons, i.best_spec_tags
                );
            }
        }
        let q = LibraryPreviewFilter {
            q: Some("挽救"),
            page: 1,
            page_size: 5,
            ..LibraryPreviewFilter::default()
        };
        let (_, total) = LibraryPreviewRepo::items(&pool, &q).await.expect("search");
        println!("search total={total}");
    }
}
