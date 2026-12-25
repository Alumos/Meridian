//! One viewer's transcode: starts `ffmpeg` where the player reads, keeps it ahead (to the end of
//! the film for viewers at home), and moves it when the player seeks. Finished segments go into
//! the shared [`Cache`], so whatever was converted once is not converted again.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::args::{self, Burn, Hdr, Input, Pipeline, Run, Target, Video};
use super::cache::{self, Cache, Entry};
use super::detect::ffmpeg;
use super::playlist::{Plan, first_video_secs};

/// `ffmpeg` pauses once this many seconds are ready that the player has not asked for…
const AHEAD_PAUSE_SECS: f64 = 48.0;
/// …and goes on when fewer are left.
const AHEAD_RESUME_SECS: f64 = 24.0;
/// A run this far ahead of the player, who went back to segments that were there already, stops.
const FAR_AHEAD_SECS: f64 = 300.0;
/// A request this far past the newest segment waits for it; further away, `ffmpeg` moves there.
const WAIT_AHEAD_SECS: f64 = 12.0;
/// Segments kept behind the one the player read last when the cache has no room.
const KEEP_BEHIND: u32 = 3;
/// Without any request for this long, `ffmpeg` stops; the next request restarts it.
const IDLE_STOP: Duration = Duration::from_mins(1);
/// Viewers at home may pause for a while and still find the rest converted.
const PREFETCH_IDLE_STOP: Duration = Duration::from_mins(10);
/// Longest wait for one segment.
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(50);
const POLL: Duration = Duration::from_millis(100);
/// Restarts in a row without a single new segment before giving up.
const MAX_FAILURES: u8 = 3;
/// Real files may end slightly earlier than container metadata, never minutes early.
const END_TOLERANCE_SECS: f64 = 30.0;
/// Bounded wait for `ffmpeg`'s stderr reader task after the process exits.
const STDERR_FLUSH_TIMEOUT: Duration = Duration::from_millis(200);
/// Enough of a segment to find the first video frame.
const TIMESTAMP_WINDOW: u64 = 256 * 1024;
const LOG_LINES: usize = 12;
/// What VAAPI can decode, if the GPU does.
const GPU_CODECS: [&str; 8] = [
    "h264",
    "hevc",
    "av1",
    "vp8",
    "vp9",
    "mpeg2video",
    "vc1",
    "wmv3",
];

/// Where `ffmpeg` reads the source; signed anew for every run.
pub type Source = Arc<dyn Fn() -> Result<Input, String> + Send + Sync>;
/// Whether one more video may be re-encoded.
pub type HasRoom<'a> = &'a (dyn Fn() -> bool + Sync);

/// Everything that stays the same for the life of a session.
pub struct Job {
    pub id: Uuid,
    pub user_id: Uuid,
    pub media_file_id: Uuid,
    pub title: String,
    pub video: Video,
    pub target: Target,
    pub plan: Plan,
    pub audio: Option<usize>,
    /// Subtitle drawn into the picture.
    pub burn: Option<Burn>,
    /// Ways to convert, best first.
    pub pipelines: Vec<Pipeline>,
    pub start_segment: u32,
    /// The source file in cache folder names: changes when the file does.
    pub file_key: String,
    pub source: Source,
    /// The viewer is at home or agreed to use the home's upload.
    pub confirmed: bool,
    /// The viewer is at home: converting goes on to the end of the film.
    pub local: bool,
}

impl Job {
    /// Cache folder of `pipeline`'s segments; they are shared only when all that shapes them agrees.
    fn cache_key(&self, pipeline: &Pipeline) -> String {
        let audio = self.audio.map_or_else(|| "x".to_owned(), |a| a.to_string());
        let burn = self
            .burn
            .map_or_else(String::new, |burn| format!("-s{}", burn.position));
        let base = format!(
            "{}-{}-{}-a{audio}{burn}",
            cache::VERSION,
            self.file_key,
            pipeline.name()
        );
        if *pipeline == Pipeline::Copy {
            return base;
        }
        let t = &self.target;
        format!(
            "{base}-{}x{}-{}k-{}",
            t.width,
            t.height,
            t.kbps,
            t.fps.unwrap_or(0)
        )
    }
}

/// Who does what in a running conversion.
#[derive(Debug, Serialize)]
pub struct Activity {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub decode: Unit,
    /// Mapping HDR to SDR; absent for SDR films.
    pub tone: Option<Unit>,
    pub encode: Unit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    Gpu,
    Cpu,
}

/// Why a segment cannot be delivered.
#[derive(Debug, PartialEq, Eq)]
pub enum SegmentError {
    /// Past the real end of the film.
    End,
    /// `ffmpeg` cannot convert this file.
    Failed(String),
    /// Nothing came in time.
    Timeout,
    /// The machine already converts as many videos as allowed.
    Busy,
}

pub struct Session {
    pub job: Job,
    pub created: Instant,
    cache: Arc<Cache>,
    root: PathBuf,
    /// A run re-encodes video right now.
    encoding: AtomicBool,
    /// The viewer is at home and the cache has room: convert to the end.
    prefetch: AtomicBool,
    runs: AtomicU32,
    state: Mutex<State>,
    log: Arc<StdMutex<VecDeque<String>>>,
}

struct State {
    pass: Option<Pass>,
    /// Index into [`Job::pipelines`].
    pipeline: usize,
    /// Where the segments of the current pipeline go.
    entry: Arc<Entry>,
    last_read: u32,
    touched: Instant,
    failures: u8,
    closed: bool,
}

/// One `ffmpeg` run.
struct Pass {
    child: Child,
    /// Prefix of the files only this run writes.
    tag: String,
    /// The segment it finishes next.
    next: u32,
    /// It has finished a segment.
    produced: bool,
    /// Last segment this run actually added to the cache (removed on premature EOF).
    last_added: Option<u32>,
    paused: bool,
    stderr_done: Option<tokio::task::JoinHandle<()>>,
}

impl Session {
    /// A session keeping its segments in `cache`, in folders under `root`.
    #[must_use]
    pub fn new(job: Job, cache: Arc<Cache>, root: PathBuf) -> Self {
        let start = job.start_segment;
        let entry = cache.entry(&root, &job.cache_key(&job.pipelines[0]));
        Self {
            prefetch: AtomicBool::new(job.local),
            job,
            created: Instant::now(),
            cache,
            root,
            encoding: AtomicBool::new(false),
            runs: AtomicU32::new(0),
            state: Mutex::new(State {
                pass: None,
                pipeline: 0,
                entry,
                last_read: start,
                touched: Instant::now(),
                failures: 0,
                closed: false,
            }),
            log: Arc::default(),
        }
    }

    /// Whether `ffmpeg` re-encodes video for this session, be it paused.
    pub fn is_encoding(&self) -> bool {
        self.encoding.load(Ordering::Relaxed)
    }

    /// The conversion in use.
    pub async fn pipeline(&self) -> Pipeline {
        let state = self.state.lock().await;
        self.job.pipelines[state.pipeline].clone()
    }

    pub async fn activity(&self) -> Activity {
        let (decode, tone, encode) = match self.pipeline().await {
            Pipeline::Gpu { gpu_tone, .. } => (
                if !GPU_CODECS.contains(&self.job.video.codec.as_str())
                    || decodes_on_cpu(&self.last_log())
                {
                    Unit::Cpu
                } else {
                    Unit::Gpu
                },
                if gpu_tone { Unit::Gpu } else { Unit::Cpu },
                Unit::Gpu,
            ),
            _ => (Unit::Cpu, Unit::Cpu, Unit::Cpu),
        };
        Activity {
            title: self.job.title.clone(),
            width: self.job.target.width,
            height: self.job.target.height,
            decode,
            tone: (self.job.video.hdr != Hdr::Sdr).then_some(tone),
            encode,
        }
    }

    /// Starts converting where the player will ask first, before it does.
    pub async fn kick(&self, has_room: HasRoom<'_>) {
        let mut state = self.state.lock().await;
        let start = self.job.start_segment;
        if state.pass.is_none() && !state.entry.has(start) {
            let _ = self.start(&mut state, start, has_room).await;
        }
    }

    /// Returns the finished segment `index`, (re)starting `ffmpeg` when it is not on the way there.
    pub async fn segment(
        &self,
        index: u32,
        has_room: HasRoom<'_>,
    ) -> Result<PathBuf, SegmentError> {
        let deadline = Instant::now() + SEGMENT_TIMEOUT;
        loop {
            {
                let mut state = self.state.lock().await;
                state.touched = Instant::now();
                if state.closed || index >= self.job.plan.count {
                    return Err(SegmentError::End);
                }
                self.refresh(&mut state).await;
                let entry = Arc::clone(&state.entry);
                if entry.has(index) {
                    entry.touch();
                    state.last_read = index;
                    if self.job.pipelines[state.pipeline] == Pipeline::Copy {
                        note_start(&entry, index).await;
                    }
                    self.pace(&mut state).await;
                    return Ok(entry.path(index));
                }
                if entry.end().is_some_and(|end| index >= end) {
                    return Err(SegmentError::End);
                }
                if state.failures >= MAX_FAILURES {
                    return Err(SegmentError::Failed(self.last_log()));
                }
                if !self.is_on_the_way(&state, index) {
                    self.start(&mut state, index, has_room).await?;
                }
                state.last_read = index;
                self.pace(&mut state).await;
            }
            if Instant::now() >= deadline {
                return Err(SegmentError::Timeout);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Where the copied video really starts in the first segment; known once that one is ready.
    pub async fn anchor(&self, has_room: HasRoom<'_>) -> Result<Option<(u32, f64)>, SegmentError> {
        let start = self.job.start_segment;
        if start == 0 || self.pipeline().await != Pipeline::Copy {
            return Ok(None);
        }
        if self.entry().await.start(start).is_none() {
            self.segment(start, has_room).await?;
        }
        Ok(self.entry().await.start(start).map(|secs| (start, secs)))
    }

    /// Housekeeping: keeps converting ahead of the player, pauses and stops `ffmpeg`, and makes room
    /// when the cache is full.
    pub async fn tick(&self, has_room: HasRoom<'_>, cache_full: bool) {
        let prefetch = self.job.local && !cache_full;
        self.prefetch.store(prefetch, Ordering::Relaxed);
        let mut state = self.state.lock().await;
        if state.closed {
            return;
        }
        self.refresh(&mut state).await;
        let limit = if prefetch {
            PREFETCH_IDLE_STOP
        } else {
            IDLE_STOP
        };
        if state.touched.elapsed() >= limit {
            if state.pass.is_some() {
                self.stop(&mut state).await;
                tracing::info!(title = %self.job.title, "transcode idle, stopped until the player asks again");
            }
        } else if state.pass.is_none() && state.failures < MAX_FAILURES {
            // On past the segments that were there already.
            let horizon = if prefetch {
                self.job.plan.count
            } else {
                state
                    .last_read
                    .saturating_add(self.segments_in(AHEAD_RESUME_SECS))
            };
            if let Some(index) = state.entry.first_missing(state.last_read, horizon)
                && let Err(SegmentError::Failed(_)) = self.start(&mut state, index, has_room).await
            {
                state.failures += 1;
            }
        }
        self.pace(&mut state).await;
        if cache_full {
            let entry = Arc::clone(&state.entry);
            let keep = state.last_read.saturating_sub(KEEP_BEHIND);
            drop(state);
            self.cache.trim(&entry, keep).await;
        }
    }

    /// Ends the session; its segments stay in the cache.
    pub async fn close(&self) {
        let mut state = self.state.lock().await;
        state.closed = true;
        self.stop(&mut state).await;
    }

    async fn entry(&self) -> Arc<Entry> {
        Arc::clone(&self.state.lock().await.entry)
    }

    fn segment_secs(&self) -> f64 {
        self.job.plan.segment
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // A few segments.
    fn segments_in(&self, secs: f64) -> u32 {
        (secs / self.segment_secs()).ceil() as u32
    }

    /// Moves newly finished segments into the cache and looks whether `ffmpeg` ended.
    async fn refresh(&self, state: &mut State) {
        let Some(pass) = state.pass.as_mut() else {
            return;
        };
        // Look at the process first: segments written just before it ended still count.
        let exit = pass.child.try_wait().ok().flatten();
        let entry = Arc::clone(&state.entry);
        let copies = self.job.pipelines[state.pipeline] == Pipeline::Copy;
        loop {
            let made = entry.dir.join(format!("{}{}.ts", pass.tag, pass.next));
            let Ok(meta) = tokio::fs::metadata(&made).await else {
                break;
            };
            let index = pass.next;
            pass.next += 1;
            if !pass.produced {
                let log = self.last_log();
                if !log.is_empty() {
                    tracing::warn!(title = %self.job.title, %log, "transcoding works, with complaints");
                }
            }
            pass.produced = true;
            state.failures = 0;
            if entry.has(index) {
                // Another viewer's run was there first.
                let _ = tokio::fs::remove_file(&made).await;
            } else if tokio::fs::rename(&made, entry.path(index)).await.is_ok() {
                if entry.add(index, meta.len()) {
                    pass.last_added = Some(index);
                }
                if copies {
                    note_start(&entry, index).await;
                }
            }
        }
        let Some(status) = exit else {
            // Caught up with segments that were there already: no use making them again.
            if entry.has(pass.next) {
                self.stop(state).await;
            }
            return;
        };
        if let Some(handle) = pass.stderr_done.take() {
            let _ = tokio::time::timeout(STDERR_FLUSH_TIMEOUT, handle).await;
        }
        let produced = pass.produced;
        let next = pass.next;
        let last_added = pass.last_added;
        let log = self.last_log();
        let name = self.job.pipelines[state.pipeline].name();
        self.stop(state).await;
        if status.success() {
            let near_end = next >= self.job.plan.count
                || self.job.plan.start_of(next) + END_TOLERANCE_SECS >= self.job.plan.duration;
            let premature = input_failed(&log) || !near_end;
            if !premature {
                entry.set_end(next);
                return;
            }
            if let Some(bad) = last_added {
                entry.remove(bad);
                let _ = tokio::fs::remove_file(entry.path(bad)).await;
            }
            tracing::warn!(
                title = %self.job.title,
                pipeline = name,
                next,
                planned = self.job.plan.count,
                %log,
                "transcode run ended prematurely"
            );
            state.failures += 1;
            return;
        }
        tracing::warn!(title = %self.job.title, pipeline = name, produced, %log, "transcode run failed");
        // Another way to convert does not help when only the source could not be read.
        if !produced
            && (!input_failed(&log) || pipeline_failed(&log))
            && state.pipeline + 1 < self.job.pipelines.len()
        {
            state.pipeline += 1;
            let key = self.job.cache_key(&self.job.pipelines[state.pipeline]);
            state.entry = self.cache.entry(&self.root, &key);
        } else {
            state.failures += 1;
        }
    }

    fn is_on_the_way(&self, state: &State, index: u32) -> bool {
        state.pass.as_ref().is_some_and(|pass| {
            index >= pass.next
                && f64::from(index - pass.next) * self.segment_secs() <= WAIT_AHEAD_SECS
                // The run stops at segments that are there already.
                && !state.entry.any_in(pass.next, index)
        })
    }

    async fn start(
        &self,
        state: &mut State,
        index: u32,
        has_room: HasRoom<'_>,
    ) -> Result<(), SegmentError> {
        let encodes = self.job.pipelines[state.pipeline] != Pipeline::Copy;
        if encodes && !self.is_encoding() && !has_room() {
            return Err(SegmentError::Busy);
        }
        self.stop(state).await;
        let source = (self.job.source)().map_err(SegmentError::Failed)?;
        let entry = Arc::clone(&state.entry);
        tokio::fs::create_dir_all(&entry.dir)
            .await
            .map_err(|err| SegmentError::Failed(format!("无法写入转码缓存目录：{err}")))?;
        let tag = format!(
            "{}-{}-",
            self.job.id.simple(),
            self.runs.fetch_add(1, Ordering::Relaxed)
        );
        let pipeline = &self.job.pipelines[state.pipeline];
        let start_secs = self.expected_start(&entry, index);
        let args = args::build(&Run {
            input: &source,
            video: &self.job.video,
            target: &self.job.target,
            pipeline,
            audio: self.job.audio,
            burn: self.job.burn,
            first_segment: index,
            start_secs,
            segment_secs: self.segment_secs(),
            dir: &entry.dir.to_string_lossy(),
            tag: &tag,
        });
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        // Playback of other things comes first; `nice` then becomes `ffmpeg` itself.
        let mut child = ffmpeg(&["nice", "-n", "5"])
            .args(args)
            // The loopback address must not go through a proxy set for the container.
            .env("no_proxy", "127.0.0.1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| SegmentError::Failed(format!("无法启动 ffmpeg：{err}")))?;
        let stderr_done = child.stderr.take().map(|stderr| {
            let log = Arc::clone(&self.log);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
                    if log.len() == LOG_LINES {
                        log.pop_front();
                    }
                    log.push_back(redact(&line));
                }
            })
        });
        tracing::info!(
            title = %self.job.title,
            pipeline = pipeline.name(),
            width = self.job.target.width,
            height = self.job.target.height,
            kbps = self.job.target.kbps,
            burns_subtitle = self.job.burn.is_some(),
            segment = index,
            to_the_end = self.prefetch.load(Ordering::Relaxed),
            "transcode run started"
        );
        state.pass = Some(Pass {
            child,
            tag,
            next: index,
            produced: false,
            last_added: None,
            paused: false,
            stderr_done,
        });
        self.encoding.store(encodes, Ordering::Relaxed);
        Ok(())
    }

    /// Ends the current run and removes what it left unfinished.
    async fn stop(&self, state: &mut State) {
        if let Some(mut pass) = state.pass.take() {
            let _ = pass.child.kill().await;
            remove_run_files(&state.entry.dir, &pass.tag).await;
        }
        self.encoding.store(false, Ordering::Relaxed);
    }

    /// Source position of segment `index`. Copied segments end at key frames and can drift away
    /// from the plan; the player moves the following ones by as much, so do the same here.
    fn expected_start(&self, entry: &Entry, index: u32) -> f64 {
        let planned = self.job.plan.start_of(index);
        let drift = entry
            .start_before(index)
            .map_or(0.0, |(at, secs)| secs - self.job.plan.start_of(at));
        (planned + drift.max(0.0)).min((self.job.plan.duration - 1.0).max(0.0))
    }

    /// Lets `ffmpeg` work only as far ahead as playback needs, unless it may go to the end.
    async fn pace(&self, state: &mut State) {
        let prefetch = self.prefetch.load(Ordering::Relaxed);
        let segment = self.segment_secs();
        let Some(pass) = state.pass.as_mut() else {
            return;
        };
        let ahead = f64::from(pass.next.saturating_sub(state.last_read)) * segment;
        if !prefetch && ahead > FAR_AHEAD_SECS {
            self.stop(state).await;
            return;
        }
        let pause = !prefetch
            && if pass.paused {
                ahead > AHEAD_RESUME_SECS
            } else {
                ahead >= AHEAD_PAUSE_SECS
            };
        if pause == pass.paused {
            return;
        }
        let signal = if pause {
            rustix::process::Signal::STOP
        } else {
            rustix::process::Signal::CONT
        };
        let pid = pass
            .child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        if let Some(pid) = pid
            && rustix::process::kill_process(pid, signal).is_ok()
        {
            pass.paused = pause;
        }
    }

    fn last_log(&self) -> String {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let text = log.iter().map(String::as_str).collect::<Vec<_>>();
        text.join(" | ")
    }
}

/// Reads where a copied segment really starts, once.
async fn note_start(entry: &Entry, index: u32) {
    if entry.start(index).is_some() {
        return;
    }
    let Ok(file) = tokio::fs::File::open(entry.path(index)).await else {
        return;
    };
    let mut head = Vec::new();
    if file
        .take(TIMESTAMP_WINDOW)
        .read_to_end(&mut head)
        .await
        .is_ok()
        && let Some(secs) = first_video_secs(&head)
    {
        entry.set_start(index, secs.max(0.0));
    }
}

/// Removes the files of one run: unfinished segments and its own playlist.
async fn remove_run_files(dir: &Path, tag: &str) {
    let Ok(mut files) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(file)) = files.next_entry().await {
        if file
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(tag))
        {
            let _ = tokio::fs::remove_file(file.path()).await;
        }
    }
}

/// `ffmpeg` falls back to the CPU by itself when the GPU cannot decode a video.
fn decodes_on_cpu(log: &str) -> bool {
    log.contains("Failed setup for format vaapi")
}

/// The run broke before there was anything to convert, or the input ended early.
fn input_failed(log: &str) -> bool {
    [
        "Error opening input",
        "HTTP error",
        "Server returned",
        "Connection ",
        "File ended prematurely",
        "Input/output error",
        "Operation timed out",
        "Broken pipe",
        "End of file",
    ]
    .iter()
    .any(|sign| log.contains(sign))
}

/// The GPU filter chain or encoder itself could not be initialized.
fn pipeline_failed(log: &str) -> bool {
    [
        "Error initializing filters",
        "Failed to configure output pad",
        "Invalid output format",
        "No usable encoding entrypoint",
        "Cannot load ",
    ]
    .iter()
    .any(|sign| log.contains(sign))
}

/// Hides signed play addresses and 115 links.
fn redact(line: &str) -> String {
    line.split(' ')
        .map(|word| if word.contains("://") { "<url>" } else { word })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcode::args::Limits;

    /// Writes segments the way `ffmpeg`'s HLS muxer does, quickly, up to segment 30.
    /// For `premature.mkv`, the first run writes one segment, logs a premature EOF, and exits 0.
    const FAKE_FFMPEG: &str = r#"#!/bin/sh
input=""
while [ $# -gt 0 ]; do
  case "$1" in
    -i) input=$2; shift ;;
    -start_number) n=$2; shift ;;
    -hls_segment_filename) pattern=$2; shift ;;
  esac
  shift
done
dir=$(dirname "$pattern")
case "$input" in
  *premature.mkv)
    if [ ! -f "$dir/seen" ]; then
      touch "$dir/seen"
      file=$(printf "$pattern" "$n")
      echo truncated > "$file.tmp" && mv "$file.tmp" "$file"
      echo "[in#0/matroska,webm @ 0x1] File ended prematurely" >&2
      exit 0
    fi
    ;;
esac
while [ "$n" -lt 30 ]; do
  file=$(printf "$pattern" "$n")
  echo segment > "$file.tmp" && mv "$file.tmp" "$file"
  n=$((n + 1))
  sleep 0.01
done
"#;

    fn fake_ffmpeg() {
        super::super::detect::TEST_BIN.get_or_init(|| {
            use std::os::unix::fs::PermissionsExt as _;
            let path = std::env::temp_dir()
                .join(format!("meridian-fake-ffmpeg-{}.sh", std::process::id()));
            std::fs::write(&path, FAKE_FFMPEG).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.display().to_string()
        });
    }

    fn job(local: bool, start_segment: u32) -> Job {
        let video = Video::sample(1920, 1080, Hdr::Sdr);
        Job {
            id: Uuid::now_v7(),
            user_id: Uuid::nil(),
            media_file_id: Uuid::nil(),
            title: "test".into(),
            target: Target::new(&video, Limits::default(), 1080, None),
            video,
            plan: Plan::new(120.0, 4.0),
            audio: None,
            burn: None,
            pipelines: vec![Pipeline::Software],
            start_segment,
            file_key: "film-1".into(),
            source: Arc::new(|| Ok(Input::Local("/dev/null".into()))),
            confirmed: true,
            local,
        }
    }

    fn scratch() -> PathBuf {
        std::env::temp_dir().join(format!("meridian-session-{}", Uuid::now_v7().simple()))
    }

    #[tokio::test]
    async fn converts_to_the_end_at_home_and_shares_the_result() {
        fake_ffmpeg();
        let (root, cache, has_room) = (scratch(), Arc::new(Cache::default()), || true);
        let home = Session::new(job(true, 0), Arc::clone(&cache), root.clone());
        home.kick(&has_room).await;
        assert!(home.segment(0, &has_room).await.is_ok());
        let count = home.job.plan.count;
        for _ in 0..500 {
            home.tick(&has_room, false).await;
            if home.entry().await.end() == Some(count) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let entry = home.entry().await;
        assert_eq!(entry.end(), Some(count));
        assert_eq!(entry.first_missing(0, count), None);
        assert!(!home.is_encoding());
        home.close().await;
        // Only finished segments are left.
        let files = std::fs::read_dir(&entry.dir).unwrap().count();
        assert_eq!(files, count as usize);

        // Another viewer at the same quality gets them without converting anything.
        let away = Session::new(job(false, 10), Arc::clone(&cache), root.clone());
        assert!(away.segment(25, &has_room).await.is_ok());
        assert!(away.state.lock().await.pass.is_none());
        away.close().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn stops_at_segments_that_are_there_and_goes_on_after_them() {
        fake_ffmpeg();
        let (root, cache, has_room) = (scratch(), Arc::new(Cache::default()), || true);
        let away = Session::new(job(false, 0), Arc::clone(&cache), root.clone());
        let entry = away.entry().await;
        std::fs::create_dir_all(&entry.dir).unwrap();
        for index in [3, 4] {
            std::fs::write(entry.path(index), "old").unwrap();
            entry.add(index, 3);
        }
        assert!(away.segment(2, &has_room).await.is_ok());
        for _ in 0..100 {
            away.tick(&has_room, false).await;
            if entry.has(5) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The cached ones were kept, and converting went on after them.
        assert_eq!(std::fs::read_to_string(entry.path(3)).unwrap(), "old");
        assert!(away.segment(7, &has_room).await.is_ok());
        assert_eq!(entry.first_missing(2, 8), None);
        away.close().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn premature_zero_exit_does_not_mark_end_or_poison_cache() {
        fake_ffmpeg();
        let (root, cache, has_room) = (scratch(), Arc::new(Cache::default()), || true);
        let mut premature_job = job(false, 10);
        premature_job.source = Arc::new(|| Ok(Input::Local("/tmp/premature.mkv".into())));
        let session = Session::new(premature_job, Arc::clone(&cache), root.clone());
        let entry = session.entry().await;
        // Wait until the first run exits 0 prematurely; refresh must discard segment 10 and avoid set_end(11).
        session.kick(&has_room).await;
        for _ in 0..100 {
            let mut state = session.state.lock().await;
            session.refresh(&mut state).await;
            if state.pass.is_none() {
                assert_eq!(state.failures, 1);
                break;
            }
            drop(state);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(entry.dir.join("seen").exists());
        assert_eq!(entry.end(), None);
        assert!(!entry.has(10));
        assert!(!entry.path(10).exists());
        let seg10 = session.segment(10, &has_room).await.unwrap();
        assert_eq!(std::fs::read_to_string(seg10).unwrap().trim(), "segment");
        assert!(session.segment(25, &has_room).await.is_ok());
        session.close().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn keeps_burned_segments_apart() {
        let mut film = job(false, 0);
        let plain = film.cache_key(&Pipeline::Software);
        let mut burned = |position| {
            film.burn = Some(Burn {
                position,
                canvas: None,
            });
            film.cache_key(&Pipeline::Software)
        };
        let (first, second) = (burned(0), burned(1));
        assert!(plain != first && first != second);
        // Segments from before subtitles could be burned stay valid.
        assert!(plain.contains("-software-ax-1920x1080-"));
    }

    #[test]
    fn tells_a_broken_source_from_a_broken_pipeline() {
        assert!(input_failed(
            "[in#0 @ 0x1] Error opening input: Server returned 403 Forbidden (access denied)"
        ));
        let premature = "[in#0/matroska,webm @ 0x1] File ended prematurely at pos. 8486 (0x2126)";
        assert!(input_failed(premature) && !pipeline_failed(premature));
        let combined = "File ended prematurely | [hwdownload @ 0x1] Invalid output format yuv420p10le for hwframe download. | [vf#0:0] Error initializing filters!";
        assert!(input_failed(combined) && pipeline_failed(combined));
        let tone = "[Parsed_tonemap_vaapi_3 @ 0x1] No mastering display data from input";
        assert!(!input_failed(tone) && !pipeline_failed(tone) && !decodes_on_cpu(tone));
        assert!(decodes_on_cpu(
            "[hevc @ 0x1] Failed setup for format vaapi: hwaccel initialisation returned error."
        ));
    }

    #[test]
    fn logs_carry_no_addresses() {
        let line = "[http @ 0x1] HTTP error 403 'http://127.0.0.1:8080/play/pt1.x.y/a b.mkv' x";
        assert_eq!(redact(line), "[http @ 0x1] HTTP error 403 <url> b.mkv' x");
    }
}
