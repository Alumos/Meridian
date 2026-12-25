//! FR-05 external subtitle rows (`media_subtitles`).

use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Sidecar subtitle metadata; the cached text itself is read separately via [`SubtitleRepo::get_content`].
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct MediaSubtitleRecord {
    pub id: Uuid,
    pub media_file_id: Uuid,
    pub file_name: String,
    pub format: String,
    pub language: Option<String>,
    pub label: String,
    pub is_default: bool,
    pub sort_order: i32,
    pub size_bytes: i64,
    pub remote_id: Option<String>,
    pub pickcode: Option<String>,
    pub local_path: Option<String>,
    pub fetched_at: Option<OffsetDateTime>,
    pub fetch_error: Option<String>,
}

/// One subtitle row to insert alongside a freshly organized `media_files` row.
#[derive(Debug, Clone)]
pub struct NewSubtitleParams<'a> {
    pub file_name: &'a str,
    pub format: &'a str,
    pub language: Option<&'a str>,
    pub label: &'a str,
    pub is_default: bool,
    pub sort_order: i32,
    pub size_bytes: i64,
    pub remote_id: Option<&'a str>,
    pub pickcode: Option<&'a str>,
    pub local_path: Option<&'a str>,
}

/// A current media file of a title, as the Simplified Chinese subtitle fill sees it.
#[derive(Debug, Clone, FromRow)]
pub struct SubtitleFillTarget {
    pub media_file_id: Uuid,
    pub title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub media_kind: String,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    /// Storage name of the video (falls back to its path).
    pub video_name: String,
}

/// Language tag and title of an embedded subtitle stream.
#[derive(Debug, Clone, FromRow)]
pub struct EmbeddedSubtitleTag {
    pub media_file_id: Uuid,
    pub language: Option<String>,
    pub title: Option<String>,
    /// Codec as ffprobe names it (`subrip`, `ass`, `hdmv_pgs_subtitle`, …).
    pub codec: String,
    pub forced: bool,
}

/// A subtitle Meridian generated for a media file.
#[derive(Debug, Clone)]
pub struct GeneratedSubtitle<'a> {
    pub file_name: &'a str,
    pub format: &'a str,
    pub language: &'a str,
    pub label: &'a str,
    pub content: &'a str,
}

macro_rules! subtitle_cols {
    () => {
        "id, media_file_id, file_name, format, language, label, is_default, \
         sort_order, size_bytes, remote_id, pickcode, local_path, fetched_at, fetch_error"
    };
}

pub struct SubtitleRepo;

impl SubtitleRepo {
    /// Inserts sidecar subtitle rows for a media file; existing `(media_file_id, file_name)` pairs are kept.
    pub async fn insert_for_file_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_file_id: Uuid,
        rows: &[NewSubtitleParams<'_>],
    ) -> Result<(), DbError> {
        for row in rows {
            sqlx::query(
                r"
                INSERT INTO media_subtitles (
                    media_file_id, file_name, format, language, label, is_default,
                    sort_order, size_bytes, remote_id, pickcode, local_path
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                ON CONFLICT (media_file_id, file_name) DO NOTHING
                ",
            )
            .bind(media_file_id)
            .bind(row.file_name)
            .bind(row.format)
            .bind(row.language)
            .bind(row.label)
            .bind(row.is_default)
            .bind(row.sort_order)
            .bind(row.size_bytes)
            .bind(row.remote_id)
            .bind(row.pickcode)
            .bind(row.local_path)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    /// Lists a file's sidecar subtitles in display order.
    pub async fn list_for_file(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<Vec<MediaSubtitleRecord>, DbError> {
        Self::list_for_files(pool, &[media_file_id]).await
    }

    /// Lists sidecar subtitles for a set of media files.
    pub async fn list_for_files(
        pool: &PgPool,
        media_file_ids: &[Uuid],
    ) -> Result<Vec<MediaSubtitleRecord>, DbError> {
        Ok(sqlx::query_as::<_, MediaSubtitleRecord>(concat!(
            "SELECT ",
            subtitle_cols!(),
            " FROM media_subtitles WHERE media_file_id = ANY($1) \
             ORDER BY sort_order ASC, file_name ASC"
        ))
        .bind(media_file_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Fetches one subtitle row.
    pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<MediaSubtitleRecord>, DbError> {
        Ok(sqlx::query_as::<_, MediaSubtitleRecord>(concat!(
            "SELECT ",
            subtitle_cols!(),
            " FROM media_subtitles WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(pool)
        .await?)
    }

    /// Returns the cached decoded UTF-8 text, if it was fetched before.
    pub async fn get_content(pool: &PgPool, id: Uuid) -> Result<Option<String>, DbError> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT content FROM media_subtitles WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        Ok(row.and_then(|(c,)| c))
    }

    /// Caches decoded subtitle text and clears any previous fetch error.
    pub async fn store_content(pool: &PgPool, id: Uuid, content: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE media_subtitles SET content = $2, fetched_at = now(), fetch_error = NULL WHERE id = $1",
        )
        .bind(id)
        .bind(content)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Sets the language of a subtitle whose file name did not tell it, once its text has
    /// been read.
    pub async fn set_language(pool: &PgPool, id: Uuid, language: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE media_subtitles SET language = $2 WHERE id = $1 AND language IS NULL")
            .bind(id)
            .bind(language)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Records why the last fetch failed (kept for diagnostics; a later request retries).
    pub async fn record_fetch_error(pool: &PgPool, id: Uuid, error: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE media_subtitles SET fetch_error = $2 WHERE id = $1")
            .bind(id)
            .bind(error)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Current media files of a title in season / episode order.
    pub async fn list_fill_targets(
        pool: &PgPool,
        media_item_id: Uuid,
    ) -> Result<Vec<SubtitleFillTarget>, DbError> {
        Ok(sqlx::query_as::<_, SubtitleFillTarget>(
            r"
            SELECT mf.id AS media_file_id, mi.title, mi.original_title, mi.release_year,
                   mi.media_kind, me.season_number, me.episode_number, me.title AS episode_title,
                   COALESCE(NULLIF(sn.name, ''), mf.local_or_strm_path) AS video_name
            FROM media_files mf
            JOIN media_items mi ON mi.id = mf.media_item_id
            LEFT JOIN media_episodes me ON me.id = mf.episode_id
            LEFT JOIN storage_nodes sn ON sn.id = mf.storage_node_id
            WHERE mf.media_item_id = $1 AND mf.is_current
            ORDER BY me.season_number NULLS FIRST, me.episode_number NULLS FIRST, mf.local_or_strm_path
            ",
        )
        .bind(media_item_id)
        .fetch_all(pool)
        .await?)
    }

    /// Embedded subtitle streams of the given files.
    pub async fn embedded_tags(
        pool: &PgPool,
        media_file_ids: &[Uuid],
    ) -> Result<Vec<EmbeddedSubtitleTag>, DbError> {
        Ok(sqlx::query_as::<_, EmbeddedSubtitleTag>(
            r"
            SELECT media_file_id, language, title, codec_name AS codec, is_forced AS forced
            FROM media_streams
            WHERE media_file_id = ANY($1) AND stream_type = 'subtitle'
            ORDER BY media_file_id, stream_index
            ",
        )
        .bind(media_file_ids)
        .fetch_all(pool)
        .await?)
    }

    /// Lines of `media_file_id` translated earlier under `variant`, by source hash.
    pub async fn cached_translations(
        pool: &PgPool,
        media_file_id: Uuid,
        variant: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        Ok(sqlx::query_as(
            r"
            SELECT source_hash, translation FROM subtitle_translation_cache
            WHERE media_file_id = $1 AND variant = $2
            ",
        )
        .bind(media_file_id)
        .bind(variant)
        .fetch_all(pool)
        .await?)
    }

    /// Keeps one translated batch of `media_file_id` as `(source hash, translation)` pairs.
    pub async fn cache_translations(
        pool: &PgPool,
        media_file_id: Uuid,
        variant: &str,
        lines: &[(String, String)],
    ) -> Result<(), DbError> {
        let (hashes, texts): (Vec<&str>, Vec<&str>) =
            lines.iter().map(|(h, t)| (h.as_str(), t.as_str())).unzip();
        sqlx::query(
            r"
            INSERT INTO subtitle_translation_cache (media_file_id, variant, source_hash, translation)
            SELECT $1, $2, h, t FROM UNNEST($3::TEXT[], $4::TEXT[]) AS l(h, t)
            ON CONFLICT (media_file_id, variant, source_hash)
            DO UPDATE SET translation = EXCLUDED.translation
            ",
        )
        .bind(media_file_id)
        .bind(variant)
        .bind(&hashes)
        .bind(&texts)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Drops the translated lines of `media_file_id` once its subtitle is stored.
    pub async fn clear_translation_cache(
        pool: &PgPool,
        media_file_id: Uuid,
    ) -> Result<(), DbError> {
        sqlx::query("DELETE FROM subtitle_translation_cache WHERE media_file_id = $1")
            .bind(media_file_id)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// Stores a generated subtitle as the file's first and default track.
    pub async fn insert_generated(
        pool: &PgPool,
        media_file_id: Uuid,
        sub: &GeneratedSubtitle<'_>,
    ) -> Result<Uuid, DbError> {
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE media_subtitles SET is_default = FALSE WHERE media_file_id = $1")
            .bind(media_file_id)
            .execute(&mut *tx)
            .await?;
        let id: Uuid = sqlx::query_scalar(
            r"
            INSERT INTO media_subtitles (
                media_file_id, file_name, format, language, label, is_default, sort_order,
                size_bytes, content, fetched_at, origin
            )
            VALUES ($1, $2, $3, $4, $5, TRUE, -1, $6, $7, now(), 'generated')
            ON CONFLICT (media_file_id, file_name) DO UPDATE
               SET format = EXCLUDED.format, language = EXCLUDED.language,
                   label = EXCLUDED.label, is_default = TRUE, sort_order = -1,
                   size_bytes = EXCLUDED.size_bytes, content = EXCLUDED.content,
                   fetched_at = now(), fetch_error = NULL, origin = 'generated'
            RETURNING id
            ",
        )
        .bind(media_file_id)
        .bind(sub.file_name)
        .bind(sub.format)
        .bind(sub.language)
        .bind(sub.label)
        .bind(i64::try_from(sub.content.len()).unwrap_or(i64::MAX))
        .bind(sub.content)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }
}
