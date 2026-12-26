//! Leftover and duplicate rows no part of Meridian uses any more. Counting and removing share
//! one condition per kind, so a row that came into use after the count is not removed.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{DbError, MediaDeleteScope, MediaRepo};

/// How many examples a count comes with.
const SAMPLES: usize = 30;

/// One kind of leftover, in the order they are removed: rows removed first are what keeps some
/// of the later ones in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    /// The same file of the same work or episode recorded more than once.
    DuplicateFiles,
    /// Files of a removed account that no other account holds a copy of.
    UnplayableFiles,
    /// Works, seasons and episodes without any file.
    EmptyWorks,
    /// Several unfinished organize records of one source file.
    DuplicateLogs,
    /// Records of organized files that are not in the library any more.
    StaleLogs,
    ShareLeftovers,
    /// Drive files remembered from scans that nothing uses.
    UnusedNodes,
    /// Subtitle texts older versions kept in the database.
    SubtitleTexts,
    UnusedImages,
    UnusedProbes,
    ExpiredSessions,
}

impl CleanupKind {
    pub const ALL: [Self; 11] = [
        Self::DuplicateFiles,
        Self::UnplayableFiles,
        Self::EmptyWorks,
        Self::DuplicateLogs,
        Self::StaleLogs,
        Self::ShareLeftovers,
        Self::UnusedNodes,
        Self::SubtitleTexts,
        Self::UnusedImages,
        Self::UnusedProbes,
        Self::ExpiredSessions,
    ];

    /// Removing it loses something that may still be wanted, so it is never preselected.
    #[must_use]
    pub const fn needs_review(self) -> bool {
        matches!(
            self,
            Self::UnplayableFiles | Self::EmptyWorks | Self::StaleLogs
        )
    }
}

/// What one count found.
#[derive(Debug, Clone, Serialize)]
pub struct CleanupCount {
    pub kind: CleanupKind,
    pub needs_review: bool,
    pub count: i64,
    /// Names of the first few, for the kinds whose rows have a readable one.
    pub samples: Vec<String>,
}

/// A media file row and the one of the same file that stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct DuplicateFile {
    pub id: Uuid,
    pub keep_id: Uuid,
}

macro_rules! work_name {
    () => {
        "i.title || COALESCE(' S' || CASE WHEN e.season_number < 10 THEN '0' ELSE '' END || e.season_number \
           || 'E' || CASE WHEN e.episode_number < 10 THEN '0' ELSE '' END || e.episode_number, '')"
    };
}

/// `(id, keep_id)`: the same work or episode, and the same drive file or local path.
macro_rules! duplicate_files {
    () => {
        "SELECT id, keep_id FROM (
             SELECT id, first_value(id) OVER (
                 PARTITION BY media_item_id, episode_id, storage_node_id,
                              CASE WHEN storage_node_id IS NULL THEN local_or_strm_path END
                 ORDER BY is_current DESC, manual_locked DESC, updated_at DESC, id DESC
             ) AS keep_id
             FROM media_files
         ) ranked WHERE id <> keep_id"
    };
}

/// Files of accounts that are gone; one another account has a copy of still plays by SHA-1.
macro_rules! unplayable_files {
    () => {
        "f.storage_node_id IS NULL AND f.local_or_strm_path LIKE '115://%'
         AND NOT EXISTS (SELECT 1 FROM storage_accounts a
                         WHERE a.id::text = split_part(f.local_or_strm_path, '/', 3))
         AND NOT EXISTS (SELECT 1 FROM storage_nodes n
                         WHERE lower(btrim(n.sha1)) = lower(btrim(f.sha1))
                           AND NOT n.is_dir AND btrim(n.pickcode) <> '')"
    };
}

macro_rules! empty_item {
    () => {
        "i.created_at < now() - interval '1 day' AND i.updated_at < now() - interval '1 day'
         AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.media_item_id = i.id)
         AND NOT EXISTS (SELECT 1 FROM user_favorites u WHERE u.media_item_id = i.id)
         AND NOT EXISTS (SELECT 1 FROM user_season_favorites u
                         JOIN media_seasons s ON s.id = u.season_id WHERE s.media_item_id = i.id)
         AND NOT EXISTS (SELECT 1 FROM user_episode_favorites u
                         JOIN media_episodes e ON e.id = u.episode_id WHERE e.media_item_id = i.id)
         AND NOT EXISTS (SELECT 1 FROM subscriptions s WHERE s.media_source = i.media_source
                         AND s.media_external_id = i.media_external_id)
         AND NOT EXISTS (SELECT 1 FROM media_requests r WHERE r.media_source = i.media_source
                         AND r.media_external_id = i.media_external_id)
         AND NOT EXISTS (SELECT 1 FROM acquisitions a
                         WHERE a.media_item_id = i.id AND a.status = 'downloading')"
    };
}

/// Only of works that have other files; those without any go as a whole or not at all.
macro_rules! empty_episode {
    () => {
        "NOT EXISTS (SELECT 1 FROM media_files f WHERE f.episode_id = e.id)
         AND NOT EXISTS (SELECT 1 FROM user_episode_favorites u WHERE u.episode_id = e.id)
         AND EXISTS (SELECT 1 FROM media_files f WHERE f.media_item_id = e.media_item_id)"
    };
}

macro_rules! empty_season {
    () => {
        "NOT EXISTS (SELECT 1 FROM media_episodes e WHERE e.season_id = s.id)
         AND NOT EXISTS (SELECT 1 FROM user_season_favorites u WHERE u.season_id = s.id)
         AND EXISTS (SELECT 1 FROM media_files f WHERE f.media_item_id = s.media_item_id)"
    };
}

/// Keeps the record `OrganizeRepo::create` would go on updating.
macro_rules! duplicate_logs {
    () => {
        "SELECT id, source_path FROM (
             SELECT id, source_path, row_number() OVER (
                 PARTITION BY COALESCE(share_storage_node_id::text, source_remote_id, 'path:' || source_path)
                 ORDER BY status IN ('needs_manual_fix', 'skipped_unsupported') DESC,
                          created_at DESC, id DESC
             ) AS position
             FROM organize_logs
             WHERE status IN ('duplicate', 'skipped_inferior', 'needs_manual_fix', 'skipped_unsupported')
         ) ranked WHERE position > 1"
    };
}

macro_rules! stale_log {
    () => {
        "l.status = 'indexed' AND l.media_file_id IS NULL AND l.updated_at < now() - interval '1 day'"
    };
}

macro_rules! unused_share_node {
    () => {
        "n.is_zero_byte_share AND n.synced_at < now() - interval '1 day'
         AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
         AND NOT EXISTS (SELECT 1 FROM organize_logs l WHERE l.share_storage_node_id = n.id)
         AND NOT EXISTS (SELECT 1 FROM storage_nodes child WHERE child.parent_node_id = n.id)"
    };
}

macro_rules! empty_share_link {
    () => {
        "NOT EXISTS (SELECT 1 FROM storage_nodes n
                     WHERE n.account_id = l.account_id AND n.share_code = l.share_code)"
    };
}

/// A copy of a library file is kept even when no row points at it: playback finds it by SHA-1.
macro_rules! unused_node {
    () => {
        "NOT n.is_zero_byte_share AND NOT n.is_dir AND n.synced_at < now() - interval '7 days'
         AND NOT EXISTS (SELECT 1 FROM media_files f WHERE f.storage_node_id = n.id)
         AND NOT EXISTS (SELECT 1 FROM media_files f WHERE lower(btrim(f.sha1)) = lower(btrim(n.sha1)))
         AND NOT EXISTS (SELECT 1 FROM organize_logs l WHERE l.share_storage_node_id = n.id)
         AND NOT EXISTS (SELECT 1 FROM organize_logs l WHERE l.source_remote_id = n.remote_id
                         AND l.status IN ('needs_manual_fix', 'failed_retry'))
         AND NOT EXISTS (SELECT 1 FROM storage_nodes child WHERE child.parent_node_id = n.id)"
    };
}

/// Images are referred to by digest, avatars only by their `TMDb` file name. The metadata is
/// searched as text, so a digest or name counts wherever it is kept.
macro_rules! unused_images {
    () => {
        r#"
        WITH refs AS MATERIALIZED (
            SELECT part AS name FROM media_items, unnest(string_to_array(metadata_json::text, '"')) part
            WHERE length(part) = 64 OR part LIKE '/%'
            UNION SELECT poster_path FROM media_items
            UNION SELECT backdrop_path FROM media_items
            UNION SELECT poster_path FROM media_seasons
            UNION SELECT still_path FROM media_episodes
            UNION SELECT cover_sha256::text FROM libraries
            UNION SELECT poster_path FROM subscriptions
            UNION SELECT poster_path FROM media_requests
            UNION SELECT (regexp_matches(value::text, '[0-9a-f]{64}', 'g'))[1] FROM system_settings
        ), unused AS (
            SELECT a.id FROM media_image_assets a
            WHERE a.last_accessed_at < now() - interval '1 day'
              AND NOT EXISTS (SELECT 1 FROM refs r WHERE r.name = a.sha256_hex::text)
              AND NOT EXISTS (SELECT 1 FROM refs r WHERE r.name = substring(a.source_url from '/[^/?]+$'))
        )
        "#
    };
}

macro_rules! unused_probe {
    () => {
        "p.probed_at < now() - interval '7 days'
         AND NOT EXISTS (SELECT 1 FROM media_files f
                         WHERE lower(f.sha1) = lower(p.sha1) AND f.size_bytes = p.size_bytes)"
    };
}

/// One row: how many, and the first names in order.
macro_rules! counted {
    ($($rows:expr),+) => {
        concat!(
            "SELECT count(*), (array_agg(name ORDER BY name) FILTER (WHERE name IS NOT NULL))[1:$1] FROM (",
            $($rows),+,
            ") found"
        )
    };
}

/// Repository for leftover rows.
pub struct CleanupRepo;

impl CleanupRepo {
    pub async fn count(pool: &PgPool, kind: CleanupKind) -> Result<CleanupCount, DbError> {
        let sql = match kind {
            CleanupKind::DuplicateFiles => counted!(
                "SELECT ",
                work_name!(),
                " AS name FROM (",
                duplicate_files!(),
                ") d JOIN media_files f ON f.id = d.id JOIN media_items i ON i.id = f.media_item_id
                 LEFT JOIN media_episodes e ON e.id = f.episode_id"
            ),
            CleanupKind::UnplayableFiles => counted!(
                "SELECT ",
                work_name!(),
                " AS name FROM media_files f JOIN media_items i ON i.id = f.media_item_id
                 LEFT JOIN media_episodes e ON e.id = f.episode_id WHERE ",
                unplayable_files!()
            ),
            CleanupKind::EmptyWorks => counted!(
                "SELECT i.title AS name FROM media_items i WHERE ",
                empty_item!(),
                " UNION ALL SELECT ",
                work_name!(),
                " FROM media_episodes e JOIN media_items i ON i.id = e.media_item_id WHERE ",
                empty_episode!(),
                " UNION ALL SELECT i.title || ' S' || s.season_number
                 FROM media_seasons s JOIN media_items i ON i.id = s.media_item_id WHERE ",
                empty_season!()
            ),
            CleanupKind::DuplicateLogs => {
                counted!(
                    "SELECT source_path AS name FROM (",
                    duplicate_logs!(),
                    ") d"
                )
            }
            CleanupKind::StaleLogs => counted!(
                "SELECT l.source_path AS name FROM organize_logs l WHERE ",
                stale_log!()
            ),
            CleanupKind::ShareLeftovers => counted!(
                "SELECT n.name FROM storage_nodes n WHERE ",
                unused_share_node!(),
                " UNION ALL SELECT COALESCE(l.title, l.share_code) FROM share_links l WHERE ",
                empty_share_link!()
            ),
            CleanupKind::UnusedNodes => {
                counted!("SELECT n.name FROM storage_nodes n WHERE ", unused_node!())
            }
            CleanupKind::SubtitleTexts => {
                counted!("SELECT file_name AS name FROM media_subtitles WHERE content IS NOT NULL")
            }
            CleanupKind::UnusedImages => {
                counted!(unused_images!(), "SELECT NULL::text AS name FROM unused")
            }
            CleanupKind::UnusedProbes => counted!(
                "SELECT NULL::text AS name FROM media_probe_cache p WHERE ",
                unused_probe!()
            ),
            CleanupKind::ExpiredSessions => {
                counted!("SELECT device_name AS name FROM api_tokens WHERE expires_at < now()")
            }
        };
        let (count, samples): (i64, Option<Vec<String>>) = sqlx::query_as(sql)
            .bind(i32::try_from(SAMPLES).unwrap_or(i32::MAX))
            .fetch_one(pool)
            .await?;
        Ok(CleanupCount {
            kind,
            needs_review: kind.needs_review(),
            count,
            samples: samples.unwrap_or_default(),
        })
    }

    pub async fn duplicate_files(pool: &PgPool) -> Result<Vec<DuplicateFile>, DbError> {
        Ok(sqlx::query_as(duplicate_files!()).fetch_all(pool).await?)
    }

    /// Removes a duplicate media file row after handing what hangs on it to the one that stays:
    /// how far everybody watched, subtitles, organize records and the lock against replacement.
    /// `false` when the two are not the same file any more.
    pub async fn merge_duplicate_file(
        pool: &PgPool,
        DuplicateFile { id, keep_id }: DuplicateFile,
    ) -> Result<bool, DbError> {
        let mut tx = pool.begin().await?;
        let same: Vec<bool> = sqlx::query_scalar(
            r"
            SELECT a.id <> b.id FROM media_files a JOIN media_files b
              ON b.media_item_id = a.media_item_id
             AND b.episode_id IS NOT DISTINCT FROM a.episode_id
             AND b.storage_node_id IS NOT DISTINCT FROM a.storage_node_id
             AND (a.storage_node_id IS NOT NULL OR b.local_or_strm_path = a.local_or_strm_path)
            WHERE a.id = $1 AND b.id = $2 AND (b.is_current OR NOT a.is_current)
            FOR UPDATE
            ",
        )
        .bind(id)
        .bind(keep_id)
        .fetch_all(&mut *tx)
        .await?;
        if same != [true] {
            return Ok(false);
        }
        MediaRepo::carry_progress_tx(&mut tx, id, keep_id).await?;
        // Of two subtitles with one name, the one whose text was already fetched stays.
        for sql in [
            r"
            DELETE FROM media_subtitles k USING media_subtitles d
            WHERE k.media_file_id = $2 AND d.media_file_id = $1 AND d.file_name = k.file_name
              AND k.content IS NULL AND k.fetched_at IS NULL
              AND (d.content IS NOT NULL OR d.fetched_at IS NOT NULL)
            ",
            r"
            UPDATE media_subtitles d SET media_file_id = $2
            WHERE d.media_file_id = $1
              AND NOT EXISTS (SELECT 1 FROM media_subtitles k
                              WHERE k.media_file_id = $2 AND k.file_name = d.file_name)
            ",
            "UPDATE organize_logs SET media_file_id = $2 WHERE media_file_id = $1",
            "UPDATE borrowed_copies SET media_file_id = $2 WHERE media_file_id = $1",
            r"
            UPDATE media_files k SET manual_locked = TRUE FROM media_files d
            WHERE k.id = $2 AND d.id = $1 AND d.manual_locked AND NOT k.manual_locked
            ",
            "DELETE FROM media_files WHERE id = $1 AND $2::uuid IS NOT NULL",
        ] {
            sqlx::query(sql)
                .bind(id)
                .bind(keep_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Library files whose account was removed and that nothing can play any more.
    pub async fn unplayable_files(pool: &PgPool) -> Result<Vec<MediaDeleteScope>, DbError> {
        let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(concat!(
            "SELECT f.id, f.media_item_id, i.library_id
             FROM media_files f JOIN media_items i ON i.id = f.media_item_id WHERE ",
            unplayable_files!(),
            " ORDER BY f.media_item_id"
        ))
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(file_id, media_item_id, library_id)| MediaDeleteScope::File {
                    media_item_id,
                    file_id,
                    library_id,
                },
            )
            .collect())
    }

    /// Removes every row of `kind` and returns how many. Kinds that involve files are not
    /// removed here: duplicate and unplayable media files, subtitle texts and images.
    pub async fn delete(pool: &PgPool, kind: CleanupKind) -> Result<u64, DbError> {
        let statements: &[&'static str] = match kind {
            CleanupKind::EmptyWorks => &[
                concat!("DELETE FROM media_items i WHERE ", empty_item!()),
                concat!("DELETE FROM media_episodes e WHERE ", empty_episode!()),
                concat!("DELETE FROM media_seasons s WHERE ", empty_season!()),
            ],
            CleanupKind::DuplicateLogs => &[concat!(
                "DELETE FROM organize_logs WHERE id IN (SELECT id FROM (",
                duplicate_logs!(),
                ") d)"
            )],
            CleanupKind::StaleLogs => {
                &[concat!("DELETE FROM organize_logs l WHERE ", stale_log!())]
            }
            CleanupKind::ShareLeftovers => &[
                concat!("DELETE FROM storage_nodes n WHERE ", unused_share_node!()),
                concat!("DELETE FROM share_links l WHERE ", empty_share_link!()),
            ],
            CleanupKind::UnusedNodes => &[concat!(
                "DELETE FROM storage_nodes n WHERE ",
                unused_node!()
            )],
            CleanupKind::UnusedProbes => &[concat!(
                "DELETE FROM media_probe_cache p WHERE ",
                unused_probe!()
            )],
            CleanupKind::ExpiredSessions => &["DELETE FROM api_tokens WHERE expires_at < now()"],
            CleanupKind::DuplicateFiles
            | CleanupKind::UnplayableFiles
            | CleanupKind::SubtitleTexts
            | CleanupKind::UnusedImages => &[],
        };
        let mut removed = 0;
        let mut tx = pool.begin().await?;
        for sql in statements {
            removed += sqlx::query(*sql).execute(&mut *tx).await?.rows_affected();
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Removes the records of images nothing shows and returns how many, with the digests whose
    /// files can go too.
    pub async fn delete_unused_images(pool: &PgPool) -> Result<(u64, Vec<String>), DbError> {
        let digests: Vec<String> = sqlx::query_scalar(concat!(
            unused_images!(),
            "DELETE FROM media_image_assets a USING unused u
             WHERE a.id = u.id AND a.last_accessed_at < now() - interval '1 day'
             RETURNING a.sha256_hex::text"
        ))
        .fetch_all(pool)
        .await?;
        let removed = u64::try_from(digests.len()).unwrap_or(u64::MAX);
        Ok((removed, digests))
    }

    /// Whether an image record or a library cover uses this digest.
    pub async fn image_in_use(pool: &PgPool, sha256_hex: &str) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM media_image_assets WHERE sha256_hex = $1)
                 OR EXISTS (SELECT 1 FROM libraries WHERE cover_sha256 = $1)",
        )
        .bind(sha256_hex)
        .fetch_one(pool)
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::{Database, DbConfig, MIGRATOR};

    async fn exec(pool: &PgPool, sql: &'static str) {
        sqlx::raw_sql(sql)
            .execute(pool)
            .await
            .unwrap_or_else(|err| panic!("{err}: {sql}"));
    }

    async fn names(pool: &PgPool, sql: &'static str) -> BTreeSet<String> {
        sqlx::query_scalar::<_, String>(sql)
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Ids end in the number the comments use; every name says whether the row has to go.
    const FIXTURES: &str = r#"
    CREATE FUNCTION u(n int) RETURNS uuid LANGUAGE sql IMMUTABLE AS
        $$ SELECT ('00000000-0000-7000-8000-' || lpad(n::text, 12, '0'))::uuid $$;
    CREATE FUNCTION old() RETURNS timestamptz LANGUAGE sql AS $$ SELECT now() - interval '30 days' $$;

    INSERT INTO users (id, username, password_hash, role) VALUES (u(1), 'viewer', 'x', 'member');
    INSERT INTO storage_accounts (id, driver_type, display_name, account_role) VALUES (u(1), 'p115', 'main', 'primary');
    INSERT INTO libraries (id, name, media_kind, root_path, cover_sha256, cover_mime)
        VALUES (u(1), 'lib', 'movie', '/m', repeat('c', 64), 'image/jpeg');

    INSERT INTO media_items (id, library_id, media_kind, media_source, media_external_id, title,
                             poster_path, metadata_json, created_at, updated_at) VALUES
        (u(1), u(1), 'movie', 'tmdb', '1', 'keep film', repeat('1', 64),
         jsonb_build_object('logo_sha', repeat('2', 64), 'cast', '[{"profile_path": "/face.jpg"}]'::jsonb,
                            'collection', jsonb_build_object('id', 9, 'poster_sha', repeat('3', 64))), old(), old()),
        (u(2), u(1), 'tv', 'tmdb', '2', 'keep series', NULL, '{}', old(), old()),
        (u(3), u(1), 'movie', 'tmdb', '3', 'drop empty', NULL, '{}', old(), old()),
        (u(4), u(1), 'movie', 'tmdb', '4', 'keep favorite', NULL, '{}', old(), old()),
        (u(5), u(1), 'movie', 'tmdb', '5', 'keep subscribed', NULL, '{}', old(), old()),
        (u(6), u(1), 'movie', 'tmdb', '6', 'keep new', NULL, '{}', now(), now());
    INSERT INTO user_favorites (user_id, media_item_id) VALUES (u(1), u(4));
    INSERT INTO subscriptions (user_id, media_source, media_external_id, media_kind, state, title, poster_path)
        VALUES (u(1), 'tmdb', '5', 'movie', 'searching', 'x', repeat('4', 64));
    INSERT INTO media_seasons (id, media_item_id, season_number, poster_path) VALUES
        (u(1), u(2), 1, repeat('5', 64)), (u(2), u(2), 2, NULL), (u(3), u(2), 3, NULL);
    INSERT INTO media_episodes (id, media_item_id, season_id, season_number, episode_number, title) VALUES
        (u(1), u(2), u(1), 1, 1, 'keep'), (u(2), u(2), u(1), 1, 2, 'drop'),
        (u(3), u(2), u(1), 1, 3, 'keep favorite'), (u(4), u(2), u(2), 2, 1, 'drop with season'),
        (u(5), u(2), u(1), 1, 4, 'keep same file');
    INSERT INTO user_episode_favorites (user_id, episode_id) VALUES (u(1), u(3));

    INSERT INTO storage_nodes (id, account_id, remote_id, pickcode, sha1, name, is_dir, is_zero_byte_share,
                               share_code, synced_at) VALUES
        (u(1), u(1), '1', 'p1', repeat('a', 40), 'keep film', FALSE, FALSE, NULL, old()),
        (u(2), u(1), '2', 'p2', repeat('b', 40), 'keep episodes', FALSE, FALSE, NULL, old()),
        (u(3), u(1), '3', 'p3', repeat('A', 40), 'keep copy', FALSE, FALSE, NULL, old()),
        (u(4), u(1), '4', 'p4', repeat('d', 40), 'drop unused', FALSE, FALSE, NULL, old()),
        (u(5), u(1), '5', 'p5', repeat('e', 40), 'keep recent', FALSE, FALSE, NULL, now()),
        (u(6), u(1), '6', 'p6', repeat('f', 40), 'keep waiting', FALSE, FALSE, NULL, old()),
        (u(7), u(1), '7', NULL, NULL, 'keep folder', TRUE, FALSE, NULL, old()),
        (u(8), u(1), 'share:gone:1', NULL, NULL, 'drop share node', FALSE, TRUE, 'gone', old()),
        (u(9), u(1), 'share:live:1', NULL, NULL, 'keep share node', FALSE, TRUE, 'live', old()),
        (u(10), u(1), 'share:wait:1', NULL, NULL, 'keep share waiting', FALSE, TRUE, 'wait', old()),
        (u(11), u(1), 'share:new:1', NULL, NULL, 'keep share new', FALSE, TRUE, 'new', now()),
        (u(12), u(1), '12', 'p12', '9' || repeat('0', 39), 'keep copy of a lost file', FALSE, FALSE, NULL, old());
    INSERT INTO share_links (account_id, share_code) VALUES
        (u(1), 'gone'), (u(1), 'live'), (u(1), 'wait'), (u(1), 'new'), (u(1), 'empty');

    INSERT INTO media_files (id, media_item_id, episode_id, storage_node_id, local_or_strm_path, size_bytes,
                             sha1, is_current, manual_locked, updated_at) VALUES
        (u(1), u(1), NULL, u(1), '115://' || u(1) || '/film.mkv', 10, repeat('a', 40), TRUE, FALSE, old()),
        (u(2), u(1), NULL, u(1), '115://' || u(1) || '/film.mkv', 10, repeat('a', 40), FALSE, TRUE, now()),
        (u(3), u(1), NULL, u(9), '115://' || u(1) || '/other version.mkv', 11, NULL, TRUE, FALSE, old()),
        -- one file holding two episodes
        (u(4), u(2), u(1), u(2), '115://' || u(1) || '/e1e2.mkv', 12, repeat('b', 40), TRUE, FALSE, old()),
        (u(5), u(2), u(5), u(2), '115://' || u(1) || '/e1e2.mkv', 12, repeat('b', 40), TRUE, FALSE, old()),
        -- local files, one recorded twice
        (u(6), u(1), NULL, NULL, '/m/local.mkv', 13, NULL, TRUE, FALSE, old()),
        (u(7), u(1), NULL, NULL, '/m/local.mkv', 13, NULL, FALSE, FALSE, old()),
        (u(8), u(1), NULL, NULL, '/m/local 2.strm', 14, NULL, TRUE, FALSE, old()),
        -- of accounts that are gone; the second still plays from a copy
        (u(9), u(1), NULL, NULL, '115://' || u(99) || '/lost.mkv', 15, '8' || repeat('0', 39), TRUE, FALSE, old()),
        (u(10), u(1), NULL, NULL, '115://' || u(99) || '/copied.mkv', 16, '9' || repeat('0', 39), TRUE, FALSE, old()),
        (u(11), u(1), NULL, NULL, '115://' || u(1) || '/node lost.mkv', 17, NULL, TRUE, FALSE, old());
    INSERT INTO playback_progress (user_id, media_file_id, position_ms, updated_at) VALUES
        (u(1), u(1), 100, old()), (u(1), u(2), 900, now()), (u(1), u(7), 700, now());
    INSERT INTO media_subtitles (id, media_file_id, file_name, format, label, content, fetched_at, origin) VALUES
        (u(1), u(1), 'a.srt', 'srt', 'not fetched', NULL, NULL, 'sidecar'),
        (u(2), u(2), 'a.srt', 'srt', 'fetched', 'text', now(), 'sidecar'),
        (u(3), u(2), 'ai.srt', 'srt', 'generated', 'text', now(), 'generated'),
        (u(4), u(1), 'b.srt', 'srt', 'kept text', NULL, now(), 'sidecar'),
        (u(5), u(2), 'b.srt', 'srt', 'other text', 'text', now(), 'sidecar');

    INSERT INTO organize_logs (id, source_path, status, media_file_id, source_remote_id, share_storage_node_id,
                               parse_snapshot, rollback_payload, created_at, updated_at) VALUES
        (u(1), 'keep: owns film', 'indexed', u(2), '1', NULL, '{}', '{}', old(), old()),
        (u(2), 'drop: file gone', 'indexed', NULL, '40', NULL, '{}', '{}', old(), old()),
        (u(3), 'keep: just gone', 'indexed', NULL, '41', NULL, '{}', '{}', now(), now()),
        (u(4), 'drop: older skip', 'duplicate', u(1), '42', NULL, '{}', '{}', old(), old()),
        (u(5), 'keep: newer skip', 'skipped_inferior', u(1), '42', NULL, '{}', '{}', now(), now()),
        (u(6), 'keep: waiting', 'needs_manual_fix', NULL, '6', NULL, '{}', '{}', old(), old()),
        (u(7), 'keep: share waiting', 'needs_manual_fix', NULL, NULL, u(10), '{}', '{}', old(), old()),
        (u(8), 'keep: undone', 'reverted', NULL, '42', NULL, '{}', '{}', old(), old());

    INSERT INTO media_image_assets (source_url, sha256_hex, mime_type, last_accessed_at) VALUES
        ('https://i/keep-poster.jpg', repeat('1', 64), 'image/jpeg', old()),
        ('https://i/keep-logo.png', repeat('2', 64), 'image/png', old()),
        ('https://i/keep-collection.jpg', repeat('3', 64), 'image/jpeg', old()),
        ('https://i/keep-subscription.jpg', repeat('4', 64), 'image/jpeg', old()),
        ('https://i/keep-season.jpg', repeat('5', 64), 'image/jpeg', old()),
        ('https://i/keep-cover.jpg', repeat('c', 64), 'image/jpeg', old()),
        ('https://i/t/p/w185/face.jpg', repeat('6', 64), 'image/jpeg', old()),
        ('https://i/keep-recent.jpg', repeat('7', 64), 'image/jpeg', now()),
        ('https://i/drop.jpg', repeat('8', 64), 'image/jpeg', old()),
        ('https://i/drop-same.jpg', repeat('7', 64), 'image/jpeg', old());
    INSERT INTO media_probe_cache (sha1, size_bytes, streams_json, raw_ffprobe_json, probed_at) VALUES
        (repeat('A', 40), 10, '[]', '{}', old()), (repeat('a', 40), 999, '[]', '{}', old()),
        (repeat('d', 40), 5, '[]', '{}', old()), (repeat('e', 40), 5, '[]', '{}', now());
    INSERT INTO api_tokens (user_id, token_kind, token_hash, device_name, expires_at) VALUES
        (u(1), 'web_session', decode(repeat('01', 32), 'hex'), 'drop', now() - interval '1 hour'),
        (u(1), 'web_session', decode(repeat('02', 32), 'hex'), 'keep', now() + interval '1 hour'),
        (u(1), 'web_session', decode(repeat('03', 32), 'hex'), 'keep forever', NULL);
    "#;

    #[tokio::test]
    #[ignore = "requires a fresh isolated PostgreSQL 18 database"]
    #[allow(clippy::too_many_lines)]
    async fn cleanup_removes_leftovers_and_nothing_in_use() {
        let url = std::env::var("MERIDIAN_CLEANUP_TEST_DATABASE_URL").unwrap();
        let pool = Database::connect(&DbConfig::new(url))
            .await
            .unwrap()
            .pool()
            .clone();
        MIGRATOR.run(&pool).await.unwrap();
        for kind in CleanupKind::ALL {
            let found = CleanupRepo::count(&pool, kind).await.unwrap();
            assert_eq!(
                (found.count, found.samples.len()),
                (0, 0),
                "{kind:?} on a new database"
            );
        }
        exec(&pool, FIXTURES).await;

        let mut counts = Vec::new();
        for kind in CleanupKind::ALL {
            let found = CleanupRepo::count(&pool, kind).await.unwrap();
            assert!(
                found.samples.iter().all(|s| !s.starts_with("keep:")),
                "{found:?}"
            );
            counts.push(found.count);
        }
        // Season 2 loses its only episode in the same step and is not counted yet.
        assert_eq!(counts, [2, 1, 4, 1, 1, 2, 1, 3, 2, 2, 1]);

        let duplicates = CleanupRepo::duplicate_files(&pool).await.unwrap();
        assert_eq!(duplicates.len(), 2);
        for file in &duplicates {
            let swapped = DuplicateFile {
                id: file.keep_id,
                keep_id: file.id,
            };
            assert!(
                !CleanupRepo::merge_duplicate_file(&pool, swapped)
                    .await
                    .unwrap(),
                "a current file never gives way to a replaced one"
            );
            assert!(
                CleanupRepo::merge_duplicate_file(&pool, *file)
                    .await
                    .unwrap()
            );
            assert!(
                !CleanupRepo::merge_duplicate_file(&pool, *file)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            names(
                &pool,
                "SELECT right(media_file_id::text, 1) || ':' || position_ms FROM playback_progress"
            )
            .await,
            set(&["1:900", "6:700"]),
            "the latest position moves along"
        );
        assert_eq!(
            names(&pool, "SELECT label FROM media_subtitles").await,
            set(&["fetched", "generated", "kept text"])
        );
        assert_eq!(
            names(
                &pool,
                "SELECT f.manual_locked::text || (l.media_file_id = f.id)::text
                 FROM media_files f, organize_logs l WHERE f.id = u(1) AND l.id = u(1)"
            )
            .await,
            set(&["truetrue"])
        );

        let lost = CleanupRepo::unplayable_files(&pool).await.unwrap();
        assert!(
            matches!(lost[..], [MediaDeleteScope::File { file_id, .. }] if file_id.to_string().ends_with("009"))
        );

        assert_eq!(
            CleanupRepo::delete(&pool, CleanupKind::EmptyWorks)
                .await
                .unwrap(),
            5
        );
        for kind in [
            CleanupKind::DuplicateLogs,
            CleanupKind::StaleLogs,
            CleanupKind::ShareLeftovers,
            CleanupKind::UnusedNodes,
            CleanupKind::UnusedProbes,
            CleanupKind::ExpiredSessions,
        ] {
            assert!(
                CleanupRepo::delete(&pool, kind).await.unwrap() > 0,
                "{kind:?}"
            );
            assert_eq!(
                CleanupRepo::count(&pool, kind).await.unwrap().count,
                0,
                "{kind:?}"
            );
        }
        let (removed, digests) = CleanupRepo::delete_unused_images(&pool).await.unwrap();
        assert_eq!(removed, 2);
        for sha in digests {
            // The other record of this image was used today.
            assert_eq!(
                CleanupRepo::image_in_use(&pool, &sha).await.unwrap(),
                sha.starts_with('7')
            );
        }

        assert_eq!(
            names(&pool, "SELECT title FROM media_items").await,
            set(&[
                "keep film",
                "keep series",
                "keep favorite",
                "keep subscribed",
                "keep new"
            ])
        );
        assert_eq!(
            names(&pool, "SELECT title FROM media_episodes").await,
            set(&["keep", "keep favorite", "keep same file"])
        );
        assert_eq!(
            names(&pool, "SELECT season_number::text FROM media_seasons").await,
            set(&["1"])
        );
        for (sql, left) in [
            ("SELECT name FROM storage_nodes", 10),
            ("SELECT source_path FROM organize_logs", 6),
            ("SELECT source_url FROM media_image_assets", 8),
            ("SELECT device_name FROM api_tokens", 2),
        ] {
            let left_over = names(&pool, sql).await;
            assert_eq!(left_over.len(), left, "{left_over:?}");
            assert!(
                left_over.iter().all(|n| !n.contains("drop")),
                "{left_over:?}"
            );
        }
        assert_eq!(
            names(&pool, "SELECT share_code FROM share_links").await,
            set(&["live", "wait", "new"])
        );
        assert_eq!(
            names(
                &pool,
                "SELECT upper(sha1) || size_bytes FROM media_probe_cache"
            )
            .await
            .len(),
            2
        );
        assert_eq!(
            names(&pool, "SELECT id::text FROM media_files").await.len(),
            9
        );
    }
}
