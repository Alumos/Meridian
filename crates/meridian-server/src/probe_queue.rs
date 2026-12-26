//! Paced, retrying run over the files waiting for a media probe.
//!
//! The 115 API and the 115 CDN fail in different ways. The API pushing back is a risk signal and
//! ends the run at once. The CDN resetting connections is not: it hits any file at random and
//! passes, so those files move to the end of the run and get a new link minutes later, and a
//! streak of them pauses the run instead of ending it.

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use meridian_db::PendingProbeFile;
use tokio::time::Instant;

/// Errors in a row after which the run pauses (CDN) or stops (anything else).
pub const MAX_CONSECUTIVE_ERRORS: u32 = 5;

/// Pauses before each further round over the files the CDN turned down, and between tries while
/// it keeps turning everything down.
const CDN_PAUSES: [Duration; 3] = [
    Duration::from_mins(1),
    Duration::from_mins(2),
    Duration::from_mins(5),
];

/// Lets one file at a time read from 115, with a rest after each. One gate serves every run, so
/// a scheduled backfill and a post-ingest batch take turns instead of adding up.
#[derive(Debug)]
pub struct LinkGate {
    turn: tokio::sync::Mutex<()>,
    rest_until: Mutex<Option<Instant>>,
}

/// How often a waiting run looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(250);

impl LinkGate {
    pub const fn new() -> Self {
        Self {
            turn: tokio::sync::Mutex::const_new(()),
            rest_until: Mutex::new(None),
        }
    }

    /// Lets nothing through for `pause`.
    fn rest(&self, pause: Duration) {
        let until = Instant::now() + pause;
        let mut at = lock(&self.rest_until);
        *at = Some(at.map_or(until, |at| at.max(until)));
    }

    /// Waits for a turn, held until the guard is dropped; `None` once `stop` says so.
    async fn turn(&self, stop: impl Fn() -> bool) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        loop {
            if stop() {
                return None;
            }
            if let Ok(turn) = tokio::time::timeout(POLL, self.turn.lock()).await {
                let left = lock(&self.rest_until)
                    .map_or(Duration::ZERO, |at| at.duration_since(Instant::now()));
                if left.is_zero() {
                    return Some(turn);
                }
                drop(turn);
                tokio::time::sleep(left.min(POLL)).await;
            }
        }
    }
}

/// How one try at a file ended.
#[derive(Debug)]
pub enum Attempt {
    Probed,
    /// The file itself cannot be probed.
    Failed(String),
    /// The CDN turned the link down; worth another link later in this run.
    LinkFailed(String),
    /// Something else went wrong; left for the next run.
    Deferred(String),
    /// Nothing further may be tried in this run.
    Stop(String),
    /// Not tried.
    Skipped,
}

/// Progress snapshot emitted while a run goes on.
#[derive(Debug, Clone)]
pub struct ProbeBatchProgress {
    pub done: usize,
    pub total: usize,
    pub probed: usize,
    pub failed: usize,
    pub current: String,
}

/// What a run came to; files are named by label, each with its reason.
#[derive(Debug, Default)]
pub struct QueueReport {
    pub probed: usize,
    pub failed: Vec<(String, String)>,
    pub deferred: Vec<(String, String)>,
    pub stopped: Option<String>,
}

/// One run: how fast it may go, and how it tries files and reports.
pub struct ProbeQueue<'a, FCancel, FProg, FTry> {
    pub gate: &'a LinkGate,
    /// Rest between two files that read from 115.
    pub interval: Duration,
    pub is_cancelled: &'a FCancel,
    pub on_progress: &'a FProg,
    /// Tries one file; `true` asks for a new link instead of a cached one.
    pub attempt: &'a FTry,
}

/// Errors in a row, by kind.
#[derive(Default)]
struct Streaks {
    link: u32,
    other: u32,
}

impl<FCancel, FProg, ProgFut, FTry, TryFut> ProbeQueue<'_, FCancel, FProg, FTry>
where
    FCancel: Fn() -> bool + Send + Sync,
    FProg: Fn(ProbeBatchProgress) -> ProgFut + Send + Sync,
    ProgFut: Future<Output = ()> + Send,
    FTry: Fn(PendingProbeFile, bool) -> TryFut + Send + Sync,
    TryFut: Future<Output = Attempt> + Send,
{
    /// Tries every file, then the ones the CDN turned down again, up to three more times.
    pub async fn run(&self, files: Vec<PendingProbeFile>) -> QueueReport {
        let total = files.len();
        let mut report = QueueReport::default();
        let mut streaks = Streaks::default();
        self.progress(&report, total, "已选定本轮待探测文件".to_owned())
            .await;

        let mut waiting: Vec<(PendingProbeFile, Option<String>)> =
            files.into_iter().map(|file| (file, None)).collect();
        let mut pauses = CDN_PAUSES.iter();
        let mut fresh = false;
        loop {
            let mut again = Vec::new();
            for (file, earlier) in waiting {
                let attempt = self.try_file(&file, fresh, &mut report, total).await;
                if let Some(pause) = note(&attempt, &mut streaks, &mut report.stopped) {
                    self.gate.rest(pause);
                    let text = format!("115 CDN 连续断开连接，{} 分钟后继续", minutes(pause));
                    self.progress(&report, total, text).await;
                }
                match attempt {
                    Attempt::Probed => report.probed += 1,
                    Attempt::Failed(reason) => report.failed.push((file.display_label, reason)),
                    Attempt::Deferred(reason) => report.deferred.push((file.display_label, reason)),
                    Attempt::LinkFailed(reason) => again.push((file, Some(reason))),
                    Attempt::Stop(_) | Attempt::Skipped => {
                        if let Some(reason) = earlier {
                            report.deferred.push((file.display_label, reason));
                        }
                    }
                }
            }
            waiting = again;
            if waiting.is_empty() || report.stopped.is_some() || (self.is_cancelled)() {
                break;
            }
            let Some(pause) = pauses.next() else { break };
            fresh = true;
            self.gate.rest(*pause);
            let text = format!(
                "{} 个文件被 115 CDN 断开，{} 分钟后重试",
                waiting.len(),
                minutes(*pause)
            );
            self.progress(&report, total, text).await;
        }
        for (file, reason) in waiting {
            report
                .deferred
                .push((file.display_label, reason.unwrap_or_default()));
        }
        report
    }

    async fn progress(&self, report: &QueueReport, total: usize, current: String) {
        let failed = report.failed.len();
        (self.on_progress)(ProbeBatchProgress {
            done: report.probed + failed,
            total,
            probed: report.probed,
            failed,
            current,
        })
        .await;
    }

    async fn try_file(
        &self,
        file: &PendingProbeFile,
        fresh: bool,
        report: &mut QueueReport,
        total: usize,
    ) -> Attempt {
        let stop = || report.stopped.is_some() || (self.is_cancelled)();
        let turn = if file.needs_direct_link {
            let Some(turn) = self.gate.turn(stop).await else {
                return Attempt::Skipped;
            };
            Some(turn)
        } else if stop() {
            return Attempt::Skipped;
        } else {
            None
        };
        self.progress(report, total, format!("正在探测：{}", file.display_label))
            .await;
        let attempt = (self.attempt)(file.clone(), fresh).await;
        if turn.is_some() {
            self.gate.rest(self.interval);
        }
        attempt
    }
}

/// Updates the streaks, ending the run when one is too long; returns how long to leave the CDN
/// alone, if at all.
fn note(
    attempt: &Attempt,
    streaks: &mut Streaks,
    stopped: &mut Option<String>,
) -> Option<Duration> {
    match attempt {
        Attempt::Probed | Attempt::Failed(_) => *streaks = Streaks::default(),
        Attempt::LinkFailed(_) => {
            streaks.link += 1;
            let beyond = streaks.link.checked_sub(MAX_CONSECUTIVE_ERRORS)?;
            let pause = CDN_PAUSES.get(usize::try_from(beyond).unwrap_or(usize::MAX));
            if pause.is_none() {
                *stopped = Some("115 CDN 持续断开连接，已停止".to_owned());
            }
            return pause.copied();
        }
        Attempt::Deferred(_) => {
            streaks.other += 1;
            if streaks.other >= MAX_CONSECUTIVE_ERRORS {
                *stopped = Some(format!("连续 {MAX_CONSECUTIVE_ERRORS} 个文件出错，已停止"));
            }
        }
        Attempt::Stop(reason) => *stopped = Some(reason.clone()),
        Attempt::Skipped => {}
    }
    None
}

const fn minutes(pause: Duration) -> u64 {
    pause.as_secs() / 60
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    fn files(count: usize) -> Vec<PendingProbeFile> {
        (0..count)
            .map(|n| PendingProbeFile {
                id: Uuid::from_u128(n as u128),
                display_label: format!("{n}"),
                is_share: false,
                needs_share_link: false,
                needs_direct_link: true,
            })
            .collect()
    }

    /// Runs `files` against `outcome(file number, tries so far)`; returns the report and when
    /// each try happened, in seconds since the start, with whether it asked for a new link.
    async fn run(
        count: usize,
        outcome: impl Fn(usize, usize) -> Attempt + Send + Sync,
    ) -> (QueueReport, Vec<(usize, u64, bool)>) {
        let gate = LinkGate::new();
        let begun = Instant::now();
        let tries = Mutex::new(Vec::<(usize, u64, bool)>::new());
        let report = ProbeQueue {
            gate: &gate,
            interval: Duration::from_secs(1),
            is_cancelled: &|| false,
            on_progress: &|_| async {},
            attempt: &|file: PendingProbeFile, fresh| {
                let n: usize = file.display_label.parse().unwrap();
                let mut tries = lock(&tries);
                let before = tries.iter().filter(|(m, ..)| *m == n).count();
                tries.push((n, begun.elapsed().as_secs(), fresh));
                let result = outcome(n, before);
                async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    result
                }
            },
        }
        .run(files(count))
        .await;
        (report, tries.into_inner().unwrap())
    }

    fn reset() -> Attempt {
        Attempt::LinkFailed("reset".to_owned())
    }

    #[tokio::test(start_paused = true)]
    async fn files_the_cdn_turned_down_are_tried_again_after_a_pause() {
        // Every other file is reset on its first try, one of them on its second as well.
        let (report, tries) = run(20, |n, before| {
            if (n % 2 == 0 && before == 0) || (n == 4 && before == 1) {
                reset()
            } else {
                Attempt::Probed
            }
        })
        .await;
        assert_eq!(report.probed, 20);
        assert!(report.deferred.is_empty() && report.stopped.is_none());
        assert_eq!(tries.len(), 31, "only refused files cost another link");
        assert!(tries[..20].iter().all(|(_, _, fresh)| !fresh));
        assert!(tries[20..].iter().all(|(_, _, fresh)| *fresh));
        assert!(tries[20].1 >= tries[19].1 + 60);
        assert!(tries[30].1 >= tries[29].1 + 120);
    }

    #[tokio::test(start_paused = true)]
    async fn a_streak_of_resets_pauses_and_goes_on_once_the_cdn_answers() {
        // The first six tries fail whatever the file; everything works afterwards.
        let count = AtomicUsize::new(0);
        let (report, tries) = run(30, |_, _| {
            if count.fetch_add(1, Ordering::Relaxed) < 6 {
                reset()
            } else {
                Attempt::Probed
            }
        })
        .await;
        assert_eq!(report.probed, 30);
        assert!(report.stopped.is_none());
        assert!(tries[4].1 < 10 && tries[5].1 >= 60 && tries[6].1 >= 180);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cdn_that_never_answers_ends_the_run_after_a_few_links() {
        let (report, tries) = run(50, |_, _| reset()).await;
        assert_eq!(report.probed, 0);
        assert_eq!(
            report.stopped.as_deref(),
            Some("115 CDN 持续断开连接，已停止")
        );
        assert_eq!(tries.len(), 8);
        assert!(tries[7].1 >= 480);
        assert_eq!(report.deferred.len(), 8);
    }

    #[tokio::test(start_paused = true)]
    async fn risk_signals_stop_at_once_and_other_errors_after_five() {
        let (report, tries) = run(10, |n, _| match n {
            0 => reset(),
            1 => Attempt::Probed,
            _ => Attempt::Stop("风控".to_owned()),
        })
        .await;
        assert_eq!(tries.len(), 3);
        assert_eq!(report.stopped.as_deref(), Some("风控"));
        assert_eq!(report.deferred, [("0".to_owned(), "reset".to_owned())]);

        let (report, tries) = run(10, |_, _| Attempt::Deferred("接口".to_owned())).await;
        assert_eq!(tries.len(), 5);
        assert!(report.stopped.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn runs_side_by_side_take_turns() {
        let gate = LinkGate::new();
        let spans = Mutex::new(Vec::new());
        let queue = ProbeQueue {
            gate: &gate,
            interval: Duration::from_secs(5),
            is_cancelled: &|| false,
            on_progress: &|_| async {},
            attempt: &|_, _| async {
                let begun = Instant::now();
                tokio::time::sleep(Duration::from_secs(3)).await;
                lock(&spans).push((begun, Instant::now()));
                Attempt::Probed
            },
        };
        tokio::join!(queue.run(files(5)), queue.run(files(5)));
        let spans = spans.into_inner().unwrap();
        assert_eq!(spans.len(), 10);
        assert!(
            spans
                .windows(2)
                .all(|pair| pair[1].0 - pair[0].1 >= Duration::from_secs(5)),
            "a file starts only after the one before has ended and rested"
        );
    }
}
