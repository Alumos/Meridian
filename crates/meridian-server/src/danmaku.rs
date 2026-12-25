//! Bullet comments (danmaku) for Web Cinema, gathered from `subtitle-danmaku` plugins.
//!
//! The player asks for one two-minute window at a time. Which feeds carry a title, and
//! the comments already read, stay in memory for a while, so moving through an episode
//! (or another viewer of it) does not search or download them again.

use std::collections::HashSet;
use std::convert::Infallible;
use std::fmt::Write as _;
use std::io::{Read, Write as _};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use futures_util::future::join_all;
use futures_util::stream;
use meridian_core::hash_token;
use meridian_db::{DanmakuIdentityRow, PluginInstanceRecord};
use meridian_plugin_host::{
    DanmakuComment, DanmakuFeed, DanmakuRequest, PluginHostError, PluginRuntimeService,
};
use meridian_plugin_sdk::PluginCapability;
use moka::future::Cache;
use serde::Serialize;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Length of the part of a track one request returns.
pub const WINDOW_MS: u64 = 120_000;
/// Comments per window; denser windows are sampled evenly.
const MAX_COMMENTS: usize = 3000;
const MAX_FULL_TRACK_COMMENTS: usize = 30_000;
/// Plugin invocations running at once, across viewers.
const MAX_JOBS: usize = 8;
const CACHE_TTL: Duration = Duration::from_mins(30);
/// Compressed bytes kept in memory across all cached feeds.
const MAX_CACHED_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SEGMENT_BYTES: usize = 32 * 1024 * 1024;
const SOA_HEADER_BYTES: usize = 4;
const SOA_ROW_BYTES: usize = 17;
/// Target output chunk size when streaming full-track XML/JSON responses.
const STREAM_CHUNK_BYTES: usize = 32 * 1024;
/// Comments of the same text within this many ms are one.
const DEDUPE_MS: u64 = 300;
const BILIBILI_XML_HEADER: &str = r#"<?xml version="1.0" encoding="utf-8"?><i><chatserver>meridian</chatserver><chatid>0</chatid><mission>0</mission><maxlimit>30000</maxlimit><state>0</state><real_name>0</real_name><source>k-v</source>"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DanmakuStatus {
    Ready,
    /// No source carries this title.
    Unmatched,
    /// Sources asked to come back later (rate limited or still loading).
    Busy,
    Unavailable,
    /// No danmaku plugin is enabled.
    Disabled,
}

/// Structure-of-Arrays flat buffer holding comments in 5 contiguous allocations
/// instead of one heap `String` allocation per comment.
#[derive(Debug, Default, Clone)]
pub struct DanmakuBuffer {
    times_ms: Vec<u64>,
    modes: Vec<u8>,
    colors: Vec<u32>,
    /// Cumulative byte end offsets into `texts` (one per comment).
    text_ends: Vec<u32>,
    texts: String,
}

impl DanmakuBuffer {
    #[must_use]
    pub fn with_capacity(count: usize, text_bytes: usize) -> Self {
        Self {
            times_ms: Vec::with_capacity(count),
            modes: Vec::with_capacity(count),
            colors: Vec::with_capacity(count),
            text_ends: Vec::with_capacity(count),
            texts: String::with_capacity(text_bytes),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.times_ms.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.times_ms.is_empty()
    }

    pub fn push(&mut self, time_ms: u64, mode: u8, color: u32, text: &str) -> bool {
        let Some(end) = self
            .texts
            .len()
            .checked_add(text.len())
            .and_then(|n| u32::try_from(n).ok())
        else {
            return false;
        };
        self.times_ms.push(time_ms);
        self.modes.push(mode);
        self.colors.push(color);
        self.text_ends.push(end);
        self.texts.push_str(text);
        true
    }

    #[must_use]
    pub fn text_at(&self, index: usize) -> &str {
        let start = if index == 0 {
            0
        } else {
            self.text_ends[index - 1] as usize
        };
        let end = self.text_ends[index] as usize;
        &self.texts[start..end]
    }

    #[must_use]
    pub fn from_comments(comments: &[DanmakuComment]) -> Self {
        let text_bytes: usize = comments.iter().map(|c| c.text.len()).sum();
        let mut buf = Self::with_capacity(comments.len(), text_bytes);
        for c in comments {
            if !buf.push(c.time_ms, c.mode, c.color, &c.text) {
                break;
            }
        }
        buf
    }

    #[must_use]
    pub fn to_comments(&self) -> Vec<DanmakuComment> {
        let mut out = Vec::with_capacity(self.len());
        for i in 0..self.len() {
            out.push(DanmakuComment {
                time_ms: self.times_ms[i],
                mode: self.modes[i],
                color: self.colors[i],
                text: self.text_at(i).to_owned(),
            });
        }
        out
    }
}

/// Comments of one window of a track.
#[derive(Debug, Clone, Serialize)]
pub struct DanmakuWindow {
    pub status: DanmakuStatus,
    pub start_ms: u64,
    pub end_ms: u64,
    /// Platforms that answered, e.g. `bilibili`.
    pub sources: Vec<String>,
    pub comments: Vec<DanmakuComment>,
}

#[derive(Debug)]
pub struct DanmakuTrack {
    pub status: DanmakuStatus,
    pub sources: Vec<String>,
    pub comments: DanmakuBuffer,
}

#[derive(Clone)]
pub struct DanmakuEpisodeEntry {
    pub request: DanmakuRequest,
    pub anime_id: u32,
    pub anime_title: String,
    pub episode_title: String,
    pub media_type: String,
    pub duration_ms: Option<u64>,
    pub library_id: Option<Uuid>,
}

#[derive(Clone)]
pub struct DanmakuAnimeEntry {
    pub anime_id: u32,
    pub anime_title: String,
    pub media_type: String,
    pub episodes: Vec<(u32, String, String)>,
    pub library_id: Option<Uuid>,
}

#[must_use]
pub fn stable_numeric_id(scope: &str, seed: &str) -> u32 {
    let digest = hash_token(&format!("{scope}\0{seed}"));
    1_000_000 + u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_999_000_001
}

fn write_bilibili_comment(out: &mut String, time_ms: u64, mode: u8, color: u32, text: &str) {
    let cs = time_ms / 10;
    let _ = write!(
        out,
        r#"<d p="{}.{:02},{},25,{},0,0,0,0">"#,
        cs / 100,
        cs % 100,
        mode,
        color
    );
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t'
            | '\n'
            | '\r'
            | '\u{20}'..='\u{d7ff}'
            | '\u{e000}'..='\u{fffd}'
            | '\u{10000}'..='\u{10ffff}' => out.push(ch),
            _ => (),
        }
    }
    out.push_str("</d>");
}

#[cfg(test)]
#[must_use]
pub fn format_bilibili_xml(comments: &[DanmakuComment]) -> String {
    let mut xml = String::with_capacity(192 + comments.len().min(MAX_FULL_TRACK_COMMENTS) * 48);
    xml.push_str(BILIBILI_XML_HEADER);
    for c in comments {
        write_bilibili_comment(&mut xml, c.time_ms, c.mode, c.color, &c.text);
    }
    xml.push_str("</i>");
    xml
}

/// Streams Bilibili-compatible XML directly from an `SoA` buffer in ~32 KiB chunks
/// without building the full XML document in memory.
pub fn stream_bilibili_xml(buffer: DanmakuBuffer) -> Body {
    let body_stream = stream::unfold(
        (buffer, 0_usize, false, false),
        |(buf, mut idx, mut started, mut done)| async move {
            if done {
                return None;
            }
            let mut chunk = String::with_capacity(STREAM_CHUNK_BYTES + 256);
            if !started {
                chunk.push_str(BILIBILI_XML_HEADER);
                started = true;
            }
            while idx < buf.len() && chunk.len() < STREAM_CHUNK_BYTES {
                write_bilibili_comment(
                    &mut chunk,
                    buf.times_ms[idx],
                    buf.modes[idx],
                    buf.colors[idx],
                    buf.text_at(idx),
                );
                idx += 1;
            }
            if idx >= buf.len() {
                chunk.push_str("</i>");
                done = true;
            }
            Some((
                Ok::<Bytes, Infallible>(Bytes::from(chunk)),
                (buf, idx, started, done),
            ))
        },
    );
    Body::from_stream(body_stream)
}

#[cfg(test)]
fn format_dandanplay_comments(comments: &[DanmakuComment]) -> serde_json::Value {
    let items: Vec<_> = comments
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let cs = c.time_ms / 10;
            serde_json::json!({
                "cid": i + 1,
                "p": format!("{}.{:02},{},{},meridian", cs / 100, cs % 100, c.mode, c.color),
                "m": c.text,
            })
        })
        .collect();
    serde_json::json!({"count": items.len(), "comments": items})
}

/// Streams dandanplay-compatible JSON directly from an `SoA` buffer in ~32 KiB chunks
/// without allocating a full response buffer or per-comment JSON objects.
pub(crate) fn stream_dandanplay_json(buffer: DanmakuBuffer) -> Body {
    let body_stream = stream::unfold(
        (buffer, 0_usize, false, false),
        |(buf, mut idx, mut started, mut done)| async move {
            if done {
                return None;
            }
            let mut chunk = Vec::with_capacity(STREAM_CHUNK_BYTES + 256);
            if !started {
                let _ = write!(chunk, r#"{{"count":{},"comments":["#, buf.len());
                started = true;
            }
            while idx < buf.len() && chunk.len() < STREAM_CHUNK_BYTES {
                if idx > 0 {
                    chunk.push(b',');
                }
                let cs = buf.times_ms[idx] / 10;
                let _ = write!(
                    chunk,
                    r#"{{"cid":{},"p":"{}.{:02},{},{},meridian","m":"#,
                    idx + 1,
                    cs / 100,
                    cs % 100,
                    buf.modes[idx],
                    buf.colors[idx],
                );
                let _ = serde_json::to_writer(&mut chunk, buf.text_at(idx));
                chunk.push(b'}');
                idx += 1;
            }
            if idx >= buf.len() {
                chunk.extend_from_slice(b"]}");
                done = true;
            }
            Some((
                Ok::<Bytes, Infallible>(Bytes::from(chunk)),
                (buf, idx, started, done),
            ))
        },
    );
    Body::from_stream(body_stream)
}

#[derive(Clone)]
struct CompressedSegment(Arc<[u8]>);

impl CompressedSegment {
    fn encode(buffer: &DanmakuBuffer) -> Option<Self> {
        let count = u32::try_from(buffer.len()).ok()?;
        let raw_size = SOA_HEADER_BYTES
            .checked_add(buffer.len().checked_mul(SOA_ROW_BYTES)?)?
            .checked_add(buffer.texts.len())?;
        if raw_size > MAX_SEGMENT_BYTES {
            return None;
        }
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&count.to_le_bytes()).ok()?;
        for &time_ms in &buffer.times_ms {
            encoder.write_all(&time_ms.to_le_bytes()).ok()?;
        }
        encoder.write_all(&buffer.modes).ok()?;
        for &color in &buffer.colors {
            encoder.write_all(&color.to_le_bytes()).ok()?;
        }
        let mut prev_end = 0_u32;
        for &end in &buffer.text_ends {
            let len = end.checked_sub(prev_end)?;
            encoder.write_all(&len.to_le_bytes()).ok()?;
            prev_end = end;
        }
        encoder.write_all(buffer.texts.as_bytes()).ok()?;
        Some(Self(encoder.finish().ok()?.into()))
    }

    fn decode(&self) -> Option<DanmakuBuffer> {
        let decoder = flate2::read::DeflateDecoder::new(self.0.as_ref());
        let mut raw = Vec::new();
        decoder
            .take(MAX_SEGMENT_BYTES as u64 + 1)
            .read_to_end(&mut raw)
            .ok()?;
        if raw.len() > MAX_SEGMENT_BYTES {
            return None;
        }
        let (count_bytes, rest) = raw.split_at_checked(SOA_HEADER_BYTES)?;
        let count = usize::try_from(u32::from_le_bytes(count_bytes.try_into().ok()?)).ok()?;
        if count > MAX_SEGMENT_BYTES / SOA_ROW_BYTES {
            return None;
        }
        let (times_bytes, rest) = rest.split_at_checked(count.checked_mul(8)?)?;
        let (modes_bytes, rest) = rest.split_at_checked(count)?;
        let (colors_bytes, rest) = rest.split_at_checked(count.checked_mul(4)?)?;
        let (lens_bytes, texts_bytes) = rest.split_at_checked(count.checked_mul(4)?)?;

        let mut times_ms = Vec::with_capacity(count);
        for chunk in times_bytes.chunks_exact(8) {
            times_ms.push(u64::from_le_bytes(chunk.try_into().ok()?));
        }
        let modes = modes_bytes.to_vec();
        let mut colors = Vec::with_capacity(count);
        for chunk in colors_bytes.chunks_exact(4) {
            colors.push(u32::from_le_bytes(chunk.try_into().ok()?));
        }
        let mut text_ends = Vec::with_capacity(count);
        let mut running = 0_u32;
        for chunk in lens_bytes.chunks_exact(4) {
            let len = u32::from_le_bytes(chunk.try_into().ok()?);
            running = running.checked_add(len)?;
            text_ends.push(running);
        }
        if usize::try_from(running).ok()? != texts_bytes.len() {
            return None;
        }
        let texts = std::str::from_utf8(texts_bytes).ok()?.to_owned();
        if text_ends
            .iter()
            .any(|&end| !texts.is_char_boundary(end as usize))
        {
            return None;
        }
        Some(DanmakuBuffer {
            times_ms,
            modes,
            colors,
            text_ends,
            texts,
        })
    }

    fn weight(&self) -> u32 {
        u32::try_from(self.0.len()).unwrap_or(u32::MAX).max(1)
    }
}

type Matches = Arc<Vec<(Uuid, DanmakuFeed)>>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SegmentKey {
    instance: Uuid,
    platform: String,
    token: String,
    /// Window start, or `u64::MAX` for a whole track.
    start_ms: u64,
}

/// Danmaku matching and caching shared by every viewer.
#[derive(Clone)]
pub struct DanmakuService {
    matches: Cache<String, Matches>,
    segments: Cache<SegmentKey, CompressedSegment>,
    jobs: Arc<Semaphore>,
    episodes: Cache<(String, u32), DanmakuEpisodeEntry>,
    animes: Cache<(String, u32), DanmakuAnimeEntry>,
}

impl Default for DanmakuService {
    fn default() -> Self {
        Self::new()
    }
}

/// What the plugins are asked about, from the library record.
#[must_use]
pub fn request_for(identity: &DanmakuIdentityRow) -> DanmakuRequest {
    let movie = identity.media_kind == "movie";
    let number = |n: Option<i32>| n.and_then(|n| u32::try_from(n).ok()).filter(|_| !movie);
    DanmakuRequest {
        kind: identity.media_kind.clone(),
        title: identity.title.trim().to_owned(),
        original_title: identity
            .original_title
            .clone()
            .filter(|t| !t.trim().is_empty()),
        year: identity
            .release_year
            .and_then(|y| u16::try_from(y).ok())
            .filter(|y| *y > 0),
        season: number(identity.season_number),
        episode: number(identity.episode_number),
    }
}

fn match_key(instances: &[PluginInstanceRecord], req: &DanmakuRequest) -> String {
    let plugins: Vec<String> = instances
        .iter()
        .map(|i| {
            format!(
                "{}@{}@{}",
                i.id,
                i.updated_at.unix_timestamp_nanos(),
                i.sha256_hex
            )
        })
        .collect();
    format!(
        "{}|{}|{}|{:?}|{:?}|{:?}",
        plugins.join(","),
        req.kind,
        req.title,
        req.year,
        req.season,
        req.episode
    )
}

fn is_busy(err: &PluginHostError) -> bool {
    matches!(err, PluginHostError::Timeout)
        || matches!(err, PluginHostError::Plugin { code, .. } if code == "BUSY")
}

/// Keeps one comment per text within [`DEDUPE_MS`], sorted by time, at most `cap`
/// spread evenly over the window, without cloning per-comment strings during merge.
fn merge_buffers<'a>(
    lists: impl IntoIterator<Item = &'a DanmakuBuffer>,
    start: u64,
    end: u64,
    cap: usize,
) -> DanmakuBuffer {
    if cap == 0 {
        return DanmakuBuffer::default();
    }
    let sources: Vec<&'a DanmakuBuffer> = lists.into_iter().collect();
    let mut seen: HashSet<(u64, &'a str)> = HashSet::new();
    let mut kept: Vec<(u64, usize, usize)> = Vec::new();
    for (src_idx, buf) in sources.iter().enumerate() {
        for i in 0..buf.len() {
            let time_ms = buf.times_ms[i];
            if time_ms >= start
                && time_ms < end
                && seen.insert((time_ms / DEDUPE_MS, buf.text_at(i)))
            {
                kept.push((time_ms, src_idx, i));
            }
        }
    }
    kept.sort_by_key(|&(time_ms, _, _)| time_ms);
    let n = kept.len();
    let selected: Vec<(u64, usize, usize)> = if n > cap {
        (0..cap).map(|i| kept[i * n / cap]).collect()
    } else {
        kept
    };
    let total_text_bytes: usize = selected
        .iter()
        .map(|&(_, src_idx, idx)| sources[src_idx].text_at(idx).len())
        .sum();
    let mut out = DanmakuBuffer::with_capacity(selected.len(), total_text_bytes);
    for (time_ms, src_idx, idx) in selected {
        let src = sources[src_idx];
        if !out.push(time_ms, src.modes[idx], src.colors[idx], src.text_at(idx)) {
            break;
        }
    }
    out
}

impl DanmakuService {
    #[must_use]
    pub fn new() -> Self {
        Self {
            matches: Cache::builder()
                .max_capacity(512)
                .time_to_live(CACHE_TTL)
                .build(),
            segments: Cache::builder()
                .max_capacity(MAX_CACHED_BYTES)
                .weigher(|_, value: &CompressedSegment| value.weight())
                .time_to_live(CACHE_TTL)
                .build(),
            jobs: Arc::new(Semaphore::new(MAX_JOBS)),
            episodes: Cache::builder()
                .max_capacity(4096)
                .time_to_live(Duration::from_hours(24))
                .build(),
            animes: Cache::builder()
                .max_capacity(1024)
                .time_to_live(Duration::from_hours(24))
                .build(),
        }
    }

    pub async fn register_episode(&self, scope: &str, entry: DanmakuEpisodeEntry) -> u32 {
        let id = stable_numeric_id(
            scope,
            &format!(
                "episode:{}:{:?}:{:?}",
                entry.anime_id, entry.request.season, entry.request.episode
            ),
        );
        self.episodes.insert((scope.to_owned(), id), entry).await;
        id
    }

    pub async fn get_episode(&self, scope: &str, id: u32) -> Option<DanmakuEpisodeEntry> {
        self.episodes.get(&(scope.to_owned(), id)).await
    }

    pub async fn register_anime(&self, scope: &str, entry: DanmakuAnimeEntry) {
        self.animes
            .insert((scope.to_owned(), entry.anime_id), entry)
            .await;
    }

    pub async fn get_anime(&self, scope: &str, id: u32) -> Option<DanmakuAnimeEntry> {
        self.animes.get(&(scope.to_owned(), id)).await
    }

    pub async fn has_feeds(&self, runtime: &PluginRuntimeService, req: &DanmakuRequest) -> bool {
        let Ok(instances) = runtime
            .enabled_with(PluginCapability::SubtitleDanmaku)
            .await
        else {
            return false;
        };
        !req.title.is_empty()
            && self
                .matches(runtime, &instances, req)
                .await
                .is_ok_and(|feeds| !feeds.is_empty())
    }

    pub async fn full_track_for_identity(
        &self,
        runtime: &PluginRuntimeService,
        identity: &DanmakuIdentityRow,
        duration_ms: Option<u64>,
    ) -> DanmakuTrack {
        self.full_track(runtime, &request_for(identity), duration_ms)
            .await
    }

    async fn resolve_feeds(
        &self,
        runtime: &PluginRuntimeService,
        req: &DanmakuRequest,
    ) -> Result<(Vec<PluginInstanceRecord>, Arc<Vec<(Uuid, DanmakuFeed)>>), DanmakuStatus> {
        let instances = runtime
            .enabled_with(PluginCapability::SubtitleDanmaku)
            .await
            .map_err(|err| {
                tracing::warn!(error = %err, "danmaku: listing plugins failed");
                DanmakuStatus::Unavailable
            })?;
        if instances.is_empty() {
            return Err(DanmakuStatus::Disabled);
        }
        if req.title.is_empty() {
            return Err(DanmakuStatus::Unmatched);
        }
        let feeds = self.matches(runtime, &instances, req).await?;
        if feeds.is_empty() {
            return Err(DanmakuStatus::Unmatched);
        }
        Ok((instances, feeds))
    }

    pub async fn full_track(
        &self,
        runtime: &PluginRuntimeService,
        req: &DanmakuRequest,
        duration_ms: Option<u64>,
    ) -> DanmakuTrack {
        let mut out = DanmakuTrack {
            status: DanmakuStatus::Unavailable,
            sources: Vec::new(),
            comments: DanmakuBuffer::default(),
        };
        let (instances, feeds) = match self.resolve_feeds(runtime, req).await {
            Ok(ok) => ok,
            Err(status) => {
                out.status = status;
                return out;
            }
        };
        let limit = duration_ms
            .unwrap_or(if req.kind == "movie" {
                7_200_000
            } else {
                3_000_000
            })
            .clamp(WINDOW_MS, 10_800_000);
        let tracks = join_all(feeds.iter().filter_map(|(id, feed)| {
            let inst = instances.iter().find(|i| i.id == *id)?;
            Some(self.collect_feed(runtime, inst, feed, limit))
        }))
        .await;
        let mut busy = false;
        let mut lists = Vec::new();
        for (status, platform, buf) in &tracks {
            if *status == DanmakuStatus::Ready {
                if !out.sources.contains(platform) {
                    out.sources.push(platform.clone());
                }
                lists.push(buf);
            }
            busy |= *status == DanmakuStatus::Busy;
        }
        out.status = if !lists.is_empty() {
            DanmakuStatus::Ready
        } else if busy {
            DanmakuStatus::Busy
        } else {
            DanmakuStatus::Unavailable
        };
        out.comments = merge_buffers(lists, 0, u64::MAX, MAX_FULL_TRACK_COMMENTS);
        out
    }

    async fn collect_feed(
        &self,
        runtime: &PluginRuntimeService,
        inst: &PluginInstanceRecord,
        feed: &DanmakuFeed,
        limit: u64,
    ) -> (DanmakuStatus, String, DanmakuBuffer) {
        let mut status = DanmakuStatus::Unavailable;
        let mut parts = Vec::new();
        let mut empty = 0;
        let mut start = 0;
        while start < limit {
            let positions = (0..if feed.whole_track { 1 } else { 4 })
                .map(|i| start + i * WINDOW_MS)
                .take_while(|at| *at < limit);
            let results = join_all(positions.map(|at| async move {
                (
                    at,
                    self.segment(runtime, inst, feed, at, at + WINDOW_MS).await,
                )
            }))
            .await;
            for (at, result) in results {
                match result {
                    Ok(buf) => {
                        status = DanmakuStatus::Ready;
                        empty = if buf.is_empty() { empty + 1 } else { 0 };
                        parts.push(buf);
                        if at >= 360_000 && empty >= 3 {
                            break;
                        }
                    }
                    Err(err) => {
                        empty = 0;
                        if status != DanmakuStatus::Ready && is_busy(&err) {
                            status = DanmakuStatus::Busy;
                        }
                    }
                }
            }
            if feed.whole_track || (start + 3 * WINDOW_MS >= 360_000 && empty >= 3) {
                break;
            }
            start += 4 * WINDOW_MS;
        }
        let comments = merge_buffers(
            parts.iter().map(Arc::as_ref),
            0,
            u64::MAX,
            MAX_FULL_TRACK_COMMENTS,
        );
        (status, feed.platform.clone(), comments)
    }

    /// Comments of the window holding `position_ms`.
    pub async fn window(
        &self,
        runtime: &PluginRuntimeService,
        identity: &DanmakuIdentityRow,
        position_ms: u64,
    ) -> DanmakuWindow {
        let start = position_ms / WINDOW_MS * WINDOW_MS;
        let end = start + WINDOW_MS;
        let mut out = DanmakuWindow {
            status: DanmakuStatus::Ready,
            start_ms: start,
            end_ms: end,
            sources: Vec::new(),
            comments: Vec::new(),
        };
        let req = request_for(identity);
        let (instances, matches) = match self.resolve_feeds(runtime, &req).await {
            Ok(ok) => ok,
            Err(status) => {
                out.status = status;
                return out;
            }
        };

        let fetches = matches.iter().map(|(instance_id, feed)| {
            let inst = instances.iter().find(|i| i.id == *instance_id);
            async move {
                let inst = inst.ok_or(PluginHostError::NotFound(String::new()))?;
                self.segment(runtime, inst, feed, start, end).await
            }
        });
        let results = join_all(fetches).await;
        let (mut failed, mut busy) = (0, false);
        let mut lists = Vec::new();
        for (result, (_, feed)) in results.iter().zip(matches.iter()) {
            match result {
                Ok(buf) => {
                    if !out.sources.contains(&feed.platform) {
                        out.sources.push(feed.platform.clone());
                    }
                    lists.push(buf.as_ref());
                }
                Err(err) => {
                    failed += 1;
                    busy |= is_busy(err);
                    tracing::debug!(platform = %feed.platform, error = %err, "danmaku: feed failed");
                }
            }
        }
        out.comments = merge_buffers(lists, start, end, MAX_COMMENTS).to_comments();
        if failed == results.len() {
            out.status = if busy {
                DanmakuStatus::Busy
            } else {
                DanmakuStatus::Unavailable
            };
        }
        out
    }

    /// Feeds of `req` on every enabled plugin; cached only when every plugin answered.
    async fn matches(
        &self,
        runtime: &PluginRuntimeService,
        instances: &[PluginInstanceRecord],
        req: &DanmakuRequest,
    ) -> Result<Matches, DanmakuStatus> {
        let key = match_key(instances, req);
        if let Some(found) = self.matches.get(&key).await {
            return Ok(found);
        }
        let searches = instances.iter().map(|inst| async move {
            let _permit = self.jobs.acquire().await.ok();
            (inst, runtime.match_danmaku(inst, req).await)
        });
        let results = join_all(searches).await;
        let (mut found, mut failed, mut busy) = (Vec::new(), 0, false);
        for (inst, result) in results {
            match result {
                Ok(feeds) => found.extend(feeds.into_iter().map(|f| (inst.id, f))),
                Err(err) => {
                    failed += 1;
                    busy |= is_busy(&err);
                    tracing::warn!(plugin = %inst.instance_slug, error = %err, "danmaku: matching failed");
                }
            }
        }
        if found.is_empty() && failed > 0 {
            return Err(if busy {
                DanmakuStatus::Busy
            } else {
                DanmakuStatus::Unavailable
            });
        }
        let found = Arc::new(found);
        if failed == 0 && !found.is_empty() {
            self.matches.insert(key, Arc::clone(&found)).await;
        }
        Ok(found)
    }

    async fn segment(
        &self,
        runtime: &PluginRuntimeService,
        inst: &PluginInstanceRecord,
        feed: &DanmakuFeed,
        start: u64,
        end: u64,
    ) -> Result<Arc<DanmakuBuffer>, PluginHostError> {
        let key = SegmentKey {
            instance: inst.id,
            platform: feed.platform.clone(),
            token: feed.token.clone(),
            start_ms: if feed.whole_track { u64::MAX } else { start },
        };
        let _permit = self.jobs.acquire().await.ok();
        if let Some(found) = self.segments.get(&key).await {
            if let Ok(Some(buf)) = tokio::task::spawn_blocking(move || found.decode()).await {
                return Ok(Arc::new(buf));
            }
            self.segments.invalidate(&key).await;
        }
        let (from, to) = if feed.whole_track {
            (0, u64::MAX)
        } else {
            (start, end)
        };
        let fetched = runtime.fetch_danmaku(inst, feed, from, to).await?;
        let buffer = Arc::new(DanmakuBuffer::from_comments(&fetched));
        drop(fetched);
        let for_cache = Arc::clone(&buffer);
        if let Ok(Some(compressed)) =
            tokio::task::spawn_blocking(move || CompressedSegment::encode(&for_cache)).await
        {
            self.segments.insert(key, compressed).await;
        }
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(time_ms: u64, text: &str) -> DanmakuComment {
        DanmakuComment {
            time_ms,
            mode: 1,
            color: 0xFF_FFFF,
            text: text.to_owned(),
        }
    }

    #[test]
    fn segment_roundtrip_preserves_comments_and_weighs_bytes() {
        let comments = (0..256)
            .map(|i| c(i, "字幕文本 with repetitive text"))
            .collect::<Vec<_>>();
        let buf = DanmakuBuffer::from_comments(&comments);
        let compressed = CompressedSegment::encode(&buf).unwrap();
        assert_eq!(compressed.weight() as usize, compressed.0.len());
        assert!(compressed.0.len() < SOA_ROW_BYTES * comments.len());
        let decoded = compressed.decode().unwrap();
        assert_eq!(decoded.len(), comments.len());
        assert_eq!(
            format_dandanplay_comments(&decoded.to_comments()),
            format_dandanplay_comments(&comments)
        );
        let empty = CompressedSegment::encode(&DanmakuBuffer::default()).unwrap();
        assert!(empty.decode().unwrap().is_empty());
        let huge = DanmakuBuffer::from_comments(&[c(0, &"x".repeat(MAX_SEGMENT_BYTES))]);
        assert!(CompressedSegment::encode(&huge).is_none());
    }

    #[test]
    fn merges_dedupes_and_samples() {
        let a = DanmakuBuffer::from_comments(&[c(5_000, "好"), c(130_000, "窗外"), c(1_000, "早")]);
        let b = DanmakuBuffer::from_comments(&[c(5_050, "好"), c(5_400, "好")]);
        let merged = merge_buffers([&a, &b], 0, WINDOW_MS, MAX_COMMENTS);
        let texts: Vec<(u64, &str)> = (0..merged.len())
            .map(|i| (merged.times_ms[i], merged.text_at(i)))
            .collect();
        assert_eq!(texts, vec![(1_000, "早"), (5_000, "好"), (5_400, "好")]);

        let dense = DanmakuBuffer::from_comments(
            &(0..9000)
                .map(|i| c(i * 10, &i.to_string()))
                .collect::<Vec<_>>(),
        );
        let sampled = merge_buffers([&dense], 0, WINDOW_MS, MAX_COMMENTS);
        assert_eq!(sampled.len(), MAX_COMMENTS);
        assert_eq!(sampled.times_ms[0], 0);
        assert!(sampled.times_ms[MAX_COMMENTS - 1] > 89_000);
    }

    #[tokio::test]
    async fn streams_xml_and_json_matching_reference_formats() {
        // Empty buffer roundtrip.
        let empty_xml =
            axum::body::to_bytes(stream_bilibili_xml(DanmakuBuffer::default()), 64 * 1024)
                .await
                .unwrap();
        assert_eq!(empty_xml.as_ref(), format_bilibili_xml(&[]).as_bytes());
        let empty_json =
            axum::body::to_bytes(stream_dandanplay_json(DanmakuBuffer::default()), 64 * 1024)
                .await
                .unwrap();
        let parsed_empty: serde_json::Value = serde_json::from_slice(&empty_json).unwrap();
        assert_eq!(parsed_empty, format_dandanplay_comments(&[]));

        // Multi-chunk batch (> 32 KiB) including XML/JSON special characters & control chars.
        let mut comments = vec![
            c(1250, "<foo>&\"'\u{0001}\\line\nbreak"),
            DanmakuComment {
                time_ms: 42_010,
                mode: 5,
                color: 0x00_FF_88,
                text: "前方高能 \"引号\" & <标签>".to_owned(),
            },
        ];
        comments.extend((0..1200).map(|i| c(50_000 + i * 25, &format!("弹幕内容 #{i} 哈哈哈哈"))));
        let buf = DanmakuBuffer::from_comments(&comments);

        let streamed_xml = axum::body::to_bytes(stream_bilibili_xml(buf.clone()), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(streamed_xml.len() > STREAM_CHUNK_BYTES);
        assert_eq!(
            streamed_xml.as_ref(),
            format_bilibili_xml(&comments).as_bytes()
        );

        let streamed_json = axum::body::to_bytes(stream_dandanplay_json(buf), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(streamed_json.len() > STREAM_CHUNK_BYTES);
        let parsed: serde_json::Value = serde_json::from_slice(&streamed_json).unwrap();
        assert_eq!(parsed, format_dandanplay_comments(&comments));
    }

    #[test]
    fn formats_wire_records() {
        let comments = [c(1250, "<foo>&\"'\u{0001}")];
        let xml = format_bilibili_xml(&comments);
        assert!(
            xml.contains(r#"<d p="1.25,1,25,16777215,0,0,0,0">&lt;foo&gt;&amp;&quot;&apos;</d>"#)
        );
        assert!(!xml.contains('\u{0001}'));
        let json = format_dandanplay_comments(&comments);
        assert_eq!(json["count"], 1);
        assert_eq!(json["comments"][0]["p"], "1.25,1,16777215,meridian");
    }

    #[tokio::test]
    async fn lookup_is_scoped() {
        let service = DanmakuService::new();
        let id = service
            .register_episode(
                "user:a",
                DanmakuEpisodeEntry {
                    request: DanmakuRequest::default(),
                    anime_id: 42,
                    anime_title: "test".into(),
                    episode_title: "test".into(),
                    media_type: "movie".into(),
                    duration_ms: None,
                    library_id: None,
                },
            )
            .await;
        assert!((1_000_000..=2_000_000_000).contains(&id));
        assert!(service.get_episode("user:a", id).await.is_some());
        assert!(service.get_episode("user:b", id).await.is_none());
        assert!(service.get_episode("server", id).await.is_none());
    }

    #[test]
    fn builds_requests_from_the_library() {
        let row = DanmakuIdentityRow {
            library_id: Uuid::nil(),
            media_kind: "movie".to_owned(),
            title: " 流浪地球 ".to_owned(),
            original_title: Some(String::new()),
            release_year: Some(2019),
            season_number: Some(1),
            episode_number: Some(1),
        };
        let req = request_for(&row);
        assert_eq!(
            (req.title.as_str(), req.year, req.season, req.episode),
            ("流浪地球", Some(2019), None, None)
        );
        assert!(req.original_title.is_none());
        let tv = DanmakuIdentityRow {
            media_kind: "tv".to_owned(),
            season_number: Some(2),
            episode_number: Some(7),
            ..row
        };
        let req = request_for(&tv);
        assert_eq!((req.season, req.episode), (Some(2), Some(7)));
    }
}
