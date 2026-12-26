//! FR-05 external subtitle rows (`media_subtitles`).

use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::DbError;

/// Sidecar subtitle metadata. The text is a file kept by the media pipeline; what older versions
/// put into the database is read via [`SubtitleRepo::get_content`].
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
    /// Where the file lies on this machine: the user's own, or the one the text was written to.
    pub local_path: Option<String>,
    /// Set while the written file holds the text of the current subtitle.
    pub fetched_at: Option<OffsetDateTime>,
    pub fetch_error: Option<String>,
    /// Made by Meridian rather than found beside the video.
    pub generated: bool,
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

/// A row of [`SubtitleRepo::list_storable`].
#[derive(Debug, Clone, FromRow)]
pub struct StorableSubtitle {
    pub id: Uuid,
    pub media_file_id: Uuid,
    pub in_database: bool,
    /// The video is played from somebody else's share.
    pub on_share: bool,
    pub local_or_strm_path: String,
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
         sort_order, size_bytes, remote_id, pickcode, local_path, fetched_at, fetch_error, \
         origin = 'generated' AS generated"
    };
}

pub struct SubtitleRepo;

impl SubtitleRepo {
    /// Records a media file's sidecar subtitles and returns how many are new or changed. One
    /// whose file was replaced under the same name (another size or storage id) drops its
    /// cached text, to be fetched again; generated subtitles are never touched.
    pub async fn insert_for_file_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_file_id: Uuid,
        rows: &[NewSubtitleParams<'_>],
    ) -> Result<u64, DbError> {
        let mut changed = 0;
        for row in rows {
            changed += sqlx::query(
                r"
                INSERT INTO media_subtitles (
                    media_file_id, file_name, format, language, label, is_default,
                    sort_order, size_bytes, remote_id, pickcode, local_path
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                ON CONFLICT (media_file_id, file_name) DO UPDATE
                   SET language = EXCLUDED.language, size_bytes = EXCLUDED.size_bytes,
                       remote_id = EXCLUDED.remote_id, pickcode = EXCLUDED.pickcode,
                       local_path = COALESCE(EXCLUDED.local_path, media_subtitles.local_path),
                       content = NULL, fetched_at = NULL, fetch_error = NULL
                 WHERE media_subtitles.origin = 'sidecar'
                   AND (media_subtitles.size_bytes, media_subtitles.remote_id)
                       IS DISTINCT FROM (EXCLUDED.size_bytes, EXCLUDED.remote_id)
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
            .await?
            .rows_affected();
        }
        Ok(changed)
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

    /// Text still held by the database. Where there is some it is the current one.
    pub async fn get_content(pool: &PgPool, id: Uuid) -> Result<Option<String>, DbError> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT content FROM media_subtitles WHERE id = $1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        Ok(row.and_then(|(c,)| c))
    }

    /// Records that the text of `sub` is now in the file at `local_path`. `false`, and nothing happens, when the subtitle was replaced in the
    /// meantime: what was written is the old one.
    pub async fn mark_fetched(
        pool: &PgPool,
        sub: &MediaSubtitleRecord,
        local_path: &str,
    ) -> Result<bool, DbError> {
        let marked = sqlx::query(
            r"
            UPDATE media_subtitles
            SET content = NULL, local_path = $4, fetched_at = now(), fetch_error = NULL
            WHERE id = $1 AND size_bytes = $2 AND remote_id IS NOT DISTINCT FROM $3
            ",
        )
        .bind(sub.id)
        .bind(sub.size_bytes)
        .bind(sub.remote_id.as_deref())
        .bind(local_path)
        .execute(pool)
        .await?
        .rows_affected();
        Ok(marked > 0)
    }

    /// Sets where a generated subtitle was written.
    pub async fn set_local_path_tx(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        local_path: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE media_subtitles SET local_path = $2 WHERE id = $1")
            .bind(id)
            .bind(local_path)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Forgets the file of a subtitle that was deleted from the disk and has no other source,
    /// which takes it out of subtitle lists.
    pub async fn forget_file(pool: &PgPool, id: Uuid) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE media_subtitles SET local_path = NULL, fetched_at = NULL WHERE id = $1",
        )
        .bind(id)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Whether another subtitle's file is at `path`.
    pub async fn path_taken(pool: &PgPool, path: &str, except: Uuid) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM media_subtitles WHERE local_path = $1 AND id <> $2)",
        )
        .bind(path)
        .bind(except)
        .fetch_one(pool)
        .await?)
    }

    /// Drops text that is safely in its file, unless it changed since `content` was read.
    pub async fn clear_content(pool: &PgPool, id: Uuid, content: &str) -> Result<bool, DbError> {
        let cleared =
            sqlx::query("UPDATE media_subtitles SET content = NULL WHERE id = $1 AND content = $2")
                .bind(id)
                .bind(content)
                .execute(pool)
                .await?
                .rows_affected();
        Ok(cleared > 0)
    }

    /// Lets the database reuse the space of cleared texts. Readers are not blocked.
    pub async fn vacuum(pool: &PgPool) -> Result<(), DbError> {
        sqlx::query("VACUUM media_subtitles").execute(pool).await?;
        Ok(())
    }

    /// Every subtitle whose text could be a local file: the ones the database holds first, then
    /// those of current videos in a drive or share. Rows of one video stay together.
    pub async fn list_storable(pool: &PgPool) -> Result<Vec<StorableSubtitle>, DbError> {
        Ok(sqlx::query_as::<_, StorableSubtitle>(
            r"
            SELECT s.id, s.media_file_id, s.content IS NOT NULL AS in_database,
                   coalesce(n.is_zero_byte_share, FALSE) AS on_share, f.local_or_strm_path
            FROM media_subtitles s
            JOIN media_files f ON f.id = s.media_file_id
            LEFT JOIN storage_nodes n ON n.id = f.storage_node_id
            WHERE s.content IS NOT NULL
               OR (f.is_current AND s.origin = 'sidecar'
                   AND (s.pickcode IS NOT NULL OR n.is_zero_byte_share))
            ORDER BY s.content IS NULL, s.media_file_id, s.sort_order
            ",
        )
        .fetch_all(pool)
        .await?)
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

    /// Lists a generated subtitle as the file's first and default track. Its text is a file the
    /// caller writes before committing.
    pub async fn insert_generated_tx(
        tx: &mut Transaction<'_, Postgres>,
        media_file_id: Uuid,
        sub: &GeneratedSubtitle<'_>,
    ) -> Result<MediaSubtitleRecord, DbError> {
        sqlx::query("UPDATE media_subtitles SET is_default = FALSE WHERE media_file_id = $1")
            .bind(media_file_id)
            .execute(&mut **tx)
            .await?;
        Ok(sqlx::query_as::<_, MediaSubtitleRecord>(concat!(
            r"
            INSERT INTO media_subtitles (
                media_file_id, file_name, format, language, label, is_default, sort_order,
                size_bytes, fetched_at, origin
            )
            VALUES ($1, $2, $3, $4, $5, TRUE, -1, $6, now(), 'generated')
            ON CONFLICT (media_file_id, file_name) DO UPDATE
               SET format = EXCLUDED.format, language = EXCLUDED.language,
                   label = EXCLUDED.label, is_default = TRUE, sort_order = -1,
                   size_bytes = EXCLUDED.size_bytes, content = NULL,
                   -- A file of the user's own is not taken over.
                   local_path = CASE WHEN media_subtitles.origin = 'generated'
                                       OR media_subtitles.remote_id IS NOT NULL
                                       OR media_subtitles.pickcode IS NOT NULL
                                     THEN media_subtitles.local_path END,
                   fetched_at = now(), fetch_error = NULL, origin = 'generated'
            RETURNING ",
            subtitle_cols!()
        ))
        .bind(media_file_id)
        .bind(sub.file_name)
        .bind(sub.format)
        .bind(sub.language)
        .bind(sub.label)
        .bind(i64::try_from(sub.content.len()).unwrap_or(i64::MAX))
        .fetch_one(&mut **tx)
        .await?)
    }
}
