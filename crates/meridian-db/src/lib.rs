//! `SQLx` `PostgreSQL` 18 database access layer, schema migrations, typed
//! repositories, and atomic bootstrap transactions for Meridian.

pub mod acquisitions;
pub mod assistant;
pub mod bootstrap;
pub mod borrowed_copies;
pub mod cleanup;
pub mod cloud_drives;
pub mod collections;
pub mod config_backup;
pub mod diagnostics;
pub mod discover;
pub mod error;
pub mod library_preview;
pub mod media;
pub mod organize;
pub mod outbox;
pub mod playback;
pub mod plugin_market;
pub mod plugins;
pub mod presets;
pub mod quality;
pub mod ratings;
pub mod relink;
pub mod requests;
pub mod secrets;
pub mod series_progress;
pub mod settings;
pub mod shares;
pub mod skip;
pub mod storage_and_libraries;
pub mod subtitles;
pub mod tokens;
pub mod users;
pub mod workflow;

use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
pub use sqlx::{PgPool, Postgres, Transaction};

pub use plugin_market::{
    LibraryArtworkRow, LibrarySummary, PluginMarketRepo, PluginRepositoryRecord,
};

pub use acquisitions::{AcquisitionRecord, AcquisitionRepo, NewAcquisitionParams, PointSpend};
pub use assistant::{
    AssistantCleanup, AssistantMessageRow, AssistantRepo, AssistantSessionRow, AssistantUsage,
    FailedJobRow, NewAssistantMessage,
};
pub use bootstrap::{BootstrapOutcome, BootstrapP115Input, BootstrapParams, bootstrap_instance};
pub use borrowed_copies::{BorrowRepo, BorrowedCopy};
pub use cleanup::{CleanupCount, CleanupKind, CleanupRepo, DuplicateFile};
pub use cloud_drives::{
    CloudDriveRecord, CloudDriveRepo, DRIVE_DRIVER_PREFIX, DRIVE_HANDLE_START, DriveFootprint,
    DriveNode, drive_instance_id,
};
pub use collections::{CollectionFilter, CollectionImagesDue, CollectionRepo, CollectionSummary};
pub use config_backup::{
    BackupCounts, BackupLibraryRow, BackupPluginKvRow, BackupPluginRepoRow,
    BackupRecognitionRuleRow, BackupSettingRow, BackupStorageAccountRow, BackupSubscriptionRow,
    BackupWorkflowRow, ConfigBackupRepo,
};
pub use diagnostics::{DiagnosticCounts, DiagnosticsRepo};
pub use discover::{DiscoverRepo, NewSubscriptionParams, SubscriptionRecord};
pub use error::DbError;
pub use library_preview::{
    LibraryPreviewEpisode, LibraryPreviewFilter, LibraryPreviewItem, LibraryPreviewRepo,
    LibraryPreviewSummary, SavedCloudFile, ShareBackedFile,
};
pub use media::{
    AiEpisodeTranslationPatch, AiSeasonTranslationPatch, AiTranslationUpdateParams,
    BatchShareNodeItem, CloudMediaFileForStrm, HandledShareFingerprint, ImageAssetRecord,
    IndexedFileFingerprint, IndexedSubtitle, LogoSyncDue, MediaDeleteFileRow, MediaDeleteScope,
    MediaEpisodeRecord, MediaFileRecord, MediaItemDetail, MediaItemRecord, MediaLibraryStats,
    MediaRepo, MediaSearchSummary, MediaSeasonRecord, MediaStreamRecord, NewMediaStreamInput,
    PendingProbeFile, ProbeCacheRecord, ProbeQueueStats, SeasonPosterSyncDue, StorageNodeRecord,
    StreamDetails, SyncCursorRecord, UpsertMediaFileParams, UpsertMediaItemParams,
    UpsertStorageNodeParams, parse_share_node_file_id, share_node_remote_id,
};
pub use organize::{
    FileOwnerRow, IndexedCardRow, NewOrganizeLogParams, NewRecognitionRuleParams, OrganizeLogGroup,
    OrganizeLogRecord, OrganizeRepo, RecognitionRuleRecord, RecognitionRuleRepo, SkippedSourceRow,
    UpdateRecognitionRuleParams,
};
pub use outbox::{
    EnqueueOutboxParams, OUTBOX_DELETABLE_STATUSES, OutboxJobRecord, OutboxQueueStats, OutboxRepo,
    RECORD_ONLY_TOPICS, RestartHold, TOPIC_MEDIA_DELETE, compute_backoff_secs,
};
pub use playback::{
    CinemaItemCard, CinemaItemFilters, ContinueWatchingItem, CreditedPerson, DanmakuIdentityRow,
    EmbyChildFilters, EmbyEpisodeLookup, EmbyFilterFacets, EmbyItemCounts, EmbyLibraryCounts,
    EmbySeasonLookup, GenreCount, NextUpEpisodeItem, PlayableFileInfo, PlaybackProgressRecord,
    PlaybackRepo, PlayingFileLabel, SeasonUserStats,
};
pub use plugins::{
    NewPluginInstanceParams, PluginInstanceRecord, PluginPackageRecord, PluginRepo,
    UpsertPluginPackageParams,
};
pub use presets::{PresetBindingRow, PresetRepo, PresetRevisionRow, SavePresetBindingParams};
pub use quality::{
    CurrentBodyRow, DedupFileRow, FileBodyRow, ItemIdentityRow, QualityRepo, RescoreFileRow,
    SlotFileRow,
};
pub use ratings::{RatingRepo, RatingTarget};
pub use relink::{DriveFile, LoggedFile, LostFile, RelinkRepo};
pub use requests::{
    MediaRequestRecord, NewMediaRequestParams, OpenRequest, RequestCounts, RequestFilter,
    RequestRepo, WantedWork,
};
pub use secrets::{SecretMetadata, SecretRepo};
pub use series_progress::{
    SeasonSubscription, SeasonTotal, SeriesProgressRecord, SeriesProgressRepo,
};
pub use settings::SystemSettingsRepo;
pub use shares::{
    ShareCheckResult, ShareKey, ShareLeftovers, ShareLinkRow, ShareMediaFile, ShareRepo,
};
pub use skip::{SkipRepo, SkipRuleRecord, SkipSourceRow};
pub use storage_and_libraries::{
    AccountRemovalImpact, LibraryRecord, NewLibraryParams, NewStorageAccountParams,
    StorageAccountSummary, StorageAndLibraryRepo, UpdateLibraryParams, WorkspaceAccountRemoved,
    workspace_account,
};
pub use subtitles::{
    EmbeddedSubtitleTag, GeneratedSubtitle, MediaSubtitleRecord, NewSubtitleParams,
    StorableSubtitle, SubtitleFillTarget, SubtitleRepo,
};
pub use tokens::{ActiveSessionRecord, TokenRepo};
pub use users::{NewUserParams, UpdateUserParams, UserPublic, UserRecord, UserRepo};
pub use workflow::{
    NodeExecutionParams, NodeExecutionRecord, RunLogRecord, SaveWorkflowParams,
    SystemWorkflowParams, WORKFLOW_RUN_DELETABLE_STATUSES, WorkflowRecord, WorkflowRepo,
    WorkflowRunRecord, WorkflowRunStats, WorkflowRunWithWorkflowRecord,
};

/// Embedded `PostgreSQL` 18 schema migrations (`0001` through `0003`).
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Longest a pooled connection lives before it is closed and, when still needed, reopened.
const CONNECTION_LIFETIME: Duration = Duration::from_mins(5);

/// Configuration for building a [`Database`] connection pool.
#[derive(Debug, Clone)]
pub struct DbConfig {
    pub database_url: String,
    pub max_connections: u32,
    pub acquire_timeout: Duration,
}

impl DbConfig {
    /// Defaults to 10 connections (overridable with `MERIDIAN_DB_MAX_CONNECTIONS`) and a 5s acquire timeout.
    #[must_use]
    pub fn new(database_url: impl Into<String>) -> Self {
        Self {
            database_url: database_url.into(),
            max_connections: std::env::var("MERIDIAN_DB_MAX_CONNECTIONS")
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .map_or(10, |count| count.clamp(2, 100)),
            acquire_timeout: Duration::from_secs(5),
        }
    }
}

/// Managed `PostgreSQL` 18 connection pool wrapper.
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    /// Connects to `PostgreSQL` using `config` without modifying schema state.
    pub async fn connect(config: &DbConfig) -> Result<Self, DbError> {
        let options = config
            .database_url
            .parse::<PgConnectOptions>()?
            .statement_cache_capacity(32)
            // JIT only pays off for long analytical queries. Here it would compile the larger
            // ingest statistics queries with LLVM and leave the compiler resident in the backend.
            .options([("jit", "off")]);
        // Each PostgreSQL backend keeps its catalog caches and prepared plans until the
        // connection closes. The idle queue is FIFO, so background polls (the Outbox worker,
        // every 2s) touch every pooled connection in turn and the idle timeout never fires:
        // the short lifetime is what shrinks the pool back after a busy ingest.
        let pool = PgPoolOptions::new()
            .min_connections(1)
            .idle_timeout(Some(Duration::from_mins(1)))
            .max_lifetime(Some(CONNECTION_LIFETIME))
            .max_connections(config.max_connections)
            .acquire_timeout(config.acquire_timeout)
            .connect_with(options)
            .await?;
        Ok(Self { pool })
    }

    /// Applies all embedded migrations (`0001` and `0002`+) idempotently.
    pub async fn run_migrations(&self) -> Result<(), DbError> {
        MIGRATOR.run(&self.pool).await?;
        Ok(())
    }

    /// Connects to `PostgreSQL` and runs embedded migrations before serving traffic.
    pub async fn connect_and_migrate(config: &DbConfig) -> Result<Self, DbError> {
        let db = Self::connect(config).await?;
        db.run_migrations().await?;
        Ok(db)
    }

    /// Returns a reference to the underlying `PgPool`.
    #[must_use]
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Verifies database connectivity via `SELECT 1`.
    pub async fn ping(&self) -> Result<(), DbError> {
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// Truncates M1 auth/vault/preset/library tables for isolated integration tests.
    #[doc(hidden)]
    pub async fn truncate_m1_tables_for_test(&self) -> Result<(), DbError> {
        sqlx::query(
            "TRUNCATE TABLE api_tokens, storage_accounts, secret_vault, libraries, preset_revisions, preset_bindings, users CASCADE",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn embedded_migrator_contains_initial_and_lld_migrations() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        assert!(versions.contains(&20_261_202_000_001));
        assert!(versions.contains(&20_261_202_000_002));
        assert!(versions.contains(&20_261_203_000_003));
        assert!(versions.contains(&20_261_203_000_004));
        assert!(versions.contains(&20_261_203_000_005));
        assert!(versions.contains(&20_261_203_000_006));
        assert!(versions.contains(&20_261_206_000_022));
        assert!(versions.contains(&20_261_207_000_023));
        assert!(versions.contains(&20_261_207_000_024));
        assert!(versions.contains(&20_261_207_000_025));
        assert!(versions.contains(&20_261_207_000_026));
        assert!(versions.contains(&20_261_211_000_029));
    }

    /// A film in the library, one without a file, a series and a film still searched.
    async fn seed_subscriptions(pool: &PgPool) {
        sqlx::raw_sql(
            r"
            INSERT INTO users (id, username, password_hash, role)
                VALUES ('00000000-0000-0000-0000-000000000001', 'u', 'x', 'super_admin');
            INSERT INTO libraries (name, media_kind, root_path) VALUES ('t', 'movie', '/t');
            INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, title)
                SELECT id, 'movie', 'tmdb', n::text, 'film' FROM libraries, generate_series(1, 2) n;
            INSERT INTO media_files (media_item_id, local_or_strm_path, size_bytes)
                SELECT id, '/t/1.mkv', 1 FROM media_items WHERE media_external_id = '1';
            INSERT INTO subscriptions (user_id, media_source, media_external_id, media_kind, state, title)
                SELECT '00000000-0000-0000-0000-000000000001', 'tmdb', v.ext, v.kind, v.state, v.ext
                FROM (VALUES ('1', 'movie', 'fulfilled'), ('2', 'movie', 'fulfilled'),
                             ('3', 'tv', 'fulfilled'), ('4', 'movie', 'searching')) v(ext, kind, state);
            INSERT INTO media_requests (requester_id, media_source, media_external_id, media_kind,
                                        title, status, subscription_id)
                SELECT user_id, media_source, media_external_id, media_kind, title, 'approved', id
                FROM subscriptions;
            INSERT INTO acquisitions (subscription_id, release_name, link, downloader_plugin_id)
                SELECT id, title, title, 'x' FROM subscriptions;
            ",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Films already in the library leave the list, by the migration and later on, and their
    /// requests count as fulfilled; points stay booked whatever happens to the records.
    #[tokio::test]
    #[ignore = "requires a fresh isolated PostgreSQL 18 database"]
    #[allow(clippy::too_many_lines)]
    async fn subscriptions_finish_on_pg18() {
        const FINISH_MIGRATION: i64 = 20_261_216_000_037;
        let url = std::env::var("MERIDIAN_SUBSCRIPTION_TEST_DATABASE_URL").unwrap();
        let pool = Database::connect(&DbConfig::new(url))
            .await
            .unwrap()
            .pool()
            .clone();
        let db: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(db.starts_with("meridian_test_subscription_"));
        MIGRATOR.run_to(FINISH_MIGRATION - 1, &pool).await.unwrap();
        seed_subscriptions(&pool).await;
        MIGRATOR.run(&pool).await.unwrap();

        let subs = DiscoverRepo::list_all_subscriptions(&pool, None)
            .await
            .unwrap();
        let mut left: Vec<&str> = subs.iter().map(|s| s.media_external_id.as_str()).collect();
        left.sort_unstable();
        assert_eq!(left, ["2", "3", "4"], "film 2 has no file, 3 is a series");
        let status = |ext: &'static str| {
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM media_requests WHERE media_external_id = $1",
            )
            .bind(ext)
            .fetch_one(&pool)
        };
        assert_eq!(status("1").await.unwrap(), "fulfilled");
        assert_eq!(status("4").await.unwrap(), "approved");
        assert!(
            DiscoverRepo::movie_in_library(&pool, "tmdb", "1")
                .await
                .unwrap()
        );
        assert!(
            !DiscoverRepo::movie_in_library(&pool, "tmdb", "2")
                .await
                .unwrap()
        );

        let id = |ext: &str| subs.iter().find(|s| s.media_external_id == ext).unwrap().id;
        DiscoverRepo::note_search(&pool, id("4"), "note")
            .await
            .unwrap();
        let noted = DiscoverRepo::find_subscription_by_id(&pool, id("4"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(noted.last_search_note.as_deref(), Some("note"));
        DiscoverRepo::finish_subscription(&pool, id("4"))
            .await
            .unwrap();
        assert_eq!(
            status("4").await.unwrap(),
            "approved",
            "the library decides when a request ends"
        );
        let reopened = DiscoverRepo::delete_subscription(&pool, id("2"))
            .await
            .unwrap()
            .expect("a requested subscription can be cancelled");
        assert_eq!(reopened.len(), 1);
        assert_eq!(status("2").await.unwrap(), "pending");
        let records = AcquisitionRepo::list(&pool, None, 10).await.unwrap();
        assert_eq!(records.len(), 3, "only the cancelled one's record is gone");

        let gone = AcquisitionRepo::create(
            &pool,
            &NewAcquisitionParams {
                subscription_id: Some(id("4")),
                media_item_id: None,
                season: None,
                episodes: &[],
                release_name: "r",
                size_bytes: None,
                link: "l",
                info_hash: None,
                score: None,
                source: None,
                downloader_plugin_id: "x",
                downloader_instance_id: None,
                task_id: None,
                target: &serde_json::json!({}),
            },
        )
        .await;
        assert!(gone.is_ok(), "recorded although the subscription just left");

        let spend = |points, channel| PointSpend {
            release_name: "r",
            points,
            channel,
            work: Some("tmdb:tv:4"),
        };
        let booked = AcquisitionRepo::spend_points(&pool, &spend(5, "a"))
            .await
            .unwrap();
        AcquisitionRepo::spend_points(&pool, &spend(3, "a"))
            .await
            .unwrap();
        AcquisitionRepo::spend_points(&pool, &spend(2, "b"))
            .await
            .unwrap();
        AcquisitionRepo::refund_points(&pool, booked).await.unwrap();
        let today = AcquisitionRepo::points_spent_today(&pool).await.unwrap();
        assert_eq!(today[&Some("a".to_owned())], 3);
        let work = AcquisitionRepo::points_spent_on(&pool, "tmdb:tv:4")
            .await
            .unwrap();
        assert_eq!((work["a"], work["b"]), (3, 2));
        let each = AcquisitionRepo::points_spent_on_each(&pool, &["tmdb:tv:4".to_owned()])
            .await
            .unwrap();
        let row = |channel: &str, points| {
            let text = |s: &str| s.to_owned();
            (text("tmdb:tv:4"), text(channel), text("r"), points)
        };
        assert_eq!(each, [row("a", 3), row("b", 2)]);

        requests_run_their_course(&pool, id("3")).await;
    }

    /// Two people ask for the same season: one approval covers both, and so does its arrival.
    async fn requests_run_their_course(pool: &PgPool, subscription: Uuid) {
        let person = |n: u128| Uuid::from_u128(n);
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role) VALUES ($1, 'v', 'x', 'member')",
        )
        .bind(person(2))
        .execute(pool)
        .await
        .unwrap();
        let ask = |requester_id, season| NewMediaRequestParams {
            requester_id,
            media_source: "tmdb",
            media_external_id: "9",
            media_kind: "tv",
            title: "show",
            original_title: None,
            release_year: Some(2026),
            poster_path: None,
            season: Some(season),
            note: None,
        };
        let create = async |who, season| {
            RequestRepo::create(pool, &ask(person(who), season))
                .await
                .unwrap()
        };
        let mine = create(1, 2).await.unwrap();
        assert!(create(1, 2).await.is_none(), "asked for already");
        let theirs = create(2, 2).await.unwrap();
        let other = create(2, 1).await.unwrap();
        assert!(
            RequestRepo::edit(pool, other, Some(2), None, None)
                .await
                .is_err(),
            "changing it into one asked for already"
        );

        let mut both = RequestRepo::approve(pool, mine, Some(person(1)), Some(subscription), None)
            .await
            .unwrap();
        both.sort_unstable();
        let mut expected = [mine, theirs];
        expected.sort_unstable();
        assert_eq!(both, expected);
        let found = RequestRepo::find(pool, theirs).await.unwrap().unwrap();
        assert_eq!(found.status, "approved");
        assert_eq!(found.subscription_id, Some(subscription));

        let season = |season| WantedWork {
            media_source: "tmdb".to_owned(),
            media_external_id: "9".to_owned(),
            is_movie: false,
            season: Some(season),
        };
        let wanted = RequestRepo::wanted_works(pool).await.unwrap();
        assert!(wanted.contains(&season(1)) && wanted.contains(&season(2)));
        let done = RequestRepo::fulfill(pool, &season(2)).await.unwrap();
        assert_eq!(done.len(), 2);
        assert_eq!(
            RequestRepo::find(pool, other)
                .await
                .unwrap()
                .unwrap()
                .status,
            "pending",
            "the other season is still missing"
        );
        assert!(create(1, 2).await.is_some(), "it can be asked for again");

        RequestRepo::set_status(pool, other, person(1), "rejected", Some("no"))
            .await
            .unwrap();
        let counts = RequestRepo::counts(pool, Some(person(2))).await.unwrap();
        assert_eq!((counts.total, counts.rejected, counts.fulfilled), (2, 1, 1));
        let filter = RequestFilter {
            requester: Some(person(2)),
            status: Some("rejected"),
        };
        let list = RequestRepo::list(pool, filter, 0, 10).await.unwrap();
        assert_eq!(list[0].reply.as_deref(), Some("no"));
        RequestRepo::set_status(pool, other, person(1), "pending", None)
            .await
            .unwrap();
        let reopened = RequestRepo::find(pool, other).await.unwrap().unwrap();
        assert_eq!(
            (reopened.status.as_str(), reopened.reply),
            ("pending", None)
        );
        assert!(RequestRepo::delete(pool, other).await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires a fresh isolated PostgreSQL 18 database"]
    async fn share_fingerprints_and_atomic_continuation_on_pg18() {
        let url = std::env::var("MERIDIAN_SHARE_TEST_DATABASE_URL").unwrap();
        let pool = Database::connect(&DbConfig::new(url))
            .await
            .unwrap()
            .pool()
            .clone();
        let jit: String = sqlx::query_scalar("SHOW jit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(jit, "off", "pooled connections start with JIT disabled");
        let db: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(db.starts_with("meridian_test_share_"));
        MIGRATOR.run(&pool).await.unwrap();
        let account: uuid::Uuid = sqlx::query_scalar("INSERT INTO storage_accounts (driver_type, display_name, account_role) VALUES ('p115', 'share fixtures', 'primary') RETURNING id").fetch_one(&pool).await.unwrap();
        sqlx::query(r"
            WITH lib AS (
                INSERT INTO libraries (name, media_kind, root_path) VALUES ('test', 'movie', '/test') RETURNING id
            ), work AS (
                INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, title)
                SELECT id, 'movie', 'tmdb', '1', 'test' FROM lib RETURNING id
            ), nodes AS (
                INSERT INTO storage_nodes (account_id, remote_id, share_code, name, is_dir, is_zero_byte_share)
                SELECT $1, id, code, id, FALSE, code IS NOT NULL FROM (VALUES
                    ('share:test:1', 'test'), ('share:test:2', 'test'), ('share:other:3', 'other'), ('4', NULL)
                ) AS fixtures(id, code) RETURNING id, remote_id
            ), files AS (
                INSERT INTO media_files (media_item_id, storage_node_id, local_or_strm_path, size_bytes, sha1, is_current)
                SELECT work.id, nodes.id, nodes.remote_id, 42, repeat('a', 40), nodes.remote_id <> 'share:test:2'
                FROM work CROSS JOIN nodes RETURNING id, local_or_strm_path
            )
            INSERT INTO media_subtitles (media_file_id, file_name, format, label)
            SELECT id, 'test.srt', 'srt', 'test' FROM files WHERE local_or_strm_path = 'share:test:1'
        ").bind(account).execute(&pool).await.unwrap();
        let indexed = MediaRepo::list_indexed_share_fingerprints(&pool, account, "test")
            .await
            .unwrap();
        assert_eq!(indexed.len(), 1);
        let fp = &indexed["share:test:1"];
        assert_eq!(fp.size_bytes, 42);
        assert_eq!(fp.sha1.as_deref(), Some("a".repeat(40).as_str()));
        assert!(fp.subtitles.contains_key("test.srt"));

        check_handled_share_logs(&pool, account).await;
        check_handled_share_iso_logs(&pool, account).await;
        check_series_progress(&pool).await;
        check_image_thumbhash_roundtrip(&pool).await;
        check_same_key_continuation(&pool).await;
        check_log_selection(&pool).await;

        check_share_continuation(&pool).await;
        check_outbox_cancellation(&pool).await;
        check_share_links(&pool, account).await;
        check_dedup_inputs(&pool, account).await;
    }

    /// What the duplicate cleanup plan reads, and dropping the node of a removed share copy.
    async fn check_dedup_inputs(pool: &PgPool, account: uuid::Uuid) {
        let (file, node): (uuid::Uuid, uuid::Uuid) = sqlx::query_as(
            "SELECT id, storage_node_id FROM media_files WHERE local_or_strm_path = 'share:other:3'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let snap = serde_json::json!({
            "input": {"size_bytes": 42, "storage_account_id": account},
            "audit": {"washing_score": 7},
        });
        let shared = serde_json::json!({"generated_local_paths": ["/lib/poster.jpg"]});
        let params = NewOrganizeLogParams {
            source_path: "/in/a.mkv",
            target_path: None,
            media_item_id: None,
            media_file_id: Some(file),
            status: "indexed",
            error_message: None,
            parse_snapshot: &snap,
            source_parent_cid: None,
            source_remote_id: Some("7001"),
            target_parent_cid: None,
            target_remote_id: None,
            action_taken: None,
            rollback_payload: &shared,
            share_storage_node_id: None,
        };
        let owner = OrganizeRepo::create(pool, params.clone()).await.unwrap();
        for (status, source) in [("skipped_inferior", "7002"), ("duplicate", "share:x:1")] {
            OrganizeRepo::create(
                pool,
                NewOrganizeLogParams {
                    status,
                    source_remote_id: Some(source),
                    ..params.clone()
                },
            )
            .await
            .unwrap();
        }
        let owners = OrganizeRepo::list_file_owners(pool, &[file]).await.unwrap();
        assert_eq!((owners.len(), owners[0].log_id), (1, owner.id));
        let skipped = OrganizeRepo::list_skipped_sources(pool).await.unwrap();
        let ours: Vec<_> = skipped.iter().filter(|s| s.media_file_id == file).collect();
        assert_eq!(ours.len(), 1, "share sources are left out");
        assert_eq!(ours[0].account_id, Some(account.to_string()));
        assert_eq!(ours[0].size_bytes, Some(serde_json::json!(42)));
        assert_eq!(ours[0].washing_score, Some(serde_json::json!(7)));

        let paths = ["/lib/poster.jpg".to_owned(), "/lib/none.jpg".to_owned()];
        assert_eq!(
            OrganizeRepo::paths_used_by_other_logs(pool, uuid::Uuid::nil(), &paths)
                .await
                .unwrap(),
            paths[..1]
        );
        assert!(
            OrganizeRepo::paths_used_by_other_logs_excluding(pool, &[owner.id], &paths)
                .await
                .unwrap()
                .is_empty()
        );

        let exists = || {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM storage_nodes WHERE id = $1)",
            )
            .bind(node)
            .fetch_one(pool)
        };
        ShareRepo::delete_unused_node(pool, account, "share:other:3")
            .await
            .unwrap();
        assert!(exists().await.unwrap(), "still played by a file");
        MediaRepo::delete_media_file_and_orphans(pool, file)
            .await
            .unwrap();
        ShareRepo::delete_unused_node(pool, account, "share:other:3")
            .await
            .unwrap();
        assert!(!exists().await.unwrap());
    }

    fn gone_item(file_id: u64) -> BatchShareNodeItem<'static> {
        BatchShareNodeItem {
            file_id,
            name: "gone.mkv",
            size_bytes: 7,
            sha1: None,
        }
    }

    /// Ingests share `gone` with one file in the library and one waiting for a match.
    async fn seed_gone_share(pool: &PgPool, account: uuid::Uuid) -> uuid::Uuid {
        let item = gone_item;
        let nodes = MediaRepo::upsert_share_nodes_batch(
            pool,
            account,
            "gone",
            Some("ABcd"),
            &[item(1), item(2)],
        )
        .await
        .unwrap();
        let (matched, unmatched) = (nodes["share:gone:1"], nodes["share:gone:2"]);
        sqlx::query(
            "INSERT INTO media_files (media_item_id, storage_node_id, local_or_strm_path, size_bytes)
             SELECT id, $1, '/strm/gone.strm', 7 FROM media_items WHERE title = 'test'",
        )
        .bind(matched)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO organize_logs (source_path, status, parse_snapshot, rollback_payload, share_storage_node_id)
             VALUES ('115://gone/gone.mkv', 'needs_manual_fix', '{}', '{}', $1)",
        )
        .bind(unmatched)
        .execute(pool)
        .await
        .unwrap();
        matched
    }

    async fn check_share_paging(pool: &PgPool, account: uuid::Uuid) {
        let one = ShareRepo::get(pool, account, "gone")
            .await
            .unwrap()
            .unwrap();
        assert_eq!((one.share_code.as_str(), one.valid), ("gone", false));
        assert!(
            ShareRepo::get(pool, account, "none")
                .await
                .unwrap()
                .is_none()
        );
        let (total, expired) = ShareRepo::counts(pool).await.unwrap();
        assert!(total >= 1 && expired >= 1);
        let page = ShareRepo::list_page(pool, 0, 1).await.unwrap();
        assert_eq!(page.len(), 1);
        assert!(!page[0].valid, "expired shares come first");
    }

    async fn check_share_expiry(pool: &PgPool, account: uuid::Uuid, key: &ShareKey) {
        let closes = time::OffsetDateTime::from_unix_timestamp(1_900_000_000).unwrap();
        for (expires_at, title) in [(Some(closes), None), (None, Some("Gone".to_owned()))] {
            let alive = ShareCheckResult::Alive {
                title,
                long_term: false,
                expires_at,
            };
            ShareRepo::record_check(pool, account, "gone", &alive)
                .await
                .unwrap();
        }
        assert_eq!(
            ShareRepo::list_expiring(pool).await.unwrap(),
            std::slice::from_ref(key)
        );
        let r = ShareRepo::get(pool, account, "gone")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (r.long_term, r.expires_at),
            (false, Some(closes)),
            "a check that says nothing about the end date keeps the known one"
        );

        sqlx::query(
            r"INSERT INTO storage_nodes (account_id, remote_id, share_code, name, is_dir, is_zero_byte_share)
            VALUES ($1, 'share:spent:1', 'spent', 'x.mkv', FALSE, TRUE)",
        )
        .bind(account)
        .execute(pool)
        .await
        .unwrap();
        for (code, kept) in [("gone", 2_i64), ("spent", 0)] {
            ShareRepo::delete_unused_nodes(pool, account, code)
                .await
                .unwrap();
            let nodes: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM storage_nodes WHERE account_id = $1 AND share_code = $2",
            )
            .bind(account)
            .bind(code)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(nodes, kept, "{code}");
        }
    }

    async fn check_share_links(pool: &PgPool, account: uuid::Uuid) {
        let item = gone_item;
        let matched = seed_gone_share(pool, account).await;
        let row =
            |rows: Vec<ShareLinkRow>| rows.into_iter().find(|r| r.share_code == "gone").unwrap();
        let dead = ShareCheckResult::Dead {
            error: "分享已取消（4100026）".to_owned(),
        };

        assert_eq!(
            ShareRepo::record_check(pool, account, "gone", &dead)
                .await
                .unwrap(),
            2
        );
        let r = row(ShareRepo::list(pool).await.unwrap());
        assert!(!r.valid);
        assert_eq!(r.failed_checks, 1);
        assert_eq!(r.receive_code.as_deref(), Some("ABcd"));
        check_share_paging(pool, account).await;
        assert!(
            ShareRepo::list_due_for_cleanup(pool, 2, 0)
                .await
                .unwrap()
                .is_empty()
        );

        ShareRepo::record_check(pool, account, "gone", &dead)
            .await
            .unwrap();
        let key = ShareKey {
            account_id: account,
            share_code: "gone".to_owned(),
        };
        assert_eq!(
            ShareRepo::list_due_for_cleanup(pool, 2, 0).await.unwrap(),
            vec![key.clone()]
        );
        assert!(
            ShareRepo::list_due_for_cleanup(pool, 2, 24)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(ShareRepo::list_expired(pool).await.unwrap().contains(&key));

        check_share_expiry(pool, account, &key).await;
        let r = row(ShareRepo::list(pool).await.unwrap());
        assert!(r.valid && r.invalid_since.is_none() && r.last_error.is_none());
        assert_eq!((r.failed_checks, r.title.as_deref()), (0, Some("Gone")));

        ShareRepo::record_check(pool, account, "gone", &dead)
            .await
            .unwrap();
        MediaRepo::upsert_share_nodes_batch(pool, account, "gone", Some("ABcd"), &[item(1)])
            .await
            .unwrap();
        let r = row(ShareRepo::list(pool).await.unwrap());
        assert_eq!((r.failed_checks, r.invalid_since), (0, None));
        assert_eq!(
            ShareRepo::media_files(pool, account, "gone")
                .await
                .unwrap()
                .len(),
            1
        );

        let left = ShareRepo::delete_share_leftovers(pool, account, "gone")
            .await
            .unwrap();
        assert_eq!((left.organize_logs, left.nodes), (1, 1));
        let nodes: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM storage_nodes WHERE account_id = $1 AND share_code = 'gone'",
        )
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(nodes, 1);
        sqlx::query("DELETE FROM media_files WHERE storage_node_id = $1")
            .bind(matched)
            .execute(pool)
            .await
            .unwrap();
        let left = ShareRepo::delete_share_leftovers(pool, account, "gone")
            .await
            .unwrap();
        assert_eq!(left.nodes, 1);
        let links: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM share_links WHERE share_code = 'gone'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(links, 0);
    }

    async fn check_handled_share_logs(pool: &PgPool, account: uuid::Uuid) {
        let node = BatchShareNodeItem {
            file_id: 14,
            name: "S01E01.mkv",
            size_bytes: 42,
            sha1: None,
        };
        let nodes = MediaRepo::upsert_share_nodes_batch(
            pool,
            account,
            "test",
            None,
            &[node.clone(), node.clone()],
        )
        .await
        .unwrap();
        assert_eq!(nodes.len(), 1);
        let node_id = nodes["share:test:14"];
        let snap = serde_json::json!({"input": {"storage_node_id": node_id, "size_bytes": 42, "sha1": "aaaa"}});
        let rollback = serde_json::json!({});
        let mut params = NewOrganizeLogParams {
            source_path: "115://fixture/Season 01/S01E01.mkv",
            target_path: None,
            media_item_id: None,
            media_file_id: None,
            status: "needs_manual_fix",
            error_message: None,
            parse_snapshot: &snap,
            source_parent_cid: None,
            source_remote_id: None,
            target_parent_cid: None,
            target_remote_id: None,
            action_taken: None,
            rollback_payload: &rollback,
            share_storage_node_id: Some(node_id),
        };
        let (a, b) = tokio::try_join!(
            OrganizeRepo::create(pool, params.clone()),
            OrganizeRepo::create(pool, params.clone())
        )
        .unwrap();
        assert_eq!(a.id, b.id);
        MediaRepo::upsert_share_nodes_batch(
            pool,
            account,
            "test",
            None,
            &[BatchShareNodeItem {
                size_bytes: 100,
                ..node
            }],
        )
        .await
        .unwrap();
        let lookup = || MediaRepo::list_handled_share_fingerprints(pool, account, "test");
        let handled = lookup().await.unwrap();
        assert_eq!(handled["share:test:14"].size_bytes, 42);
        assert_eq!(handled["share:test:14"].sha1.as_deref(), Some("aaaa"));
        let broken = serde_json::json!({"input": {"size_bytes": "18446744073709551615"}});
        OrganizeRepo::create(
            pool,
            NewOrganizeLogParams {
                parse_snapshot: &broken,
                ..params.clone()
            },
        )
        .await
        .unwrap();
        assert!(lookup().await.unwrap().is_empty());
        params.status = "indexed";
        assert_eq!(
            OrganizeRepo::create(pool, params.clone()).await.unwrap().id,
            a.id
        );
        assert!(lookup().await.unwrap().is_empty());
        params.status = "needs_manual_fix";
        params.share_storage_node_id = None;
        // Files outside shares: one unresolved record per source, whatever the verdict.
        for remote in [None, Some("9001")] {
            params.source_remote_id = remote;
            params.status = "needs_manual_fix";
            let a = OrganizeRepo::create(pool, params.clone()).await.unwrap();
            params.status = "skipped_inferior";
            let b = OrganizeRepo::create(pool, params.clone()).await.unwrap();
            assert_eq!((b.id, b.status.as_str()), (a.id, "skipped_inferior"));
            params.status = "indexed";
            let c = OrganizeRepo::create(pool, params.clone()).await.unwrap();
            assert_eq!(c.id, a.id);
            assert!(c.created_at > a.created_at);
            let d = OrganizeRepo::create(pool, params.clone()).await.unwrap();
            assert_ne!(d.id, a.id);
        }
        params.source_remote_id = Some("9002");
        params.status = "skipped_inferior";
        let other = OrganizeRepo::create(pool, params).await.unwrap();
        assert_eq!(other.source_remote_id.as_deref(), Some("9002"));
    }

    /// ISO images are indexed now, so their old skip records no longer count as handled.
    async fn check_handled_share_iso_logs(pool: &PgPool, account: uuid::Uuid) {
        let snap = serde_json::json!({"input": {"size_bytes": 42}});
        let rollback = serde_json::json!({});
        let params = NewOrganizeLogParams {
            source_path: "115://fixture/disc",
            target_path: None,
            media_item_id: None,
            media_file_id: None,
            status: "skipped_unsupported",
            error_message: None,
            parse_snapshot: &snap,
            source_parent_cid: None,
            source_remote_id: None,
            target_parent_cid: None,
            target_remote_id: None,
            action_taken: None,
            rollback_payload: &rollback,
            share_storage_node_id: None,
        };
        let lookup = || MediaRepo::list_handled_share_fingerprints(pool, account, "test");
        let disc_nodes = MediaRepo::upsert_share_nodes_batch(
            pool,
            account,
            "test",
            None,
            &[
                BatchShareNodeItem {
                    file_id: 15,
                    name: "Avatar.iso",
                    size_bytes: 42,
                    sha1: None,
                },
                BatchShareNodeItem {
                    file_id: 16,
                    name: "00800.m2ts",
                    size_bytes: 42,
                    sha1: None,
                },
            ],
        )
        .await
        .unwrap();
        for id in ["share:test:15", "share:test:16"] {
            OrganizeRepo::create(
                pool,
                NewOrganizeLogParams {
                    share_storage_node_id: Some(disc_nodes[id]),
                    ..params.clone()
                },
            )
            .await
            .unwrap();
        }
        let handled = lookup().await.unwrap();
        assert!(!handled.contains_key("share:test:15"));
        assert!(handled.contains_key("share:test:16"));
    }

    async fn check_series_progress(pool: &PgPool) {
        sqlx::query(
            r"INSERT INTO media_items (library_id, media_kind, media_source, media_external_id, title)
              SELECT id, 'tv', 'tmdb', '777', 'series' FROM libraries WHERE name = 'test'",
        )
        .execute(pool)
        .await
        .unwrap();
        let due = SeriesProgressRepo::due_ids(pool, 10).await.unwrap();
        assert_eq!(due, vec![777]);
        let record = SeriesProgressRecord {
            tmdb_id: 777,
            status: Some("Returning Series".to_owned()),
            seasons: vec![SeasonTotal {
                season_number: 1,
                episode_count: 30,
                air_date: Some("2024-01-05".to_owned()),
            }],
            last_season: Some(1),
            last_episode: Some(15),
            next_season: Some(1),
            next_episode: Some(16),
            next_air_date: None,
            fetched_at: time::OffsetDateTime::now_utc(),
        };
        SeriesProgressRepo::upsert(pool, &record).await.unwrap();
        let stored = SeriesProgressRepo::by_ids(pool, &[777, 1]).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].seasons, record.seasons);
        assert_eq!(stored[0].last_episode, Some(15));
        assert!(
            SeriesProgressRepo::due_ids(pool, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    async fn check_image_thumbhash_roundtrip(pool: &PgPool) {
        let sha = "a".repeat(64);
        let url = "https://example.invalid/test.jpg";
        let image = MediaRepo::upsert_image_asset(pool, url, &sha, "image/jpeg", None, None, &[])
            .await
            .unwrap();
        assert!(image.thumbhash.is_none());
        let found = MediaRepo::list_image_assets_by_sources(pool, &[url.into(), "missing".into()])
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[url].id, image.id);
        let missing = MediaRepo::list_image_assets_missing_thumbhash(pool, &[], 10)
            .await
            .unwrap();
        assert_eq!(missing, vec![(sha.clone(), "image/jpeg".to_owned())]);
        assert!(
            MediaRepo::list_image_assets_missing_thumbhash(pool, std::slice::from_ref(&sha), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            MediaRepo::set_image_thumbhash(pool, &sha, "1QcSHQRnh493V4dIh4eXh1h4kJUI")
                .await
                .unwrap(),
            1
        );
        let resolved = MediaRepo::resolve_thumbhash_map(pool, std::slice::from_ref(&sha))
            .await
            .unwrap();
        assert_eq!(
            resolved.get(&sha).map(String::as_str),
            Some("1QcSHQRnh493V4dIh4eXh1h4kJUI")
        );
        assert!(
            MediaRepo::list_image_assets_missing_thumbhash(pool, &[], 10)
                .await
                .unwrap()
                .is_empty()
        );
        let reloaded = MediaRepo::get_image_asset_by_sha256(pool, &sha)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reloaded.thumbhash.as_deref(),
            Some("1QcSHQRnh493V4dIh4eXh1h4kJUI")
        );
    }

    async fn check_same_key_continuation(pool: &PgPool) {
        let payload = serde_json::json!({});
        let params = EnqueueOutboxParams {
            topic: "same-key-test",
            dedupe_key: Some("share-scan:fixture"),
            payload: &payload,
            max_attempts: 5,
            delay_secs: 0,
        };
        let job = OutboxRepo::enqueue(pool, params.clone()).await.unwrap();
        assert_eq!(
            OutboxRepo::claim_due_jobs(pool, "test", 1).await.unwrap()[0].id,
            job.id
        );
        assert_eq!(
            OutboxRepo::enqueue(pool, params.clone()).await.unwrap().id,
            job.id
        );
        let (_, next) = OutboxRepo::complete_and_enqueue_next(
            pool,
            job.id,
            &payload,
            EnqueueOutboxParams {
                delay_secs: 3600,
                ..params.clone()
            },
        )
        .await
        .unwrap();
        let next = next.unwrap();
        assert_ne!(next.id, job.id);
        assert_eq!(
            OutboxRepo::enqueue(pool, params.clone()).await.unwrap().id,
            next.id
        );
        OutboxRepo::request_cancel(pool, next.id).await.unwrap();
        let active = OutboxRepo::enqueue(
            pool,
            EnqueueOutboxParams {
                delay_secs: 3600,
                ..params
            },
        )
        .await
        .unwrap();
        assert_ne!(active.id, next.id);
        assert!(matches!(
            OutboxRepo::retry_now(pool, next.id).await,
            Err(DbError::Conflict(_))
        ));
        assert_eq!(
            OutboxRepo::delete_finished(pool, &[next.id]).await.unwrap(),
            1
        );
    }

    async fn check_share_continuation(pool: &PgPool) {
        let payload = serde_json::json!({"label": "fixture", "ids": ["id1", "id2"], "share_cursor":{"indexed":["1","2"]}});
        let summary = serde_json::json!({
            "indexed": 500,
            "notices": ["batch finished"],
            "items": vec![serde_json::json!({"file_name": "Example.S01E01.mkv", "detail": "x".repeat(300)}); 500],
        });
        let parent = EnqueueOutboxParams {
            topic: "media.scan",
            dedupe_key: None,
            payload: &payload,
            max_attempts: 5,
            delay_secs: 0,
        };
        let job = OutboxRepo::enqueue(pool, parent).await.unwrap();
        OutboxRepo::claim_due_jobs(pool, "test", 1).await.unwrap();
        let next = EnqueueOutboxParams {
            topic: "media.scan",
            dedupe_key: Some("next"),
            payload: &payload,
            max_attempts: 5,
            delay_secs: 3600,
        };
        // Force the successor insert to fail and verify the parent update is rolled back.
        sqlx::query("ALTER TABLE outbox_jobs ADD CHECK (topic <> 'invalid-test')")
            .execute(pool)
            .await
            .unwrap();
        let invalid = EnqueueOutboxParams {
            topic: "invalid-test",
            ..next.clone()
        };
        assert!(
            OutboxRepo::complete_and_enqueue_next(pool, job.id, &payload, invalid)
                .await
                .is_err()
        );
        assert_eq!(
            OutboxRepo::get(pool, job.id).await.unwrap().unwrap().status,
            "running"
        );
        assert!(
            OutboxRepo::active_keys(pool, "media.scan")
                .await
                .unwrap()
                .is_empty()
        );
        let preexisting = OutboxRepo::enqueue(pool, next.clone()).await.unwrap();
        let (completed, queued) =
            OutboxRepo::complete_and_enqueue_next(pool, job.id, &summary, next.clone())
                .await
                .unwrap();
        assert_eq!(completed.status, "succeeded");
        let queued = queued.unwrap();
        assert_eq!(queued.status, "pending");
        assert_eq!(queued.id, preexisting.id);
        check_compact_outbox_list(pool, job.id, &payload, &summary).await;
        assert!(
            OutboxRepo::complete_and_enqueue_next(pool, job.id, &payload, next)
                .await
                .is_err()
        );
    }

    async fn check_outbox_cancellation(pool: &PgPool) {
        let payload = serde_json::json!({});
        let params = EnqueueOutboxParams {
            topic: "cancel-test",
            dedupe_key: None,
            payload: &payload,
            max_attempts: 2,
            delay_secs: 0,
        };
        let pending = OutboxRepo::enqueue(pool, params.clone()).await.unwrap();
        let stopped = OutboxRepo::request_cancel(pool, pending.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.status, "cancelled");
        assert!(stopped.cancel_requested);
        let running = OutboxRepo::enqueue(pool, params.clone()).await.unwrap();
        let claimed = OutboxRepo::claim_due_jobs(pool, "cancel-test", 1)
            .await
            .unwrap();
        assert_eq!(claimed[0].id, running.id);
        let stopping = OutboxRepo::request_cancel(pool, running.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopping.status, "running");
        assert!(
            OutboxRepo::is_cancel_requested(pool, running.id)
                .await
                .unwrap()
        );
        let partial = serde_json::json!({"indexed":1});
        let (finished, successor) =
            OutboxRepo::complete_and_enqueue_next(pool, running.id, &partial, params.clone())
                .await
                .unwrap();
        assert_eq!(finished.status, "cancelled");
        assert_eq!(finished.result_summary.as_ref(), Some(&partial));
        assert!(successor.is_none());
        let retried = OutboxRepo::retry_now(pool, running.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retried.status, "pending");
        assert!(!retried.cancel_requested);
        assert!(retried.result_summary.is_none());
        OutboxRepo::claim_due_jobs(pool, "cancel-test", 1)
            .await
            .unwrap();
        let stopped_again =
            OutboxRepo::mark_cancelled(pool, running.id, Some(&partial), "已手动停止")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stopped_again.result_summary, Some(partial));
        assert_eq!(OutboxRepo::stats(pool).await.unwrap().cancelled, 2);
        assert_eq!(
            OutboxRepo::delete_finished(pool, &[pending.id, running.id])
                .await
                .unwrap(),
            2
        );

        let interrupted = OutboxRepo::enqueue(pool, params).await.unwrap();
        OutboxRepo::claim_due_jobs(pool, "cancel-test", 1)
            .await
            .unwrap();
        OutboxRepo::request_cancel(pool, interrupted.id)
            .await
            .unwrap();
        assert_eq!(OutboxRepo::recover_stale_running(pool, 0).await.unwrap(), 1);
        assert_eq!(
            OutboxRepo::get(pool, interrupted.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelled"
        );
    }

    async fn check_log_selection(pool: &PgPool) {
        let log_ids: Vec<uuid::Uuid> = sqlx::query_scalar(r#"
            INSERT INTO organize_logs (source_path, status, parse_snapshot)
            VALUES ('/tests/Demo/1.mkv', 'needs_manual_fix', '{"parsed":{"title":"Demo","year":2024}}'),
                   ('/tests/Demo/2.mkv', 'needs_manual_fix', '{"parsed":{"title":"Demo","year":2024}}'),
                   ('/tests/Demo/3.mkv', 'deduplicated', '{}'),
                   ('/tests/Other/1.mkv', 'needs_manual_fix', '{}')
            RETURNING id
        "#).fetch_all(pool).await.unwrap();
        let (groups, total_groups, total_logs) =
            OrganizeRepo::list_groups(pool, Some("needs_manual_fix"), Some("Demo"), 0, 1)
                .await
                .unwrap();
        assert_eq!((groups.len(), total_groups, total_logs), (1, 1, 2));
        let ids = OrganizeRepo::list_reidentifiable_ids(pool, None, Some("Demo"))
            .await
            .unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&log_ids[0]) && ids.contains(&log_ids[1]));
        assert_eq!(
            OrganizeRepo::list_reidentifiable_ids(pool, Some("indexed"), Some("Demo"))
                .await
                .unwrap(),
            Vec::<uuid::Uuid>::new()
        );
    }

    async fn check_compact_outbox_list(
        pool: &PgPool,
        job_id: uuid::Uuid,
        payload: &serde_json::Value,
        summary: &serde_json::Value,
    ) {
        let (listed, total) =
            OutboxRepo::list_page(pool, Some("media.scan"), &["succeeded"], 0, 20)
                .await
                .unwrap();
        assert_eq!(total, 1);
        assert_eq!(listed[0].id, job_id);
        assert_eq!(listed[0].payload, serde_json::json!({"label": "fixture"}));
        assert_eq!(
            listed[0].result_summary,
            Some(serde_json::json!({"indexed": 500, "notices": ["batch finished"]}))
        );
        let full = OutboxRepo::get(pool, job_id).await.unwrap().unwrap();
        assert_eq!(&full.payload, payload);
        assert_eq!(full.result_summary, Some(summary.clone()));
        println!(
            "500-audit job: {} bytes full, {} bytes listed",
            serde_json::to_vec(&full).unwrap().len(),
            serde_json::to_vec(&listed[0]).unwrap().len()
        );
    }
}
