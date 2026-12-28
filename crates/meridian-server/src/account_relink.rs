//! Finds the drive files of library files that lost them when their 115 account was removed.
//!
//! Organize logs mostly still have them, so 115 is only asked for a few files to tell whether an
//! account is the same user. For the rest the folder each file was organized into is listed,
//! and matched by content. Nothing is recognized again, moved or written to disk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use meridian_core::CloudWorkspaceConfig;
use meridian_db::cloud_drives::DRIVE_HANDLE_START;
use meridian_db::outbox::EnqueueOutboxParams;
use meridian_db::{
    DbError, DriveFile, LibraryRecord, LoggedFile, LostFile, PgPool, RelinkRepo,
    StorageAccountSummary, StorageAndLibraryRepo, workspace_account,
};
use meridian_media::TaskProgress;
use meridian_storage::CloudClient;
use p115_client::FsNode;
use p115_core::P115Error;
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

use crate::outbox_worker::{self, TOPIC_ACCOUNT_RELINK};
use crate::state::AppState;

/// Files looked up to tell whether an account is the 115 user that organized them. Some may
/// have been deleted since.
const SAMPLES: usize = 5;

/// Pause after listing a folder: a large library has hundreds of them.
const LIST_PAUSE: Duration = Duration::from_secs(1);

const PAGE_SIZE: u32 = 1000;

/// Files not found that a report names.
const MAX_LISTED: usize = 100;

/// What a finished job did.
#[derive(Debug, Default, Serialize)]
pub struct RelinkReport {
    pub relinked: u64,
    pub missing: usize,
    /// The missing ones by name, as far as [`MAX_LISTED`].
    pub failed: Vec<String>,
}

/// The two things asked of a drive.
trait Drive: Sync {
    fn file(&self, id: u64) -> impl Future<Output = Result<FsNode, P115Error>> + Send;
    fn list(&self, cid: u64) -> impl Future<Output = Result<Vec<FsNode>, P115Error>> + Send;
}

impl Drive for CloudClient {
    async fn file(&self, id: u64) -> Result<FsNode, P115Error> {
        self.fs_file(id).await
    }

    async fn list(&self, cid: u64) -> Result<Vec<FsNode>, P115Error> {
        let mut entries = Vec::new();
        let mut stream = self.iter_dir(cid, PAGE_SIZE);
        while let Some(entry) = stream.next_item().await {
            entries.push(entry?);
        }
        tokio::time::sleep(LIST_PAUSE).await;
        Ok(entries)
    }
}

/// Queues a job when files are lost, after a 115 account was added or signed in again.
pub async fn queue_if_lost(state: &AppState) {
    let lost = RelinkRepo::any_lost(state.db.pool()).await;
    queue_when(state, lost).await;
}

/// Queues the first job after an update when files were already lost by then.
pub async fn queue_first(state: &AppState) {
    let due = RelinkRepo::never_looked(state.db.pool(), TOPIC_ACCOUNT_RELINK).await;
    queue_when(state, due).await;
}

async fn queue_when(state: &AppState, due: Result<bool, DbError>) {
    let queued = match due {
        Ok(false) => return,
        Ok(true) => outbox_worker::enqueue(
            state,
            EnqueueOutboxParams {
                topic: TOPIC_ACCOUNT_RELINK,
                dedupe_key: Some("all"),
                payload: &serde_json::json!({}),
                max_attempts: 1,
                delay_secs: 0,
            },
        )
        .await
        .map(|_| ()),
        Err(err) => Err(err),
    };
    if let Err(err) = queued {
        tracing::warn!(error = %err, "failed to queue finding the files of a removed account");
    }
}

/// Runs a [`TOPIC_ACCOUNT_RELINK`] job. What was found before an error stays found.
pub async fn run(
    state: &AppState,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<RelinkReport, String> {
    let pool = state.db.pool();
    let db = |err: DbError| err.to_string();
    let accounts: Vec<_> = StorageAndLibraryRepo::list_storage_accounts(pool)
        .await
        .map_err(db)?
        .into_iter()
        .filter(|a| a.driver_type == "p115" && a.enabled)
        .collect();
    let mut drives = HashMap::new();
    for account in &accounts {
        match state.storage_pool.cloud_client_for(account.id).await {
            Ok(client) => {
                drives.insert(account.id, client);
            }
            Err(err) => {
                tracing::warn!(account_id = %account.id, error = %err, "115 account cannot be used");
            }
        }
    }
    if drives.is_empty() {
        return Err("没有可用的 115 账号".to_owned());
    }
    let workspace = state
        .media_pipeline
        .load_cloud_workspace()
        .await
        .map_err(|err| err.to_string())?;
    let libraries = StorageAndLibraryRepo::list_libraries(pool)
        .await
        .map_err(db)?;
    let mut search = Search {
        pool,
        drives: &drives,
        progress,
        cancel,
        total: RelinkRepo::lost_files(pool).await.map_err(db)?.len(),
        relinked: 0,
    };
    let found = async {
        search.by_logs(&accounts).await?;
        search.by_folders(&accounts, &workspace, &libraries).await
    }
    .await;
    if let Err(err) = found {
        return Err(format!(
            "已找回 {} 个文件，其余没有查完：{err}",
            search.relinked
        ));
    }
    let left = RelinkRepo::lost_files(pool).await.map_err(db)?;
    Ok(RelinkReport {
        relinked: search.relinked,
        missing: left.len(),
        failed: left.iter().take(MAX_LISTED).map(describe).collect(),
    })
}

struct Search<'a, D> {
    pool: &'a PgPool,
    drives: &'a HashMap<Uuid, D>,
    progress: &'a watch::Sender<TaskProgress>,
    cancel: &'a AtomicBool,
    total: usize,
    relinked: u64,
}

impl<D: Drive> Search<'_, D> {
    fn step(&self, current: Option<&str>) {
        self.progress.send_replace(TaskProgress {
            done: usize::try_from(self.relinked).unwrap_or(self.total),
            total: self.total,
            current: current.map(str::to_owned),
        });
    }

    async fn attach(&mut self, account: Uuid, files: &[DriveFile]) -> Result<(), String> {
        self.relinked += RelinkRepo::attach(self.pool, account, files)
            .await
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    /// Takes the drive files from the logs, once an account turns out to be the same 115 user.
    async fn by_logs(&mut self, accounts: &[StorageAccountSummary]) -> Result<(), String> {
        let mut by_account: BTreeMap<String, Vec<DriveFile>> = BTreeMap::new();
        for LoggedFile { account, file } in RelinkRepo::logged_files(self.pool)
            .await
            .map_err(|err| err.to_string())?
        {
            // Plugin drives use ids of their own.
            if file
                .remote_id
                .parse()
                .is_ok_and(|id: u64| id < DRIVE_HANDLE_START)
            {
                by_account.entry(account).or_default().push(file);
            }
        }
        self.step(None);
        for files in by_account.into_values() {
            let mut users = HashSet::new();
            for account in accounts {
                if self.cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                // Every login of a 115 user sees the same files.
                let user = account
                    .p115_uid
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default();
                let Some(drive) = self.drives.get(&account.id) else {
                    continue;
                };
                if !user.is_empty() && !users.insert(user) {
                    continue;
                }
                if holds(drive, &files).await? {
                    self.attach(account.id, &files).await?;
                    self.step(None);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Lists the folder each remaining file was organized into and matches by content.
    async fn by_folders(
        &mut self,
        accounts: &[StorageAccountSummary],
        workspace: &CloudWorkspaceConfig,
        libraries: &[LibraryRecord],
    ) -> Result<(), String> {
        let default = workspace_account(workspace, accounts).ok().flatten();
        let id = |raw: Option<&String>| raw.and_then(|s| s.trim().parse().ok()).filter(|c| *c != 0);
        let shared_root: Option<u64> = id(workspace.library_root_cid.as_ref());
        // Sorted, so the folder of a series comes before those of its seasons.
        let mut folders: BTreeMap<(Uuid, u64, Vec<String>), Vec<LostFile>> = BTreeMap::new();
        let mut nowhere = 0_usize;
        for file in RelinkRepo::lost_files(self.pool)
            .await
            .map_err(|err| err.to_string())?
        {
            let library = libraries.iter().find(|l| l.id == file.library_id);
            let own_root = id(library.and_then(|l| l.target_root_cid.as_ref()));
            let account = library
                .and_then(|l| l.storage_account_id)
                .or(default)
                .filter(|a| self.drives.contains_key(a));
            let (Some(account), Some(root)) = (account, own_root.or(shared_root)) else {
                nowhere += 1;
                continue;
            };
            if let Some(folder) = folder_of(&file.path) {
                folders
                    .entry((account, root, folder))
                    .or_default()
                    .push(file);
            }
        }

        // Folders inside the listed ones, by name.
        let mut known: HashMap<(Uuid, u64), HashMap<String, u64>> = HashMap::new();
        for ((account, root, path), files) in folders {
            let Some(drive) = self.drives.get(&account) else {
                continue;
            };
            self.step(files.first().map(|f| f.title.as_str()));
            let mut folder = Some(root);
            for name in &path {
                let Some(cid) = folder else { break };
                if self.cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                folder = if let Some(inside) = known.get(&(account, cid)) {
                    inside.get(name).copied()
                } else {
                    let inside = subfolders(&list(drive, cid).await?);
                    let next = inside.get(name).copied();
                    known.insert((account, cid), inside);
                    next
                };
            }
            let Some(cid) = folder else { continue };
            if self.cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let entries = list(drive, cid).await?;
            known.insert((account, cid), subfolders(&entries));
            let found: Vec<_> = files.iter().filter_map(|f| find(f, &entries)).collect();
            if !found.is_empty() {
                self.attach(account, &found).await?;
            }
        }
        if nowhere > 0 {
            return Err(format!(
                "有 {nowhere} 个文件不知道去哪里找，请在「媒体库目录 → 默认目录」里选好工作账号和「媒体库」文件夹，再重试"
            ));
        }
        Ok(())
    }
}

/// Whether the drive has one of `files` under the id its log gives.
async fn holds(drive: &impl Drive, files: &[DriveFile]) -> Result<bool, String> {
    for file in files.iter().step_by(files.len().div_ceil(SAMPLES).max(1)) {
        let Ok(id) = file.remote_id.parse() else {
            continue;
        };
        match drive.file(id).await {
            Ok(node) => {
                if node.id == id
                    && (node.pickcode.as_deref() == Some(&file.pickcode)
                        || same_content(node.sha1.as_deref(), file.sha1.as_deref()))
                {
                    return Ok(true);
                }
            }
            Err(err) if stops(&err) => return Err(err.to_string()),
            Err(err) => tracing::debug!(error = %err, "115 account does not have a logged file"),
        }
    }
    Ok(false)
}

/// The entries of a folder; none when it is gone.
async fn list(drive: &impl Drive, cid: u64) -> Result<Vec<FsNode>, String> {
    match drive.list(cid).await {
        Err(P115Error::DirectoryNotFound { .. }) => Ok(Vec::new()),
        entries => entries.map_err(|err| err.to_string()),
    }
}

fn subfolders(entries: &[FsNode]) -> HashMap<String, u64> {
    entries
        .iter()
        .filter(|n| n.is_dir)
        .map(|n| (n.name.clone(), n.id))
        .collect()
}

/// The file with the same content, else for one without a hash the same name and size.
fn find(file: &LostFile, entries: &[FsNode]) -> Option<DriveFile> {
    let name = file.path.rsplit('/').next()?;
    let node = entries.iter().filter(|n| !n.is_dir).find(|n| {
        same_content(n.sha1.as_deref(), file.sha1.as_deref())
            || (file.sha1.is_none()
                && n.name == name
                && u64::try_from(file.size_bytes).is_ok_and(|size| size == n.size_bytes))
    })?;
    Some(DriveFile {
        media_file_id: file.id,
        remote_id: node.id.to_string(),
        pickcode: node.pickcode.clone()?,
        sha1: node.sha1.clone(),
        name: node.name.clone(),
        size_bytes: file.size_bytes,
    })
}

fn same_content(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()))
}

/// The folders between the library folder and the file in `115://<account>/<folder>/…/<name>`.
fn folder_of(path: &str) -> Option<Vec<String>> {
    let mut parts: Vec<_> = path
        .strip_prefix("115://")?
        .split('/')
        .skip(1)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    parts.pop()?;
    Some(parts)
}

fn stops(err: &P115Error) -> bool {
    err.is_risk_signal() || matches!(err, P115Error::SessionExpired { .. })
}

fn describe(file: &LostFile) -> String {
    match (file.season_number, file.episode_number) {
        (Some(season), Some(episode)) => format!("《{}》S{season:02}E{episode:02}", file.title),
        _ => format!("《{}》", file.title),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    /// Folders by id, and what was asked.
    #[derive(Default)]
    struct FakeDrive {
        folders: HashMap<u64, Vec<FsNode>>,
        looked_up: Mutex<Vec<u64>>,
        listed: Mutex<Vec<u64>>,
        risk: bool,
    }

    impl Drive for FakeDrive {
        async fn file(&self, id: u64) -> Result<FsNode, P115Error> {
            self.looked_up.lock().unwrap().push(id);
            let mut all = self.folders.values().flatten();
            all.find(|n| n.id == id)
                .cloned()
                .ok_or(P115Error::DirectoryNotFound { cid: id })
        }

        async fn list(&self, cid: u64) -> Result<Vec<FsNode>, P115Error> {
            if self.risk {
                return Err(P115Error::CaptchaRequired);
            }
            self.listed.lock().unwrap().push(cid);
            let entries = self.folders.get(&cid).cloned();
            entries.ok_or(P115Error::DirectoryNotFound { cid })
        }
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn node(id: u64, name: &str, sha1: Option<char>) -> FsNode {
        FsNode {
            id,
            parent_id: 0,
            name: name.to_owned(),
            is_dir: sha1.is_none(),
            size_bytes: 1000,
            pickcode: sha1.map(|_| format!("pc{id}")),
            sha1: sha1.map(sha),
            mtime: None,
        }
    }

    /// 媒体库(1) / 剧集(2) / Show(3) / Season 1(4), and a film nobody lost(5).
    fn drive() -> FakeDrive {
        FakeDrive {
            folders: HashMap::from([
                (1, vec![node(2, "剧集", None), node(9, "电影", None)]),
                (2, vec![node(3, "Show", None), node(5, "Other", None)]),
                (3, vec![node(4, "Season 1", None)]),
                (
                    4,
                    vec![
                        node(11, "e1.mkv", Some('A')),
                        node(12, "e2.mkv", Some('b')),
                        node(13, "e3.mkv", Some('c')),
                    ],
                ),
            ]),
            ..FakeDrive::default()
        }
    }

    async fn search(
        pool: &PgPool,
        root: Option<&str>,
        drives: HashMap<Uuid, FakeDrive>,
    ) -> (Result<(), String>, u64, HashMap<Uuid, FakeDrive>) {
        let accounts = StorageAndLibraryRepo::list_storage_accounts(pool)
            .await
            .unwrap();
        let libraries = StorageAndLibraryRepo::list_libraries(pool).await.unwrap();
        let workspace = CloudWorkspaceConfig {
            account_id: accounts.first().map(|a| a.id),
            library_root_cid: root.map(str::to_owned),
            ..CloudWorkspaceConfig::default()
        };
        let (progress, _) = watch::channel(TaskProgress {
            done: 0,
            total: 0,
            current: None,
        });
        let cancel = AtomicBool::new(false);
        let mut search = Search {
            pool,
            drives: &drives,
            progress: &progress,
            cancel: &cancel,
            total: 0,
            relinked: 0,
        };
        let result = async {
            search.by_logs(&accounts).await?;
            search.by_folders(&accounts, &workspace, &libraries).await
        }
        .await;
        let relinked = search.relinked;
        (result, relinked, drives)
    }

    async fn links(pool: &PgPool) -> Vec<(i64, Option<String>, Option<String>)> {
        sqlx::query_as(
            "SELECT f.size_bytes, n.remote_id, n.pickcode FROM media_files f \
             LEFT JOIN storage_nodes n ON n.id = f.storage_node_id ORDER BY f.washing_score",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// `MERIDIAN_RELINK_TEST_DATABASE_URL=… cargo test -p meridian-server -- --ignored lost_files`.
    #[tokio::test]
    #[ignore = "needs an empty database in MERIDIAN_RELINK_TEST_DATABASE_URL"]
    async fn lost_files_are_found_through_logs_and_folders() {
        let url = std::env::var("MERIDIAN_RELINK_TEST_DATABASE_URL").unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        meridian_db::MIGRATOR.run(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO storage_accounts (driver_type, display_name, account_role, p115_uid)
                 VALUES ('p115', 'back', 'primary', '100');
             INSERT INTO libraries (name, media_kind, root_path) VALUES ('relink', 'tv', '/tv');
             INSERT INTO media_items (library_id, media_kind, title, media_source, media_external_id)
                 SELECT id, 'tv', 'Show', 'tmdb', '1' FROM libraries WHERE name = 'relink';
             INSERT INTO media_files (media_item_id, local_or_strm_path, size_bytes, sha1, washing_score)
                 SELECT i.id, p, 1000, s, w FROM media_items i, (VALUES
                     ('115://gone/剧集/Show/Season 1/e1.mkv', repeat('a', 40), 1),
                     ('115://gone/剧集/Show/Season 1/e2.mkv', repeat('B', 40), 2),
                     ('115://gone/剧集/Show/Season 1/e3.mkv', NULL, 3),
                     ('115://gone/剧集/Gone/Season 1/e1.mkv', repeat('d', 40), 4),
                     ('/local/film.mkv', NULL, 5)) v(p, s, w);",
        )
        .execute(&pool)
        .await
        .unwrap();
        let log = |score: i32, remote_id: &str, pickcode: &str, sha1: char| {
            sqlx::query(
                "INSERT INTO organize_logs (source_path, status, media_file_id, target_remote_id, parse_snapshot) \
                 SELECT 'x', 'indexed', id, $2, $3 FROM media_files WHERE washing_score = $1",
            )
            .bind(score)
            .bind(remote_id.to_owned())
            .bind(json!({"input": {
                "storage_account_id": "gone", "remote_id": remote_id, "pickcode": pickcode,
                "sha1": sha(sha1), "file_name": "e.mkv",
            }}))
            .execute(&pool)
        };
        log(1, "11", "pc11", 'A').await.unwrap();
        assert!(
            RelinkRepo::never_looked(&pool, TOPIC_ACCOUNT_RELINK)
                .await
                .unwrap()
        );
        let account: Uuid = sqlx::query_scalar("SELECT id FROM storage_accounts")
            .fetch_one(&pool)
            .await
            .unwrap();

        // Another 115 user: the logged id is unknown there and no folder matches.
        let (result, relinked, asked) = search(
            &pool,
            Some("1"),
            HashMap::from([(account, FakeDrive::default())]),
        )
        .await;
        assert_eq!((result, relinked), (Ok(()), 0));
        assert_eq!(*asked[&account].looked_up.lock().unwrap(), [11]);

        // 115 asks for a captcha: what the logs gave stays, and nothing more is asked.
        let risky = FakeDrive {
            risk: true,
            ..drive()
        };
        let (result, relinked, _) =
            search(&pool, Some("1"), HashMap::from([(account, risky)])).await;
        assert!(result.is_err());
        assert_eq!(relinked, 1);

        // Nobody chose the library folder: that is said, not taken for missing files.
        let (result, relinked, asked) =
            search(&pool, None, HashMap::from([(account, drive())])).await;
        assert!(result.unwrap_err().contains("3 个文件"));
        assert_eq!(relinked, 0);
        assert!(asked[&account].listed.lock().unwrap().is_empty());

        // The rest comes from the folders; one lookup of each, and none of unrelated ones.
        let (result, relinked, asked) =
            search(&pool, Some("1"), HashMap::from([(account, drive())])).await;
        assert_eq!((result, relinked), (Ok(()), 2));
        assert_eq!(*asked[&account].listed.lock().unwrap(), [1, 2, 3, 4]);
        let found = |id: u64| (1000, Some(id.to_string()), Some(format!("pc{id}")));
        assert_eq!(
            links(&pool).await,
            [
                found(11),
                found(12),
                found(13),
                (1000, None, None),
                (1000, None, None)
            ]
        );
        let left = RelinkRepo::lost_files(&pool).await.unwrap();
        assert_eq!(left.len(), 1, "only the file no longer in the drive");
        assert!(left[0].path.contains("Gone"));
        let path: String = sqlx::query_scalar(
            "SELECT local_or_strm_path FROM media_files WHERE washing_score = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(path, format!("115://{account}/剧集/Show/Season 1/e1.mkv"));
    }

    #[test]
    fn files_without_a_hash_match_by_name_and_size_only_when_both_agree() {
        let lost = |sha1: Option<char>, size_bytes| LostFile {
            id: Uuid::nil(),
            library_id: Uuid::nil(),
            title: "Show".to_owned(),
            season_number: Some(1),
            episode_number: Some(2),
            path: "115://a/剧集/e1.mkv".to_owned(),
            sha1: sha1.map(sha),
            size_bytes,
        };
        let entries = [node(11, "e1.mkv", Some('a'))];
        assert!(find(&lost(Some('A'), 1), &entries).is_some());
        assert!(find(&lost(Some('b'), 1000), &entries).is_none());
        assert!(find(&lost(None, 1000), &entries).is_some());
        assert!(find(&lost(None, 999), &entries).is_none());
        assert_eq!(
            folder_of("115://a/剧集/e1.mkv"),
            Some(vec!["剧集".to_owned()])
        );
        assert_eq!(folder_of("115://a/e1.mkv"), Some(vec![]));
        assert_eq!(folder_of("/local/e1.mkv"), None);
        assert_eq!(describe(&lost(None, 1)), "《Show》S01E02");
    }
}
