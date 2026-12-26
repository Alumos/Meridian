//! Reads embedded Matroska text subtitle tracks without downloading the video: the head,
//! `Tracks` and `Cues` elements first, then one small byte range per indexed cue, one at a
//! time over a single direct link (or from disk for local files). Only one video is read at a
//! time, whatever asks for it.
//!
//! AI subtitle fill takes the whole track it picks; Web Cinema asks for the track the viewer
//! chose and is shown what has been read so far, starting where they are watching.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::{StatusCode, header};
use meridian_db::{PlayableFileInfo, parse_share_node_file_id};
use meridian_media::mkv_text::{self, BlockRead, CueRef, Frame, Layout, TextTrack};
use meridian_media::subtitle_fill::{EmbeddedView, pick_embedded};
use p115_client::DirectUrl;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::sync::{Mutex, RwLock, Semaphore, watch};
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::state::AppState;

const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest single element (`Tracks`, `Cues`) or block read.
const MAX_READ: u64 = 16 * 1024 * 1024;
/// Blocks that may be missing at their cues before the track counts as unreadable (1 in 50).
const MISSING_RATIO: usize = 50;
/// How long a Web Cinema request waits for the track before taking what has been read.
const WAIT: Duration = Duration::from_secs(4);

/// Links are asked for with a browser `User-Agent` and read without cookies, which 115
/// accepts for saved and shared files alike. 115 binds a link to its `User-Agent` and resets
/// one of two readers of a link, so this is not the one Meridian's transcoder reads with.
const READ_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

static READS: Semaphore = Semaphore::const_new(1);

/// An embedded track read in full.
pub struct EmbeddedTrack {
    /// The whole track as an SRT or ASS document.
    pub text: String,
    /// `srt` or `ass`.
    pub format: &'static str,
    /// Language from the track's tag (`en`, `ja`, `zh-Hant`, `und`, …).
    pub language: String,
}

/// Whether the embedded text tracks of `file` can be read here: Matroska, on disk or in 115.
#[must_use]
pub fn readable(file: &PlayableFileInfo, file_name: &str) -> bool {
    let matroska = Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ["mkv", "mk3d", "webm"].contains(&ext.to_ascii_lowercase().as_str()));
    matroska && (is_local(file) || crate::cloud_drive::drive_file(file).is_none())
}

fn is_local(file: &PlayableFileInfo) -> bool {
    file.storage_account_id.is_none() && !file.local_or_strm_path.starts_with("115://")
}

/// Which text track to read.
#[derive(Debug, Clone, Copy)]
enum Want {
    /// The one [`pick_embedded`] chooses to translate.
    Translatable,
    /// The track at this place among all tracks (its `ffprobe` stream index).
    At(usize),
}

/// A text track found in the file, with what is needed to read its blocks.
struct Opened<'a> {
    reader: RangeReader<'a>,
    layout: Layout,
    track: TextTrack,
    scale: u64,
    cues: Vec<CueRef>,
    language: String,
}

impl Opened<'_> {
    async fn block(&self, cue: &CueRef) -> Result<Option<Frame>, String> {
        self.reader
            .block(&self.layout, cue, self.track.number)
            .await
    }
}

async fn open<'a>(
    state: &'a AppState,
    file: &'a PlayableFileInfo,
    want: Want,
) -> Result<Opened<'a>, String> {
    let reader = RangeReader::open(state, file).await?;
    let head = reader.read(0, mkv_text::HEAD_BYTES).await?;
    let layout = mkv_text::parse_layout(&head).map_err(|err| err.to_string())?;
    let tracks_at = layout
        .tracks
        .ok_or(mkv_text::MkvError::NoTracks.to_string())?;
    let mut tracks = mkv_text::text_tracks(&reader.element(&head, tracks_at).await?);
    let scale = match layout.info {
        Some(at) => mkv_text::timestamp_scale(&reader.element(&head, at).await?),
        None => 1_000_000,
    };
    let (idx, language) = match want {
        Want::Translatable => {
            let views: Vec<EmbeddedView<'_>> = tracks
                .iter()
                .map(|t| EmbeddedView {
                    language: t.language.as_deref(),
                    title: t.name.as_deref(),
                    text: true,
                    forced: t.forced,
                })
                .collect();
            pick_embedded(&views).ok_or("没有可翻译的内封文本字幕")?
        }
        Want::At(position) => {
            let idx = tracks
                .iter()
                .position(|t| t.position == position)
                .ok_or("找不到这条内封字幕")?;
            let language = tracks[idx].language.clone();
            (idx, language.unwrap_or_else(|| "und".to_owned()))
        }
    };
    let track = tracks.swap_remove(idx);
    let cues_at = layout.cues.ok_or(mkv_text::MkvError::NoCues.to_string())?;
    let cues = mkv_text::cues_for(&reader.element(&head, cues_at).await?, track.number);
    if cues.is_empty() {
        return Err(mkv_text::MkvError::NoCues.to_string());
    }
    Ok(Opened {
        reader,
        layout,
        track,
        scale,
        cues,
        language,
    })
}

/// Reads the embedded text track [`pick_embedded`] chooses.
///
/// # Errors
/// User-facing text when the video is not Matroska, has no translatable text track, or
/// cannot be read.
pub async fn extract(state: &AppState, file: &PlayableFileInfo) -> Result<EmbeddedTrack, String> {
    let _slot = READS
        .acquire()
        .await
        .map_err(|_| "读取队列已关闭".to_owned())?;
    let started = Instant::now();
    let opened = open(state, file, Want::Translatable).await?;
    let mut frames: Vec<Option<Frame>> = Vec::with_capacity(opened.cues.len());
    // One read at a time on the link, as players and probing do: 115 refuses parallel
    // range reads of one link (403 or a dropped connection).
    for cue in &opened.cues {
        frames.push(opened.block(cue).await?);
    }
    let missing = frames.iter().filter(|f| f.is_none()).count();
    opened.log(file, missing, started);
    if missing * MISSING_RATIO > opened.cues.len() {
        return Err("内封字幕有太多句读取不到".to_owned());
    }
    Ok(EmbeddedTrack {
        text: render(&opened.track, opened.scale, &opened.cues, &frames),
        format: opened.track.format(),
        language: opened.language,
    })
}

impl Opened<'_> {
    fn log(&self, file: &PlayableFileInfo, missing: usize, started: Instant) {
        tracing::info!(
            file_id = %file.media_file_id,
            track = self.track.number,
            cues = self.cues.len(),
            missing,
            requests = self.reader.requests.load(Ordering::Relaxed),
            elapsed_ms = started.elapsed().as_millis(),
            "embedded subtitle track read"
        );
    }
}

/// The track as an SRT or ASS document, leaving out the cues not read (yet).
fn render(track: &TextTrack, scale: u64, cues: &[CueRef], frames: &[Option<Frame>]) -> String {
    let mut text = track.header.clone();
    let mut number = 0;
    for (i, (cue, frame)) in cues.iter().zip(frames).enumerate() {
        let Some(frame) = frame else { continue };
        let Some(line) = track.decode(&frame.data) else {
            continue;
        };
        let start = mkv_text::ticks_ms(cue.time, scale);
        let end = match frame.duration.or(cue.duration) {
            Some(d) => start + mkv_text::ticks_ms(d, scale),
            None => cues
                .get(i + 1)
                .map(|next| mkv_text::ticks_ms(next.time, scale))
                .filter(|next| *next > start)
                .map_or(start + 3000, |next| next.min(start + 10_000)),
        };
        if let Some(rendered) = track.render_cue(number + 1, start, end, &line) {
            text.push_str(&rendered);
            number += 1;
        }
    }
    text
}

/// An embedded track as a Web Cinema viewer gets it.
pub struct Shown {
    /// SRT or ASS text of the cues read so far.
    pub text: String,
    /// `srt` or `ass`.
    pub format: &'static str,
    /// More cues are still being read; ask again later.
    pub pending: bool,
}

/// What a track read for Web Cinema has got so far.
#[derive(Default)]
struct Progress {
    found: Option<(TextTrack, u64, Vec<CueRef>)>,
    frames: Vec<Option<Frame>>,
    failed: Option<String>,
}

/// The track being read of one file; a viewer choosing another track of it ends this one.
struct Job {
    position: usize,
    progress: Arc<StdMutex<Progress>>,
    finished: watch::Receiver<bool>,
    abort: AbortHandle,
}

static JOBS: LazyLock<StdMutex<HashMap<Uuid, Job>>> = LazyLock::new(StdMutex::default);

/// The embedded track at `position` (its stream index) for Web Cinema: from the cache, or what
/// has been read of it so far. Reading starts at the cue playing at `at_ms` and goes on after
/// the request ends; the whole track is cached.
///
/// # Errors
/// User-facing text when the track cannot be read at all.
pub async fn show(
    state: &AppState,
    file: &PlayableFileInfo,
    position: usize,
    at_ms: u64,
) -> Result<Shown, String> {
    let cache = cache_path(state, file, position).await;
    if let Some(cache) = &cache
        && let Some(shown) = cached(cache).await
    {
        return Ok(shown);
    }
    let (progress, mut finished) = {
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        let id = file.media_file_id;
        if let Some(job) = jobs.get(&id).filter(|job| job.position == position) {
            (Arc::clone(&job.progress), job.finished.clone())
        } else {
            if let Some(old) = jobs.remove(&id) {
                old.abort.abort();
            }
            let job = spawn_job(state.clone(), file.clone(), position, at_ms, cache);
            let out = (Arc::clone(&job.progress), job.finished.clone());
            jobs.insert(id, job);
            out
        }
    };
    let _ = tokio::time::timeout(WAIT, finished.wait_for(|done| *done)).await;
    let done = *finished.borrow();
    let progress = progress.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((track, scale, cues)) = &progress.found else {
        return match &progress.failed {
            Some(reason) => Err(reason.clone()),
            None => Ok(Shown {
                text: String::new(),
                format: "srt",
                pending: true,
            }),
        };
    };
    Ok(Shown {
        text: render(track, *scale, cues, &progress.frames),
        format: track.format(),
        // A track that broke off keeps what was read.
        pending: !done,
    })
}

fn spawn_job(
    state: AppState,
    file: PlayableFileInfo,
    position: usize,
    at_ms: u64,
    cache: Option<PathBuf>,
) -> Job {
    let progress = Arc::new(StdMutex::new(Progress::default()));
    let (done, finished) = watch::channel(false);
    let shared = Arc::clone(&progress);
    let task = tokio::spawn(async move {
        let result = read_for_viewer(&state, &file, position, at_ms, &shared).await;
        let file_id = file.media_file_id;
        match result {
            Ok(()) => {
                let whole = {
                    let p = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    p.found.as_ref().map(|(track, scale, cues)| {
                        (render(track, *scale, cues, &p.frames), track.format())
                    })
                };
                if let (Some(cache), Some((text, format))) = (cache, whole)
                    && let Err(err) = store(&cache, format, &text).await
                {
                    tracing::warn!(%file_id, %err, "embedded subtitle not cached");
                }
            }
            Err(reason) => {
                tracing::warn!(%file_id, position, %reason, "embedded subtitle read failed");
                shared.lock().unwrap_or_else(PoisonError::into_inner).failed = Some(reason);
            }
        }
        done.send_replace(true);
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs
            .get(&file_id)
            .is_some_and(|job| Arc::ptr_eq(&job.progress, &shared))
        {
            jobs.remove(&file_id);
        }
    });
    Job {
        position,
        progress,
        finished,
        abort: task.abort_handle(),
    }
}

async fn read_for_viewer(
    state: &AppState,
    file: &PlayableFileInfo,
    position: usize,
    at_ms: u64,
    progress: &StdMutex<Progress>,
) -> Result<(), String> {
    let _slot = READS
        .acquire()
        .await
        .map_err(|_| "读取队列已关闭".to_owned())?;
    let started = Instant::now();
    let opened = open(state, file, Want::At(position)).await?;
    let count = opened.cues.len();
    // From the line on screen to the end, then the part before it.
    let first = opened
        .cues
        .partition_point(|cue| mkv_text::ticks_ms(cue.time, opened.scale) <= at_ms)
        .saturating_sub(1);
    {
        let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
        p.found = Some((opened.track.clone(), opened.scale, opened.cues.clone()));
        p.frames = vec![None; count];
    }
    let mut missing = 0;
    for i in (first..count).chain(0..first) {
        let frame = opened.block(&opened.cues[i]).await?;
        missing += usize::from(frame.is_none());
        progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .frames[i] = frame;
    }
    opened.log(file, missing, started);
    Ok(())
}

/// Where the whole track is kept: next to the images, named after the file and its size.
async fn cache_path(state: &AppState, file: &PlayableFileInfo, position: usize) -> Option<PathBuf> {
    let paths = state.media_pipeline.load_storage_paths().await.ok()?;
    Some(
        PathBuf::from(paths.cache_images_dir)
            .join("subtitles")
            .join(format!(
                "{}-{}-{position}",
                file.media_file_id.simple(),
                file.size_bytes
            )),
    )
}

async fn cached(base: &Path) -> Option<Shown> {
    for format in ["srt", "ass"] {
        if let Ok(text) = tokio::fs::read_to_string(base.with_extension(format)).await {
            return Some(Shown {
                text,
                format,
                pending: false,
            });
        }
    }
    None
}

async fn store(base: &Path, format: &str, text: &str) -> std::io::Result<()> {
    if let Some(dir) = base.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let part = base.with_extension(format!("{format}.part"));
    tokio::fs::write(&part, text).await?;
    tokio::fs::rename(&part, base.with_extension(format)).await
}

/// Byte ranges of a video, read one at a time: from disk, or from 115 over one direct link
/// that is resolved again when 115 refuses it.
struct RangeReader<'a> {
    state: &'a AppState,
    file: &'a PlayableFileInfo,
    source: Source,
    requests: AtomicUsize,
}

enum Source {
    Disk(Mutex<tokio::fs::File>),
    Drive {
        direct: RwLock<DirectUrl>,
        client: reqwest::Client,
    },
}

impl<'a> RangeReader<'a> {
    async fn open(state: &'a AppState, file: &'a PlayableFileInfo) -> Result<Self, String> {
        let source = if is_local(file) {
            let path = state
                .local_fs
                .ensure_file_in_sandbox(&file.local_or_strm_path)
                .map_err(|err| err.to_string())?;
            let opened = tokio::fs::File::open(&path)
                .await
                .map_err(|err| format!("读取本地视频失败：{err}"))?;
            Source::Disk(Mutex::new(opened))
        } else {
            Source::Drive {
                direct: RwLock::new(Self::resolve(state, file, false).await?),
                client: meridian_core::outbound::shared_default_client()
                    .map_err(|_| "无法创建下载客户端".to_owned())?,
            }
        };
        Ok(Self {
            state,
            file,
            source,
            requests: AtomicUsize::new(0),
        })
    }

    /// The video's direct link; `fresh` skips a cached one the CDN has refused.
    async fn resolve(
        state: &AppState,
        file: &PlayableFileInfo,
        fresh: bool,
    ) -> Result<DirectUrl, String> {
        let account = file.storage_account_id.ok_or("视频文件缺少 115 账号")?;
        let pool = &state.storage_pool;
        let direct = if file.is_zero_byte_share {
            let share_code = file.share_code.as_deref().ok_or("分享节点缺少分享码")?;
            let file_id = file
                .remote_id
                .as_deref()
                .and_then(parse_share_node_file_id)
                .ok_or("分享节点缺少文件 ID")?;
            pool.resolve_share_direct_url(
                account,
                share_code,
                file.share_receive_code.as_deref(),
                file_id,
                READ_UA,
            )
            .await
        } else {
            let pickcode = file.pickcode.as_deref().ok_or("视频文件缺少 pickcode")?;
            if fresh {
                pool.refresh_direct_url(account, pickcode, READ_UA).await
            } else {
                pool.resolve_direct_url(account, pickcode, READ_UA).await
            }
        };
        direct.map_err(|err| err.to_string())
    }

    /// Reads `len` bytes at `start` (fewer at the end of the file).
    async fn read(&self, start: u64, len: u64) -> Result<Vec<u8>, String> {
        let (direct_url, client) = match &self.source {
            Source::Drive { direct, client } => (direct, client),
            Source::Disk(file) => {
                self.requests.fetch_add(1, Ordering::Relaxed);
                let failed = |err: std::io::Error| format!("读取本地视频失败：{err}");
                let mut file = file.lock().await;
                file.seek(std::io::SeekFrom::Start(start))
                    .await
                    .map_err(failed)?;
                let mut body = Vec::new();
                (&mut *file)
                    .take(len)
                    .read_to_end(&mut body)
                    .await
                    .map_err(failed)?;
                return Ok(body);
            }
        };
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.requests.fetch_add(1, Ordering::Relaxed);
            let direct = direct_url.read().await.clone();
            let request = client
                .get(&direct.url)
                .timeout(READ_TIMEOUT)
                .header(header::USER_AGENT, &direct.user_agent)
                .header(header::ACCEPT_ENCODING, "identity")
                .header(header::RANGE, format!("bytes={start}-{}", start + len - 1));
            let err = match request.send().await {
                Ok(resp) if resp.status() == StatusCode::PARTIAL_CONTENT => {
                    match capped_body(resp, len).await {
                        Ok(body) => return Ok(body),
                        Err(err) => err,
                    }
                }
                Ok(resp) if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE => {
                    return Ok(Vec::new());
                }
                Ok(resp)
                    if !refreshed
                        && matches!(
                            resp.status(),
                            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED | StatusCode::GONE
                        ) =>
                {
                    refreshed = true;
                    *direct_url.write().await = Self::resolve(self.state, self.file, true).await?;
                    continue;
                }
                // A full response would download the whole video: never read it.
                Ok(resp) => return Err(format!("115 返回 {}，无法按范围读取", resp.status())),
                Err(err) => format!(
                    "读取视频失败：{}",
                    meridian_core::outbound::error_chain(&err.without_url())
                ),
            };
            if attempt >= 3 {
                return Err(err);
            }
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
    }

    /// The whole element at `at`, from `head` when it is already there.
    async fn element(&self, head: &[u8], at: u64) -> Result<Vec<u8>, String> {
        let local = usize::try_from(at).ok().and_then(|at| head.get(at..));
        let extent = match local.and_then(mkv_text::element_extent) {
            Some(extent) => extent,
            None => mkv_text::element_extent(&self.read(at, 16).await?)
                .ok_or(mkv_text::MkvError::Malformed.to_string())?,
        };
        let len = extent.0 + extent.1;
        if len > MAX_READ {
            return Err(mkv_text::MkvError::Malformed.to_string());
        }
        if let Some(buf) = local
            && let Some(slice) = usize::try_from(len).ok().and_then(|len| buf.get(..len))
        {
            return Ok(slice.to_vec());
        }
        self.read(at, len).await
    }

    /// The track's block at `cue`, if it is there.
    async fn block(
        &self,
        layout: &Layout,
        cue: &CueRef,
        track: u64,
    ) -> Result<Option<Frame>, String> {
        let offset = cue.offset(layout);
        let mut window = self.read(offset, mkv_text::BLOCK_WINDOW).await?;
        let mut found = mkv_text::find_block(&window, track);
        if let BlockRead::NeedBytes(len) = found {
            window = self.read(offset, len.min(MAX_READ)).await?;
            found = mkv_text::find_block(&window, track);
        }
        Ok(match found {
            BlockRead::Found(frame) => Some(frame),
            _ => None,
        })
    }
}

async fn capped_body(mut resp: reqwest::Response, len: u64) -> Result<Vec<u8>, String> {
    let cap = usize::try_from(len).unwrap_or(usize::MAX);
    let mut body = Vec::with_capacity(cap.min(1 << 20));
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| format!("读取视频失败：{}", err.without_url()))?
    {
        body.extend_from_slice(&chunk);
        if body.len() >= cap {
            body.truncate(cap);
            break;
        }
    }
    Ok(body)
}
