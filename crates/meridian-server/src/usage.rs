//! Live resource usage for the dashboard: CPU, memory per container and free disk space.
//!
//! Meridian has no access to the Docker socket, so every container reports on itself: Meridian
//! reads its own cgroup, `PostgreSQL` reads its cgroup through `pg_read_file`, and `Valkey` answers
//! `INFO memory`. Whatever cannot be read is left out.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as SyncMutex, PoisonError};
use std::time::{Duration, Instant};

use meridian_db::{DiagnosticsRepo, PlaybackRepo};
use serde::Serialize;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::state::AppState;

/// Several open dashboards share one reading.
const FRESH: Duration = Duration::from_millis(1500);
const CPU_INTERVAL: Duration = Duration::from_secs(5);
/// Five minutes, enough to fill the chart when the dashboard opens.
const CPU_HISTORY: usize = 60;
const DISK_REFRESH: Duration = Duration::from_mins(1);
/// A network share that hangs must not hold up the rest.
const DISK_WAIT: Duration = Duration::from_millis(800);
/// Two folders of one volume are read a moment apart, so their free space may differ a little.
const SAME_DISK_TOLERANCE: u64 = 64 * 1024 * 1024;

/// Payload of `GET /api/v1/system/usage`.
#[derive(Debug, Clone, Serialize)]
pub struct SystemUsage {
    pub uptime_secs: u64,
    pub cpu_cores: usize,
    /// Oldest first; empty where `/proc` is not available.
    pub cpu: VecDeque<CpuLoad>,
    /// Counts every CPU reading, so the dashboard can tell a new one from a repeated one.
    pub cpu_readings: u64,
    pub host_memory: Option<Capacity>,
    pub containers: Vec<ContainerMemory>,
    pub disks: Vec<Disk>,
    /// Bytes each 115 account served today.
    pub account_traffic: HashMap<Uuid, i64>,
}

/// Percent of the whole machine.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CpuLoad {
    pub host: f64,
    /// Meridian's part of it, on the same scale.
    pub process: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capacity {
    pub total: u64,
    pub free: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContainerMemory {
    pub name: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Disk {
    /// The folders stored on it.
    pub folders: Vec<&'static str>,
    #[serde(flatten)]
    pub capacity: Capacity,
}

/// Keeps the CPU history and the last answer.
#[derive(Clone)]
pub struct UsageMonitor {
    started: Instant,
    cpu: Arc<SyncMutex<(u64, VecDeque<CpuLoad>)>>,
    inner: Arc<Mutex<Readings>>,
}

#[derive(Default)]
struct Readings {
    last: Option<(Instant, SystemUsage)>,
    disks: Vec<Disk>,
    disks_read_at: Option<Instant>,
    disks_pending: Option<JoinHandle<Vec<Disk>>>,
}

impl Default for UsageMonitor {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            cpu: Arc::default(),
            inner: Arc::default(),
        }
    }
}

impl UsageMonitor {
    /// Records the CPU load until shutdown. Two small reads from memory every few seconds.
    pub fn spawn_cpu_history(&self, mut shutdown: watch::Receiver<bool>) {
        let history = Arc::clone(&self.cpu);
        tokio::spawn(async move {
            let Some(mut before) = CpuTicks::read().await else {
                return;
            };
            loop {
                tokio::select! {
                    () = tokio::time::sleep(CPU_INTERVAL) => {}
                    _ = shutdown.changed() => return,
                }
                let Some(now) = CpuTicks::read().await else {
                    continue;
                };
                if let Some(load) = now.load_since(before) {
                    let mut history = history.lock().unwrap_or_else(PoisonError::into_inner);
                    history.0 += 1;
                    if history.1.len() == CPU_HISTORY {
                        history.1.pop_front();
                    }
                    history.1.push_back(load);
                }
                before = now;
            }
        });
    }

    pub async fn read(&self, state: &AppState) -> SystemUsage {
        let mut readings = self.inner.lock().await;
        if let Some((at, usage)) = &readings.last
            && at.elapsed() < FRESH
        {
            return usage.clone();
        }

        let containers = container_memory(state).await;
        readings.refresh_disks(state).await;
        let (cpu_readings, cpu) = self
            .cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let usage = SystemUsage {
            uptime_secs: self.started.elapsed().as_secs(),
            cpu_cores: std::thread::available_parallelism().map_or(1, usize::from),
            cpu,
            cpu_readings,
            host_memory: read("/proc/meminfo").await.and_then(|s| parse_meminfo(&s)),
            containers,
            disks: readings.disks.clone(),
            account_traffic: PlaybackRepo::list_today_usage(state.db.pool())
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(id, (bytes, _))| (id, bytes))
                .collect(),
        };
        readings.last = Some((Instant::now(), usage.clone()));
        usage
    }
}

impl Readings {
    async fn refresh_disks(&mut self, state: &AppState) {
        if self.disks_pending.is_none() {
            if self
                .disks_read_at
                .is_some_and(|at| at.elapsed() < DISK_REFRESH)
            {
                return;
            }
            let Ok(paths) = state.media_pipeline.load_storage_paths().await else {
                return;
            };
            let folders = [
                ("配置", state.config.data_dir.clone()),
                ("图片缓存", PathBuf::from(paths.cache_images_dir)),
                ("STRM", PathBuf::from(paths.strm_root_dir)),
                ("本地媒体", PathBuf::from(paths.local_media_dir)),
            ];
            self.disks_pending = Some(tokio::task::spawn_blocking(move || {
                group_disks(folders.into_iter().filter_map(|(name, path)| {
                    let stat = rustix::fs::statvfs(&path).ok()?;
                    let capacity = Capacity {
                        total: stat.f_blocks * stat.f_frsize,
                        free: stat.f_bavail * stat.f_frsize,
                    };
                    (capacity.total > 0).then_some((name, capacity))
                }))
            }));
        }
        let Some(pending) = self.disks_pending.as_mut() else {
            return;
        };
        // Still running after the wait: keep the old numbers and look again next time.
        if let Ok(result) = tokio::time::timeout(DISK_WAIT, pending).await {
            self.disks_pending = None;
            self.disks_read_at = Some(Instant::now());
            self.disks = result.unwrap_or_default();
        }
    }
}

async fn container_memory(state: &AppState) -> Vec<ContainerMemory> {
    let (own, postgres, valkey) = tokio::join!(
        own_memory(),
        DiagnosticsRepo::database_cgroup_memory(state.db.pool()),
        state.cache.memory_bytes(),
    );
    let postgres = postgres
        .inspect_err(|err| tracing::debug!(error = %err, "database memory is not readable"))
        .ok()
        .flatten()
        .and_then(|(usage, stat)| parse_cgroup_memory(&usage, &stat));
    [
        ("Meridian", own),
        ("PostgreSQL", postgres),
        ("Valkey", valkey),
    ]
    .into_iter()
    .filter_map(|(name, bytes)| bytes.map(|bytes| ContainerMemory { name, bytes }))
    .collect()
}

async fn own_memory() -> Option<u64> {
    for (usage, stat) in [
        (
            "/sys/fs/cgroup/memory.current",
            "/sys/fs/cgroup/memory.stat",
        ),
        (
            "/sys/fs/cgroup/memory/memory.usage_in_bytes",
            "/sys/fs/cgroup/memory/memory.stat",
        ),
    ] {
        if let (Some(usage), Some(stat)) = (read(usage).await, read(stat).await) {
            return parse_cgroup_memory(&usage, &stat);
        }
    }
    // Not in a container of its own.
    kilobytes(&read("/proc/self/status").await?, "VmRSS:")
}

async fn read(path: &str) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok()
}

/// Memory in use as `docker stats` counts it: without file cache the kernel can drop any time.
fn parse_cgroup_memory(usage: &str, stat: &str) -> Option<u64> {
    let usage: u64 = usage.trim().parse().ok()?;
    let field = |name: &str| {
        stat.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse::<u64>().ok())
    };
    let droppable = field("total_inactive_file ").or_else(|| field("inactive_file "));
    Some(usage.saturating_sub(droppable.unwrap_or(0)))
}

fn parse_meminfo(meminfo: &str) -> Option<Capacity> {
    Some(Capacity {
        total: kilobytes(meminfo, "MemTotal:")?,
        free: kilobytes(meminfo, "MemAvailable:")?,
    })
}

fn kilobytes(text: &str, field: &str) -> Option<u64> {
    let rest = text.lines().find_map(|line| line.strip_prefix(field))?;
    let value: u64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(value * 1024)
}

/// Clock ticks since boot (machine) and since start (Meridian).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTicks {
    total: u64,
    idle: u64,
    process: u64,
}

impl CpuTicks {
    async fn read() -> Option<Self> {
        Self::parse(&read("/proc/stat").await?, &read("/proc/self/stat").await?)
    }

    fn parse(stat: &str, self_stat: &str) -> Option<Self> {
        // user nice system idle iowait irq softirq steal; guest time is already part of user.
        let ticks: Vec<u64> = stat
            .lines()
            .next()?
            .strip_prefix("cpu ")?
            .split_whitespace()
            .take(8)
            .map_while(|field| field.parse().ok())
            .collect();
        // The name in parentheses may contain spaces; utime and stime are fields 14 and 15.
        let mut fields = self_stat.rsplit_once(')')?.1.split_whitespace().skip(11);
        let utime: u64 = fields.next()?.parse().ok()?;
        let stime: u64 = fields.next()?.parse().ok()?;
        Some(Self {
            total: ticks.iter().sum(),
            idle: ticks.get(3)? + ticks.get(4).copied().unwrap_or(0),
            process: utime + stime,
        })
    }

    fn load_since(self, before: Self) -> Option<CpuLoad> {
        let total = self.total.saturating_sub(before.total);
        if total == 0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        let share = |ticks: u64| (ticks as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
        // The idle counter may step back a little between two reads.
        let idle = self.idle.saturating_sub(before.idle).min(total);
        Some(CpuLoad {
            host: share(total - idle),
            process: share(self.process.saturating_sub(before.process)),
        })
    }
}

/// Folders on the same volume become one entry. Bind mounts and btrfs subvolumes report different
/// device ids, so the volume is recognised by its size and free space.
fn group_disks(folders: impl Iterator<Item = (&'static str, Capacity)>) -> Vec<Disk> {
    let mut disks: Vec<Disk> = Vec::new();
    for (name, capacity) in folders {
        let same = disks.iter_mut().find(|disk| {
            disk.capacity.total == capacity.total
                && disk.capacity.free.abs_diff(capacity.free) < SAME_DISK_TOLERANCE
        });
        match same {
            Some(disk) => disk.folders.push(name),
            None => disks.push(Disk {
                folders: vec![name],
                capacity,
            }),
        }
    }
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_shares_are_measured_against_the_whole_machine() {
        let before = CpuTicks::parse(
            "cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1 2 3\n",
            "42 (a (odd) name) S 1 1 1 0 -1 4194304 1 0 0 0 30 20 0 0 20 0 8 0 1 1 1",
        )
        .unwrap();
        assert_eq!(
            before,
            CpuTicks {
                total: 1000,
                idle: 800,
                process: 50
            }
        );
        let now = CpuTicks {
            total: 1400,
            idle: 1100,
            process: 70,
        };
        assert_eq!(
            now.load_since(before),
            Some(CpuLoad {
                host: 25.0,
                process: 5.0
            })
        );
        assert_eq!(now.load_since(now), None);
    }

    #[test]
    fn cgroup_memory_leaves_out_droppable_cache() {
        let v2 = "anon 100\ninactive_file 300\n";
        assert_eq!(parse_cgroup_memory("1000\n", v2), Some(700));
        // v1 lists the container itself and, with `total_`, everything below it.
        let v1 = "inactive_file 10\ntotal_inactive_file 400\n";
        assert_eq!(parse_cgroup_memory("1000", v1), Some(600));
        assert_eq!(parse_cgroup_memory("max", v2), None);
    }

    #[test]
    fn meminfo_is_read_in_bytes() {
        let info = "MemTotal:        2048 kB\nMemFree: 1 kB\nMemAvailable:    1024 kB\n";
        assert_eq!(
            parse_meminfo(info),
            Some(Capacity {
                total: 2048 * 1024,
                free: 1024 * 1024
            })
        );
    }

    #[test]
    fn folders_of_one_volume_share_an_entry() {
        let ssd = Capacity {
            total: 1 << 40,
            free: 1 << 39,
        };
        let drifted = Capacity {
            free: ssd.free - 4096,
            ..ssd
        };
        let hdd = Capacity {
            total: 8 << 40,
            free: 1 << 39,
        };
        let disks = group_disks([("配置", ssd), ("图片缓存", hdd), ("STRM", drifted)].into_iter());
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].folders, ["配置", "STRM"]);
        assert_eq!(disks[1].folders, ["图片缓存"]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reads_this_machine() {
        let before = CpuTicks::read().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(CpuTicks::read().await.unwrap().load_since(before).is_some());
        assert!(own_memory().await.is_some_and(|bytes| bytes > 0));
        let memory = parse_meminfo(&read("/proc/meminfo").await.unwrap()).unwrap();
        assert!(memory.free <= memory.total);
    }
}
