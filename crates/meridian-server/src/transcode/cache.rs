//! Converted segments kept on disk and shared by every viewer of the same file at the same
//! quality, so that seeking back, resuming and watching again cost no work. Old ones go after a
//! while, the least recently used first when the space runs out.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Part of every folder name; bump it when the segments `ffmpeg` makes change.
pub const VERSION: &str = "v2";
/// Below this much free space the cache counts as full, whatever its limit.
const MIN_FREE: u64 = 2 * 1024 * 1024 * 1024;

/// The segments of one file at one quality, in `<root>/<key>/<index>.ts`.
pub struct Entry {
    pub dir: PathBuf,
    state: StdMutex<EntryState>,
}

struct EntryState {
    /// Finished segments and their sizes.
    done: BTreeMap<u32, u64>,
    /// Real start of copied segments, where the plan is only a guess.
    starts: BTreeMap<u32, f64>,
    /// One past the last segment, once a run reached the end of the film.
    end: Option<u32>,
    used: Instant,
}

impl Entry {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            state: StdMutex::new(EntryState {
                done: BTreeMap::new(),
                starts: BTreeMap::new(),
                end: None,
                used: Instant::now(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn path(&self, index: u32) -> PathBuf {
        self.dir.join(format!("{index}.ts"))
    }

    #[must_use]
    pub fn has(&self, index: u32) -> bool {
        self.lock().done.contains_key(&index)
    }

    /// Records a finished segment; `false` when another run was there first.
    pub fn add(&self, index: u32, bytes: u64) -> bool {
        let mut state = self.lock();
        state.used = Instant::now();
        if state.done.contains_key(&index) {
            return false;
        }
        state.done.insert(index, bytes);
        true
    }

    /// Forgets a segment that turned out to be incomplete; `true` when it was present.
    pub fn remove(&self, index: u32) -> bool {
        let mut state = self.lock();
        state.starts.remove(&index);
        state.done.remove(&index).is_some()
    }

    pub fn touch(&self) {
        self.lock().used = Instant::now();
    }

    /// The first segment in `from..to` that is not there yet.
    #[must_use]
    pub fn first_missing(&self, from: u32, to: u32) -> Option<u32> {
        let state = self.lock();
        let to = state.end.map_or(to, |end| to.min(end));
        let mut want = from;
        for index in state.done.range(from..to).map(|(index, _)| *index) {
            if index != want {
                break;
            }
            want += 1;
        }
        (want < to).then_some(want)
    }

    /// Whether any segment in `from..to` is there.
    #[must_use]
    pub fn any_in(&self, from: u32, to: u32) -> bool {
        from < to && self.lock().done.range(from..to).next().is_some()
    }

    #[must_use]
    pub fn end(&self) -> Option<u32> {
        self.lock().end
    }

    pub fn set_end(&self, end: u32) {
        self.lock().end = Some(end);
    }

    #[must_use]
    pub fn start(&self, index: u32) -> Option<f64> {
        self.lock().starts.get(&index).copied()
    }

    /// The nearest known real start at or before `index`.
    #[must_use]
    pub fn start_before(&self, index: u32) -> Option<(u32, f64)> {
        self.lock()
            .starts
            .range(..=index)
            .next_back()
            .map(|(at, secs)| (*at, *secs))
    }

    pub fn set_start(&self, index: u32, secs: f64) {
        self.lock().starts.insert(index, secs);
    }

    fn bytes(&self) -> u64 {
        self.lock().done.values().sum()
    }

    fn idle_for(&self) -> Duration {
        self.lock().used.elapsed()
    }

    /// Forgets the segments before `index` and returns their files.
    fn take_before(&self, index: u32) -> Vec<PathBuf> {
        let mut state = self.lock();
        let kept = state.done.split_off(&index);
        let gone = std::mem::replace(&mut state.done, kept);
        drop(state);
        gone.into_keys().map(|i| self.path(i)).collect()
    }
}

/// All entries, whichever viewer made them.
#[derive(Default)]
pub struct Cache {
    entries: StdMutex<HashMap<PathBuf, Arc<Entry>>>,
    bytes: AtomicU64,
    full: AtomicBool,
}

impl Cache {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Arc<Entry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entry for `key` under `root`, made empty when new.
    pub fn entry(&self, root: &Path, key: &str) -> Arc<Entry> {
        let dir = root.join(key);
        Arc::clone(
            self.entries()
                .entry(dir.clone())
                .or_insert_with(|| Arc::new(Entry::new(dir))),
        )
    }

    /// Bytes on disk, as of the last sweep.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// No room for more than viewers need right now.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    /// Picks up what an earlier process left in `root`; anything unfinished or from another
    /// version goes.
    pub async fn load(&self, root: &Path) {
        let Ok(mut dirs) = tokio::fs::read_dir(root).await else {
            return;
        };
        while let Ok(Some(item)) = dirs.next_entry().await {
            let dir = item.path();
            let current = item
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&format!("{VERSION}-")));
            if !current || !item.file_type().await.is_ok_and(|t| t.is_dir()) {
                remove(&dir).await;
                continue;
            }
            let entry = Entry::new(dir.clone());
            let mut newest = None::<SystemTime>;
            let Ok(mut files) = tokio::fs::read_dir(&dir).await else {
                continue;
            };
            while let Ok(Some(file)) = files.next_entry().await {
                let index = file
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_suffix(".ts"))
                    .and_then(|number| number.parse::<u32>().ok());
                match (index, file.metadata().await) {
                    (Some(index), Ok(meta)) if meta.is_file() => {
                        entry.add(index, meta.len());
                        newest = newest.max(meta.modified().ok());
                    }
                    _ => remove(&file.path()).await,
                }
            }
            if entry.bytes() == 0 {
                remove(&dir).await;
                continue;
            }
            // Age from the files, so that a restart does not make old segments look new.
            let age = newest
                .and_then(|time| time.elapsed().ok())
                .unwrap_or_default();
            entry.lock().used = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            self.entries().insert(dir, Arc::new(entry));
        }
        self.bytes.store(self.total(), Ordering::Relaxed);
    }

    fn total(&self) -> u64 {
        self.entries().values().map(|entry| entry.bytes()).sum()
    }

    /// Removes entries nobody watched for `keep`, then the least recently used ones over `limit`
    /// bytes. Entries an open session uses stay; [`Cache::trim`] makes room in those.
    pub async fn sweep(&self, root: Option<&Path>, limit: u64, keep: Duration) {
        let mut gone = Vec::new();
        {
            let mut entries = self.entries();
            // Only this map holds an entry no session uses.
            let unused = |entry: &Arc<Entry>| Arc::strong_count(entry) == 1;
            entries.retain(|dir, entry| {
                let stale = unused(entry) && (entry.idle_for() >= keep || entry.bytes() == 0);
                if stale {
                    gone.extend(set_aside(dir));
                }
                !stale
            });
            let mut total: u64 = entries.values().map(|entry| entry.bytes()).sum();
            let mut idle: Vec<_> = entries
                .iter()
                .filter(|(_, entry)| unused(entry))
                .map(|(dir, entry)| (entry.idle_for(), entry.bytes(), dir.clone()))
                .collect();
            // Longest unused first.
            idle.sort_by_key(|(idle, ..)| std::cmp::Reverse(*idle));
            for (_, bytes, dir) in idle {
                if total <= limit {
                    break;
                }
                entries.remove(&dir);
                total = total.saturating_sub(bytes);
                gone.extend(set_aside(&dir));
            }
            self.bytes.store(total, Ordering::Relaxed);
            let short =
                root.is_some_and(|root| free_space(root).is_some_and(|free| free < MIN_FREE));
            self.full.store(total >= limit || short, Ordering::Relaxed);
        }
        for dir in gone {
            remove(&dir).await;
        }
    }

    /// Makes room in an entry a session uses: drops what lies before `index`.
    pub async fn trim(&self, entry: &Entry, index: u32) {
        for path in entry.take_before(index) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

/// Moves a folder out of the way while the map is locked, so that a session starting on the same
/// key cannot have its new files deleted with the old ones.
fn set_aside(dir: &Path) -> Option<PathBuf> {
    let trash = dir.with_file_name(format!("trash-{}", uuid::Uuid::now_v7().simple()));
    std::fs::rename(dir, &trash).ok().map(|()| trash)
}

async fn remove(path: &Path) {
    let removed = if tokio::fs::metadata(path).await.is_ok_and(|m| m.is_dir()) {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    };
    if let Err(err) = removed
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %err, "cannot remove a transcode cache file");
    }
}

/// Bytes the server may still write under `path`.
fn free_space(path: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_gaps() {
        let entry = Entry::new(PathBuf::from("/x"));
        for index in [3, 4, 5, 8] {
            assert!(entry.add(index, 10));
        }
        assert!(!entry.add(4, 10));
        assert_eq!(entry.first_missing(3, 100), Some(6));
        assert_eq!(entry.first_missing(0, 100), Some(0));
        assert_eq!(entry.first_missing(8, 9), None);
        entry.set_end(6);
        assert_eq!(entry.first_missing(3, 100), None);
        assert!(entry.any_in(6, 9) && !entry.any_in(6, 8));
        assert!(entry.remove(5));
        assert!(!entry.remove(5));
        assert!(!entry.has(5));
        assert_eq!(entry.first_missing(3, 6), Some(5));
    }

    #[test]
    fn trims_only_what_lies_behind() {
        let entry = Entry::new(PathBuf::from("/x"));
        for index in 0..6 {
            entry.add(index, 10);
        }
        let gone = entry.take_before(4);
        assert_eq!(gone.len(), 4);
        assert_eq!(entry.bytes(), 20);
        assert!(entry.has(4) && !entry.has(3));
    }

    #[tokio::test]
    async fn keeps_what_sessions_use_and_drops_the_oldest() {
        let root = std::env::temp_dir().join(format!("meridian-cache-{}", uuid::Uuid::now_v7()));
        let cache = Cache::default();
        let make = |key: &str| {
            let entry = cache.entry(&root, &format!("{VERSION}-{key}"));
            entry.add(0, 100);
            entry
        };
        let old = make("old");
        old.lock().used = Instant::now().checked_sub(Duration::from_mins(1)).unwrap();
        let held = make("held");
        held.lock().used = Instant::now().checked_sub(Duration::from_mins(2)).unwrap();
        let new = make("new");
        drop((old, new));
        cache.sweep(None, 250, Duration::from_hours(1)).await;
        let left: Vec<_> = cache.entries().keys().cloned().collect();
        assert_eq!(left.len(), 2);
        assert!(!left.contains(&root.join(format!("{VERSION}-old"))));
        assert!(!cache.is_full());
        // Held entries stay even when they alone are over the limit.
        cache.sweep(None, 50, Duration::from_hours(1)).await;
        assert_eq!(cache.entries().len(), 1);
        assert!(cache.is_full());
        drop(held);
        cache.sweep(None, 50, Duration::from_secs(0)).await;
        assert!(cache.entries().is_empty());
    }
}
