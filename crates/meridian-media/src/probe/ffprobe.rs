//! Cached media probing with a bounded Rust fast path and `ffprobe` fallback.
//! with global `Semaphore(3)` slot, `kill_on_drop(true)`, and 25s hard timeout (`DOC-08` §3 & `I-06`).

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use meridian_db::{
    MediaFileRecord, MediaRepo, NewMediaStreamInput, PgPool, StreamDetails,
    parse_share_node_file_id,
};
use meridian_storage::{LocalFsService, StoragePool};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::error::MediaError;

use super::disc::{DISC_FORMAT_LONG_NAME, DiscError, probe_disc};
use super::native::probe_native;
use super::reader::{AsyncRangeReader, CONNECTION_LOST, DISC_BUDGET, UPSTREAM_DENIED};
use super::single_line::SingleLine;

const NATIVE_TIMEOUT: Duration = Duration::from_secs(15);
/// Whole budget for reading a disc image's structures; there is no `ffprobe` fallback.
const DISC_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_HARD_TIMEOUT: Duration = Duration::from_secs(25);
/// Remote files get longer: giving up on a slow connection only costs another link.
const REMOTE_HARD_TIMEOUT: Duration = Duration::from_mins(1);
const PROBE_MAX_CONCURRENCY: usize = 3;
/// Pause before probing again through a new 115 link.
const LINK_RETRY_DELAY: Duration = Duration::from_secs(2);
/// User-Agent for links Meridian resolves and reads itself (probing, embedded subtitles).
pub const PROBE_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Normalized output of running or recalling `ffprobe` for a media file.
#[derive(Debug, Clone, Serialize)]
pub struct MediaProbeResult {
    pub cache_hit: bool,
    pub container_format: Option<String>,
    pub duration_ms: Option<i64>,
    pub bit_rate: Option<i64>,
    pub streams: Vec<NewMediaStreamInput>,
    pub chapters: Vec<Value>,
    pub spec_patch: Value,
}

/// Where the 115 direct link for a probe comes from.
#[derive(Debug, Clone, Copy)]
pub enum ProbeLink<'a> {
    /// Ask 115, and once more if the CDN turns the first link down.
    Retry,
    /// Ask 115 once; the caller paces and repeats. `fresh` skips a cached link.
    Once { fresh: bool },
    /// Use a link that was just resolved, such as the one playback got.
    Given { url: &'a str, user_agent: &'a str },
}

/// Concurrency-bounded `ffprobe` runner shared across background workers and manual API calls.
#[derive(Clone)]
pub struct MediaProbeRunner {
    slots: Arc<Semaphore>,
    ffprobe_bin: String,
    native_enabled: bool,
}

impl Default for MediaProbeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaProbeRunner {
    /// Initializes the probe runner reading optional `MERIDIAN_FFPROBE_BIN` override.
    #[must_use]
    pub fn new() -> Self {
        let bin = std::env::var("MERIDIAN_FFPROBE_BIN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ffprobe".to_owned());
        Self {
            slots: Arc::new(Semaphore::new(PROBE_MAX_CONCURRENCY)),
            ffprobe_bin: bin,
            native_enabled: std::env::var("MERIDIAN_NATIVE_PROBE")
                .ok()
                .is_none_or(|value| {
                    let value = value.trim();
                    value != "0" && !value.eq_ignore_ascii_case("false")
                }),
        }
    }

    /// Checks whether the `ffprobe` binary is currently available in PATH / configured override.
    #[must_use]
    pub async fn is_available(&self) -> bool {
        Command::new(&self.ffprobe_bin)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|s| s.success())
    }

    /// Executes 3-tier probing for an indexed `media_files` row and persists normalized streams.
    pub async fn probe_media_file(
        &self,
        pool: &PgPool,
        storage_pool: &StoragePool,
        local_fs: &LocalFsService,
        file: &MediaFileRecord,
    ) -> Result<MediaProbeResult, MediaError> {
        self.probe_media_file_with_link(pool, storage_pool, local_fs, file, ProbeLink::Retry)
            .await
    }

    /// Same as [`Self::probe_media_file`], with `link` saying how a 115 file gets its direct link.
    #[allow(clippy::too_many_lines)]
    pub async fn probe_media_file_with_link(
        &self,
        pool: &PgPool,
        storage_pool: &StoragePool,
        local_fs: &LocalFsService,
        file: &MediaFileRecord,
        link: ProbeLink<'_>,
    ) -> Result<MediaProbeResult, MediaError> {
        let size_i64 = file.size_bytes.max(0);
        if let Some(ref sha1) = file.sha1
            && let Some(cached) = MediaRepo::get_probe_cache(pool, sha1, size_i64).await?
        {
            return finish_probe(pool, file, cached.raw_ffprobe_json, size_i64, true).await;
        }

        // Keep the original file name as a format hint; CDN URLs can hide the extension.
        let filename = file
            .local_or_strm_path
            .rsplit('/')
            .next()
            .unwrap_or_default();
        // A `.strm` delivery hides the source extension; the storage node keeps the real name.
        let node = match file.storage_node_id {
            Some(node_id) => MediaRepo::get_storage_node(pool, node_id).await?,
            None => None,
        };
        let source_name = node.as_ref().map_or(filename, |n| n.name.as_str());
        let raw_json = if let Some(local_path) = resolve_local_candidate(local_fs, file) {
            self.probe_input(&local_path, source_name, size_i64, None)
                .await?
        } else if let ProbeLink::Given { url, user_agent } = link {
            self.probe_input(url, source_name, size_i64, Some(user_agent))
                .await?
        } else if let Some(node) = file.storage_node_id.map(|_| node.as_ref()) {
            let node = node.ok_or_else(|| {
                MediaError::SafetyBlocked("关联的 115 存储节点已不存在，无法探测".to_owned())
            })?;
            let fresh = matches!(link, ProbeLink::Once { fresh: true });
            let direct = resolve_node_link(storage_pool, node, fresh).await?;
            match self
                .probe_input(&direct.url, source_name, size_i64, Some(&direct.user_agent))
                .await
            {
                // The CDN node behind a (cached) link sometimes resets or refuses connections;
                // a new link usually lands on a healthy one, as playback already relies on.
                Err(err) if matches!(link, ProbeLink::Retry) && err.is_transient_link_error() => {
                    tracing::info!(file = %source_name, error = %err, "probe link failed, retrying with a new link");
                    tokio::time::sleep(LINK_RETRY_DELAY).await;
                    let direct = resolve_node_link(storage_pool, node, true).await?;
                    self.probe_input(&direct.url, source_name, size_i64, Some(&direct.user_agent))
                        .await?
                }
                other => other?,
            }
        } else {
            return Err(MediaError::FfprobeFailed(
                "未找到可用的本地路径或 115 存储节点".to_owned(),
            ));
        };

        finish_probe(pool, file, raw_json, size_i64, false).await
    }

    async fn probe_input(
        &self,
        input: &str,
        filename: &str,
        size_bytes: i64,
        pinned_user_agent: Option<&str>,
    ) -> Result<Value, MediaError> {
        if is_disc_image(filename) {
            return self.probe_disc(input, size_bytes, pinned_user_agent).await;
        }
        // Keep previously probed outputs and cache hits on their established path.
        if self.native_enabled && native_candidate(filename) {
            let _permit = self
                .slots
                .acquire()
                .await
                .map_err(|_| MediaError::FfprobeFailed("探测并发槽已关闭".to_owned()))?;
            let candidate = tokio::time::timeout(NATIVE_TIMEOUT, async {
                let mut reader = open_range_reader(input, size_bytes, pinned_user_agent)
                    .await
                    .map_err(|(_, msg)| msg)?;
                probe_native(&mut reader, filename).await
            })
            .await
            .unwrap_or(Err("native probe timed out"));
            match candidate {
                Ok(json) => return Ok(json),
                Err(UPSTREAM_DENIED) => {
                    return Err(MediaError::SafetyBlocked(
                        "上游拒绝 Range 读取，未重试媒体探测".to_owned(),
                    ));
                }
                // `ffprobe` would only add connections to a link that keeps dropping them.
                Err(CONNECTION_LOST) => {
                    return Err(MediaError::FfprobeFailed(format!(
                        "I/O error: {CONNECTION_LOST}"
                    )));
                }
                Err(reason) => tracing::debug!(reason, "native probe fell back to ffprobe"),
            }
        }
        let Some(user_agent) = pinned_user_agent else {
            return self.run_ffprobe_json(input, PROBE_HARD_TIMEOUT).await;
        };
        let line = SingleLine::open(input, user_agent).await?;
        let result = self
            .run_ffprobe_json(line.address(), REMOTE_HARD_TIMEOUT)
            .await;
        match (result, line.error()) {
            (Err(MediaError::FfprobeFailed(_)), Some(reason)) => {
                Err(MediaError::FfprobeFailed(reason))
            }
            (result, _) => result,
        }
    }

    /// Reads a Blu-ray image's playlists and clip info in Rust; `ffprobe` cannot open one.
    async fn probe_disc(
        &self,
        input: &str,
        size_bytes: i64,
        pinned_user_agent: Option<&str>,
    ) -> Result<Value, MediaError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| MediaError::FfprobeFailed("探测并发槽已关闭".to_owned()))?;
        let outcome = tokio::time::timeout(DISC_TIMEOUT, async {
            let reader = open_range_reader(input, size_bytes, pinned_user_agent)
                .await
                .map_err(|(is_remote, msg)| {
                    if is_remote {
                        DiscError::Unsupported(msg)
                    } else {
                        DiscError::Io(msg)
                    }
                })?;
            probe_disc(&mut reader.with_budget(DISC_BUDGET)).await
        })
        .await;
        match outcome {
            Ok(Ok(json)) => Ok(json),
            Err(_) => Err(MediaError::FfprobeFailed(format!(
                "ISO 原盘探测超过 {} 秒硬超时",
                DISC_TIMEOUT.as_secs()
            ))),
            Ok(Err(DiscError::Denied)) => Err(MediaError::SafetyBlocked(
                "上游拒绝 Range 读取，ISO 原盘探测未完成".to_owned(),
            )),
            Ok(Err(DiscError::Io(reason))) => Err(MediaError::FfprobeFailed(format!(
                "ISO 原盘读取中断：{reason}"
            ))),
            Ok(Err(DiscError::Dvd)) => Err(MediaError::ProbeUnsupported(
                "DVD 原盘镜像暂不支持流探测，画质信息按文件名推断".to_owned(),
            )),
            Ok(Err(DiscError::Unsupported(reason))) => Err(MediaError::ProbeUnsupported(format!(
                "ISO 原盘未能解析（{reason}），画质信息按文件名推断"
            ))),
        }
    }

    /// Runs `ffprobe` on a local path or loopback address inside the global concurrency slot.
    async fn run_ffprobe_json(&self, input: &str, timeout: Duration) -> Result<Value, MediaError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| MediaError::FfprobeFailed("探测并发槽已关闭".to_owned()))?;

        let mut cmd = Command::new(&self.ffprobe_bin);
        cmd.arg("-v")
            .arg("error")
            .arg("-print_format")
            .arg("json")
            .arg("-show_format")
            .arg("-show_streams")
            .arg("-show_chapters")
            .arg("-probesize")
            .arg("10000000")
            .arg("-analyzeduration")
            .arg("10000000");

        cmd.arg("-i")
            .arg(input)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(MediaError::FfprobeNotFound);
            }
            Err(err) => {
                return Err(MediaError::FfprobeFailed(format!(
                    "启动 ffprobe 失败: {err}"
                )));
            }
        };

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| MediaError::FfprobeFailed("无法读取 ffprobe stdout".to_owned()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| MediaError::FfprobeFailed("无法读取 ffprobe stderr".to_owned()))?;

        let read_and_wait = async {
            let mut out_buf = Vec::new();
            let mut err_buf = Vec::new();
            let (out_res, err_res, status_res) = tokio::join!(
                tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut out_buf),
                tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut err_buf),
                child.wait()
            );
            out_res?;
            err_res?;
            let status = status_res?;
            Ok::<_, std::io::Error>((status, out_buf, err_buf))
        };

        let (status, out_buf, err_buf) = match tokio::time::timeout(timeout, read_and_wait).await {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => {
                return Err(MediaError::FfprobeFailed(format!(
                    "等待 ffprobe 失败: {err}"
                )));
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(MediaError::FfprobeFailed(format!(
                    "ffprobe 探测超过 {} 秒硬超时，已强制终止子进程",
                    timeout.as_secs()
                )));
            }
        };

        if !status.success() {
            let err_text = String::from_utf8_lossy(&err_buf);
            let sanitized = err_text.lines().take(3).collect::<Vec<_>>().join(" | ");
            return Err(MediaError::FfprobeFailed(format!(
                "ffprobe 退出码 {:?}: {sanitized}",
                status.code()
            )));
        }

        serde_json::from_slice::<Value>(&out_buf)
            .map_err(|err| MediaError::FfprobeFailed(format!("解析 ffprobe JSON 失败: {err}")))
    }

    /// Best-effort async trigger safe to call in background tasks after indexing.
    pub async fn try_probe_and_update_best_effort(
        &self,
        pool: &PgPool,
        storage_pool: &StoragePool,
        local_fs: &LocalFsService,
        file_id: Uuid,
    ) {
        let Ok(Some(file)) = MediaRepo::get_media_file(pool, file_id).await else {
            return;
        };
        match self
            .probe_media_file(pool, storage_pool, local_fs, &file)
            .await
        {
            Ok(_) => {}
            Err(MediaError::FfprobeNotFound) => {
                tracing::debug!(file_id = %file_id, "ffprobe unavailable in current runtime; keeping pending status");
            }
            Err(err) if err.is_risk_signal() => {
                tracing::warn!(file_id = %file_id, error = %err, "115 risk signal during background probe; keeping pending status");
            }
            Err(err) => {
                tracing::warn!(file_id = %file_id, error = %err, "ffprobe background probe failed");
                let _ = MediaRepo::mark_probe_failed(pool, file_id).await;
            }
        }
    }
}

/// A 115 direct link for `node`; `fresh` asks 115 for a new link instead of a cached one.
async fn resolve_node_link(
    storage_pool: &StoragePool,
    node: &meridian_db::StorageNodeRecord,
    fresh: bool,
) -> Result<p115_client::DirectUrl, MediaError> {
    if node.is_zero_byte_share {
        // Share-ingested files never land in the user's drive, so they have no pickcode:
        // probe through the share's own direct link, exactly like playback does.
        if !node.share_valid {
            return Err(MediaError::SafetyBlocked(
                "分享已失效，无法申请 Range 探测直链".to_owned(),
            ));
        }
        let share_code = node
            .share_code
            .as_deref()
            .ok_or_else(|| MediaError::SafetyBlocked("分享节点缺少分享码，无法探测".to_owned()))?;
        let file_id = parse_share_node_file_id(&node.remote_id).ok_or_else(|| {
            MediaError::SafetyBlocked("分享节点缺少分享文件 ID，无法探测".to_owned())
        })?;
        return Ok(storage_pool
            .resolve_share_direct_url(
                node.account_id,
                share_code,
                node.share_receive_code.as_deref(),
                file_id,
                PROBE_USER_AGENT,
            )
            .await?);
    }
    let pickcode = node.pickcode.as_deref().ok_or_else(|| {
        MediaError::SafetyBlocked("115 节点缺少 pickcode，无法申请 Range 探测直链".to_owned())
    })?;
    Ok(if fresh {
        storage_pool
            .refresh_direct_url(node.account_id, pickcode, PROBE_USER_AGENT)
            .await?
    } else {
        storage_pool
            .resolve_direct_url(node.account_id, pickcode, PROBE_USER_AGENT)
            .await?
    })
}

async fn open_range_reader(
    input: &str,
    size_bytes: i64,
    pinned_user_agent: Option<&str>,
) -> Result<AsyncRangeReader, (bool, &'static str)> {
    if let Some(ua) = pinned_user_agent {
        AsyncRangeReader::http(input, ua, u64::try_from(size_bytes).unwrap_or(0))
            .map_err(|msg| (true, msg))
    } else {
        AsyncRangeReader::local(input)
            .await
            .map_err(|msg| (false, msg))
    }
}

async fn finish_probe(
    pool: &PgPool,
    file: &MediaFileRecord,
    raw_json: Value,
    size_i64: i64,
    cache_hit: bool,
) -> Result<MediaProbeResult, MediaError> {
    let mut parsed = parse_ffprobe_json(&raw_json)?;
    if is_disc_json(&raw_json) {
        keep_name_detail(&file.spec_tags, &mut parsed.spec_patch);
    }
    if !cache_hit && let Some(ref sha1) = file.sha1 {
        let streams_val = serde_json::to_value(&parsed.streams).unwrap_or_else(|_| json!([]));
        let chapters_val = serde_json::to_value(&parsed.chapters).unwrap_or_else(|_| json!([]));
        let _ = MediaRepo::put_probe_cache(
            pool,
            sha1,
            size_i64,
            parsed.container_format.as_deref(),
            parsed.duration_ms,
            parsed.bit_rate,
            &streams_val,
            &chapters_val,
            &raw_json,
        )
        .await;
    }
    MediaRepo::replace_media_streams(
        pool,
        file.id,
        parsed.duration_ms,
        &parsed.spec_patch,
        &parsed.streams,
    )
    .await?;
    Ok(MediaProbeResult {
        cache_hit,
        ..parsed
    })
}

#[must_use]
pub fn is_disc_image(filename: &str) -> bool {
    filename.to_ascii_lowercase().ends_with(".iso")
}

fn is_disc_json(raw: &Value) -> bool {
    raw.pointer("/format/format_long_name")
        .and_then(Value::as_str)
        == Some(DISC_FORMAT_LONG_NAME)
}

/// Disc clip info cannot tell Atmos, DTS:X or HDR10+ apart from their base formats, so a finer
/// tag the file name already gave is kept instead of being overwritten by the coarser one.
fn keep_name_detail(existing: &Value, patch: &mut Value) {
    let Some(patch) = patch.as_object_mut() else {
        return;
    };
    for key in ["audio_codec", "dynamic_range"] {
        let (Some(old), Some(new)) = (
            existing.get(key).and_then(Value::as_str),
            patch.get(key).and_then(Value::as_str),
        ) else {
            continue;
        };
        let finer = old != new
            && if key == "audio_codec" {
                old.starts_with(new) || (old == "DTS:X" && new.starts_with("DTS"))
            } else {
                old.contains(new)
            };
        if finer {
            patch.remove(key);
        }
    }
}

fn native_candidate(filename: &str) -> bool {
    let name = filename.to_ascii_lowercase();
    let excluded = [
        "hdr", "dovi", ".dv.", "dolby", "hlg", "bt2020", "10bit", "10-bit",
    ];
    !excluded.iter().any(|hint| name.contains(hint)) && super::is_native_mp4_ext(&name)
}

fn resolve_local_candidate(local_fs: &LocalFsService, file: &MediaFileRecord) -> Option<String> {
    let path_str = file.local_or_strm_path.trim();
    if path_str.is_empty() || path_str.starts_with("115://") {
        return None;
    }
    let path = Path::new(path_str);
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("strm"))
    {
        return None;
    }
    if path.exists()
        && local_fs
            .ensure_dir_in_sandbox(&path.parent()?.to_string_lossy())
            .is_ok()
    {
        return Some(path_str.to_owned());
    }
    None
}

/// Parses raw `ffprobe -print_format json` output into normalized stream rows and spec tags.
#[allow(clippy::too_many_lines)]
pub fn parse_ffprobe_json(raw: &Value) -> Result<MediaProbeResult, MediaError> {
    let format_obj = raw.get("format");
    let container_format = format_obj
        .and_then(|f| f.get("format_name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    #[allow(clippy::cast_possible_truncation)]
    let duration_ms = format_obj
        .and_then(|f| f.get("duration"))
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        })
        .map(|secs| (secs * 1000.0).round() as i64);
    let bit_rate = format_obj.and_then(|f| f.get("bit_rate")).and_then(|v| {
        v.as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| v.as_i64())
    });

    let mut streams = Vec::new();
    let mut best_resolution: Option<String> = None;
    let mut best_video_codec: Option<String> = None;
    let mut best_dynamic_range: Option<String> = None;
    let mut best_bit_depth: Option<i16> = None;
    let mut best_audio_codec: Option<String> = None;
    let mut best_audio_channels: Option<String> = None;
    let mut has_zh_sub = false;

    if let Some(arr) = raw.get("streams").and_then(Value::as_array) {
        for stream in arr {
            let stream_index = stream
                .get("index")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            let stream_type = stream
                .get("codec_type")
                .and_then(Value::as_str)
                .unwrap_or("attachment");
            if !matches!(stream_type, "video" | "audio" | "subtitle" | "attachment") {
                continue;
            }
            let codec_name = stream
                .get("codec_name")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let codec_profile = stream
                .get("profile")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tags = stream.get("tags");
            let language = tags
                .and_then(|t| t.get("language"))
                .and_then(Value::as_str)
                .map(normalize_bcp47_lang);
            let title = tags
                .and_then(|t| t.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let disposition = stream.get("disposition");
            let is_default = disposition
                .and_then(|d| d.get("default"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 1;
            let is_forced = disposition
                .and_then(|d| d.get("forced"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 1;

            let width = stream
                .get("width")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok());
            let height = stream
                .get("height")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok());
            let frame_rate = stream
                .get("avg_frame_rate")
                .and_then(Value::as_str)
                .and_then(parse_fraction_fps);
            let pix_fmt = stream.get("pix_fmt").and_then(Value::as_str);
            let bit_depth = stream
                .get("bits_per_raw_sample")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i16>().ok())
                .or_else(|| infer_bit_depth_from_pix_fmt(pix_fmt));
            let color_transfer = stream
                .get("color_transfer")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let dv_profile = extract_dv_profile(stream);
            let dynamic_range =
                classify_dynamic_range(stream, color_transfer.as_deref(), dv_profile);
            let channels = stream
                .get("channels")
                .and_then(Value::as_i64)
                .and_then(|n| i16::try_from(n).ok());
            let channel_layout = stream
                .get("channel_layout")
                .and_then(Value::as_str)
                .map(str::to_owned);

            let is_text_subtitle = stream_type == "subtitle"
                && matches!(
                    codec_name.as_str(),
                    "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text"
                );

            if stream_type == "video" && best_video_codec.is_none() {
                best_video_codec = Some(match codec_name.as_str() {
                    "hevc" => "HEVC".to_owned(),
                    "h264" => "H264".to_owned(),
                    "av1" => "AV1".to_owned(),
                    other => other.to_ascii_uppercase(),
                });
                best_resolution = width.map(|w| {
                    if w >= 3600 {
                        "2160p".to_owned()
                    } else if w >= 1800 {
                        "1080p".to_owned()
                    } else if w >= 1200 {
                        "720p".to_owned()
                    } else {
                        "480p".to_owned()
                    }
                });
                best_dynamic_range.clone_from(&dynamic_range);
                best_bit_depth = bit_depth;
            }

            if stream_type == "audio" && best_audio_codec.is_none() {
                best_audio_codec = Some(format_audio_codec(&codec_name, codec_profile.as_deref()));
                best_audio_channels = format_audio_channels(channel_layout.as_deref(), channels);
            }

            if stream_type == "subtitle" && language.as_deref() == Some("zh") {
                has_zh_sub = true;
            }

            streams.push(NewMediaStreamInput {
                stream_index,
                stream_type: stream_type.to_owned(),
                codec_name,
                codec_profile,
                language,
                title,
                width,
                height,
                frame_rate,
                bit_depth,
                color_transfer,
                dynamic_range,
                dv_profile,
                channels,
                channel_layout,
                is_default,
                is_forced,
                is_text_subtitle,
                details: parse_stream_details(stream, stream_type, width, height),
            });
        }
    }

    let chapters = raw
        .get("chapters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut patch_map = serde_json::Map::new();
    if let Some(res) = best_resolution {
        patch_map.insert("resolution".to_owned(), Value::String(res));
    }
    if let Some(vc) = best_video_codec {
        patch_map.insert("video_codec".to_owned(), Value::String(vc));
    }
    if let Some(dr) = best_dynamic_range {
        patch_map.insert("dynamic_range".to_owned(), Value::String(dr));
    }
    if let Some(depth) = best_bit_depth {
        if depth >= 12 {
            patch_map.insert("bit_depth".to_owned(), Value::String("12bit".to_owned()));
        } else if depth >= 10 {
            patch_map.insert("bit_depth".to_owned(), Value::String("10bit".to_owned()));
        }
    }
    if let Some(ac) = best_audio_codec {
        patch_map.insert("audio_codec".to_owned(), Value::String(ac));
    }
    if let Some(ch) = best_audio_channels {
        patch_map.insert("audio_channels".to_owned(), Value::String(ch));
    }
    if has_zh_sub {
        patch_map.insert(
            "subtitle_tag".to_owned(),
            Value::String("内封中字".to_owned()),
        );
    }

    Ok(MediaProbeResult {
        cache_hit: false,
        container_format,
        duration_ms,
        bit_rate,
        streams,
        chapters,
        spec_patch: Value::Object(patch_map),
    })
}

fn parse_fraction_fps(raw: &str) -> Option<f32> {
    if let Some((num_s, den_s)) = raw.split_once('/') {
        let num = num_s.parse::<f32>().ok()?;
        let den = den_s.parse::<f32>().ok()?;
        if den > 0.0 && num > 0.0 {
            return Some((num / den * 1000.0).round() / 1000.0);
        }
    }
    raw.parse::<f32>().ok().filter(|&v| v > 0.0)
}

fn infer_bit_depth_from_pix_fmt(pix_fmt: Option<&str>) -> Option<i16> {
    let fmt = pix_fmt?;
    if fmt.contains("12le") || fmt.contains("12be") {
        Some(12)
    } else if fmt.contains("10le") || fmt.contains("10be") {
        Some(10)
    } else {
        Some(8)
    }
}

fn extract_dv_profile(stream: &Value) -> Option<i16> {
    let side = stream.get("side_data_list")?.as_array()?;
    for item in side {
        if let Some(p) = item.get("dv_profile").and_then(Value::as_i64)
            && let Ok(p16) = i16::try_from(p)
        {
            return Some(p16);
        }
    }
    None
}

fn classify_dynamic_range(
    stream: &Value,
    color_transfer: Option<&str>,
    dv_profile: Option<i16>,
) -> Option<String> {
    let has_hdr10_plus = stream
        .get("side_data_list")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|item| {
                item.get("side_data_type")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.to_ascii_lowercase().contains("hdr10+"))
            })
        });
    let has_pq = color_transfer == Some("smpte2084");
    let has_hlg = color_transfer == Some("arib-std-b67");

    super::classify_hdr_label(dv_profile.is_some(), has_hdr10_plus, has_pq, has_hlg)
        .map(str::to_owned)
}

/// Readable audio format of a probed stream, e.g. `TrueHD Atmos 7.1`.
#[must_use]
pub fn audio_label(
    codec_name: &str,
    profile: Option<&str>,
    layout: Option<&str>,
    channels: Option<i16>,
) -> String {
    let codec = format_audio_codec(codec_name, profile).replace('.', " ");
    match format_audio_channels(layout, channels) {
        Some(ch) => format!("{codec} {ch}"),
        None => codec,
    }
}

fn format_audio_codec(codec_name: &str, profile: Option<&str>) -> String {
    let prof_lower = profile.unwrap_or("").to_ascii_lowercase();
    match codec_name {
        "truehd" if prof_lower.contains("atmos") => "TrueHD.Atmos".to_owned(),
        "truehd" => "TrueHD".to_owned(),
        "dts" if prof_lower.contains("dts:x") || prof_lower.contains("dts-x") => "DTS:X".to_owned(),
        "dts" if prof_lower.contains("ma") => "DTS-HD.MA".to_owned(),
        "dts" if prof_lower.contains("hra") => "DTS-HD.HRA".to_owned(),
        "dts" => "DTS".to_owned(),
        "eac3" if prof_lower.contains("joc") || prof_lower.contains("atmos") => {
            "DDP.Atmos".to_owned()
        }
        "eac3" => "DDP".to_owned(),
        "ac3" => "AC3".to_owned(),
        "aac" => "AAC".to_owned(),
        "flac" => "FLAC".to_owned(),
        "pcm_bluray" => "LPCM".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

fn format_audio_channels(layout: Option<&str>, channels: Option<i16>) -> Option<String> {
    if let Some(raw) = layout {
        let head = raw.trim().split('(').next().unwrap_or("").trim();
        let lower = head.to_ascii_lowercase();
        match lower.as_str() {
            "7.1" | "6.1" | "5.1" | "2.1" => return Some(lower),
            "stereo" | "2.0" | "downmix" => return Some("2.0".to_owned()),
            "mono" | "1.0" => return Some("1.0".to_owned()),
            _ => {}
        }
    }
    match channels {
        Some(8) => Some("7.1".to_owned()),
        Some(7) => Some("6.1".to_owned()),
        Some(6) => Some("5.1".to_owned()),
        Some(3) => Some("2.1".to_owned()),
        Some(2) => Some("2.0".to_owned()),
        Some(1) => Some("1.0".to_owned()),
        _ => None,
    }
}

/// Bitrate, sample rate, aspect ratio and color details of one ffprobe stream.
fn parse_stream_details(
    stream: &Value,
    stream_type: &str,
    width: Option<i32>,
    height: Option<i32>,
) -> StreamDetails {
    let text = |key: &str| {
        stream
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "unknown" && *v != "N/A")
            .map(str::to_owned)
    };
    let number = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    };
    // Matroska keeps per-track bitrate in mkvmerge's statistics tags (`BPS`, `BPS-eng`).
    let bit_rate = stream
        .get("bit_rate")
        .and_then(number)
        .or_else(|| {
            stream
                .get("tags")
                .and_then(Value::as_object)?
                .iter()
                .find(|(k, _)| {
                    let k = k.to_ascii_uppercase();
                    k == "BPS" || k.starts_with("BPS-")
                })
                .and_then(|(_, v)| number(v))
        })
        .filter(|&b| b > 0);
    let sample_rate = stream
        .get("sample_rate")
        .and_then(number)
        .and_then(|n| i32::try_from(n).ok())
        .filter(|&n| n > 0);
    let is_video = stream_type == "video";
    StreamDetails {
        bit_rate,
        sample_rate,
        pixel_format: if is_video { text("pix_fmt") } else { None },
        // ffprobe reports -99 when the level is unknown.
        codec_level: if is_video {
            stream
                .get("level")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .filter(|&n| n > 0)
        } else {
            None
        },
        aspect_ratio: if is_video {
            text("display_aspect_ratio")
                .filter(|r| r != "0:1")
                .or_else(|| reduced_ratio(width?, height?))
        } else {
            None
        },
        color_space: if is_video { text("color_space") } else { None },
        color_primaries: if is_video {
            text("color_primaries")
        } else {
            None
        },
        is_interlaced: is_video
            && matches!(
                stream.get("field_order").and_then(Value::as_str),
                Some("tt" | "bb" | "tb" | "bt")
            ),
    }
}

/// `width:height` reduced by their greatest common divisor (`3840x2160` -> `16:9`).
fn reduced_ratio(width: i32, height: i32) -> Option<String> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let (mut a, mut b) = (width, height);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some(format!("{}:{}", width / a, height / a))
}

fn normalize_bcp47_lang(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chi" | "zho" | "zh" | "chs" | "cht" | "cmn" => "zh".to_owned(),
        "eng" | "en" => "en".to_owned(),
        "jpn" | "ja" => "ja".to_owned(),
        "kor" | "ko" => "ko".to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn normalizes_ffprobe_streams_and_degrades_gracefully_when_missing() {
        let sample = json!({
            "format": {
                "format_name": "matroska,webm",
                "duration": "7412.500",
                "bit_rate": "24500000"
            },
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 3840,
                    "height": 2160,
                    "avg_frame_rate": "24000/1001",
                    "pix_fmt": "yuv420p10le",
                    "color_transfer": "smpte2084",
                    "side_data_list": [{ "dv_profile": 8 }],
                    "disposition": { "default": 1, "forced": 0 }
                },
                {
                    "index": 1,
                    "codec_type": "audio",
                    "codec_name": "truehd",
                    "profile": "Dolby TrueHD + Dolby Atmos",
                    "channels": 8,
                    "channel_layout": "7.1",
                    "tags": { "language": "eng", "title": "English TrueHD Atmos" },
                    "disposition": { "default": 1, "forced": 0 }
                },
                {
                    "index": 2,
                    "codec_type": "subtitle",
                    "codec_name": "ass",
                    "tags": { "language": "chi", "title": "特效中字" },
                    "disposition": { "default": 1, "forced": 0 }
                },
                {
                    "index": 3,
                    "codec_type": "subtitle",
                    "codec_name": "hdmv_pgs_subtitle",
                    "tags": { "language": "eng" },
                    "disposition": { "default": 0, "forced": 0 }
                }
            ],
            "chapters": [{ "id": 0, "start_time": "0.000", "end_time": "120.000" }]
        });

        let parsed = parse_ffprobe_json(&sample).expect("parse sample");
        assert_eq!(parsed.duration_ms, Some(7_412_500));
        assert_eq!(parsed.streams.len(), 4);
        assert_eq!(parsed.streams[0].dv_profile, Some(8));
        assert_eq!(parsed.streams[0].dynamic_range.as_deref(), Some("DV HDR10"));
        assert_eq!(parsed.streams[0].bit_depth, Some(10));
        assert_eq!(parsed.streams[1].language.as_deref(), Some("en"));
        assert!(parsed.streams[2].is_text_subtitle);
        assert!(!parsed.streams[3].is_text_subtitle);
        assert_eq!(parsed.spec_patch["resolution"], "2160p");
        assert_eq!(parsed.spec_patch["bit_depth"], "10bit");
        assert_eq!(parsed.spec_patch["audio_codec"], "TrueHD.Atmos");
        assert_eq!(parsed.spec_patch["audio_channels"], "7.1");

        let runner = MediaProbeRunner {
            slots: Arc::new(Semaphore::new(2)),
            ffprobe_bin: "meridian_nonexistent_ffprobe_bin_xyz".to_owned(),
            native_enabled: false,
        };
        assert!(!runner.is_available().await);
        let err = runner
            .run_ffprobe_json("/tmp/nonexistent.mkv", PROBE_HARD_TIMEOUT)
            .await
            .expect_err("missing ffprobe must degrade cleanly");
        assert!(matches!(err, MediaError::FfprobeNotFound));
    }

    #[test]
    fn disc_results_keep_finer_file_name_tags() {
        let existing = json!({"audio_codec": "TrueHD.Atmos", "dynamic_range": "DV HDR10"});
        let mut patch =
            json!({"audio_codec": "TrueHD", "dynamic_range": "HDR10", "resolution": "2160p"});
        keep_name_detail(&existing, &mut patch);
        assert_eq!(patch, json!({"resolution": "2160p"}));

        let mut patch = json!({"audio_codec": "DTS-HD.MA", "dynamic_range": "DV HDR10"});
        keep_name_detail(
            &json!({"audio_codec": "DTS:X", "dynamic_range": "HDR10"}),
            &mut patch,
        );
        assert_eq!(patch, json!({"dynamic_range": "DV HDR10"}));

        let mut patch = json!({"audio_codec": "DDP"});
        keep_name_detail(&json!({"audio_codec": "AAC"}), &mut patch);
        assert_eq!(patch, json!({"audio_codec": "DDP"}));

        assert!(is_disc_image("Avatar.2009.UHD.BluRay.ISO"));
        assert!(!is_disc_image("Avatar.2009.mkv"));
        assert!(!is_disc_json(&json!({"format": {"format_name": "mpegts"}})));
    }

    #[test]
    fn native_probe_filters_unsupported_extensions_and_advanced_names() {
        assert!(native_candidate("clip.MP4"));
        for name in [
            "clip.ts",
            "clip.HDR10+.mkv",
            "clip.DoVi.mp4",
            "clip.DV.mov",
            "clip.10bit.mkv",
        ] {
            assert!(!native_candidate(name), "{name}");
        }
    }

    #[tokio::test]
    #[ignore = "requires generated media and same-build ffprobe baselines in MERIDIAN_PROBE_FIXTURE_DIR"]
    async fn native_matches_real_ffprobe_fixtures() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("MERIDIAN_PROBE_FIXTURE_DIR").expect("fixture dir"),
        );
        for name in ["native-faststart.mp4", "native-tail.mp4"] {
            let input = dir.join(name);
            let mut reader = AsyncRangeReader::local(input.to_str().unwrap())
                .await
                .unwrap();
            let native = probe_native(&mut reader, name)
                .await
                .unwrap_or_else(|reason| panic!("{name}: {reason}"));
            let baseline = std::fs::read(dir.join(format!("{name}.json"))).unwrap();
            let ffprobe: Value = serde_json::from_slice(&baseline).unwrap();
            let native = serde_json::to_value(parse_ffprobe_json(&native).unwrap()).unwrap();
            let ffprobe = serde_json::to_value(parse_ffprobe_json(&ffprobe).unwrap()).unwrap();
            assert_eq!(native, ffprobe, "{name}");
        }
        for name in ["native-sdr.mkv", "native-sdr.webm"] {
            let path = dir.join(name);
            let mut reader = AsyncRangeReader::local(path.to_str().unwrap())
                .await
                .unwrap();
            assert!(!native_candidate(name));
            assert_eq!(
                probe_native(&mut reader, name).await.unwrap_err(),
                "unsupported native container"
            );
        }
    }

    #[test]
    fn stream_details_read_bitrate_aspect_and_color() {
        let video = json!({
            "codec_type": "video", "width": 3840, "height": 1600, "pix_fmt": "yuv420p10le",
            "level": 153, "color_space": "bt2020nc", "color_primaries": "bt2020",
            "field_order": "progressive", "tags": { "BPS-eng": "58231004" }
        });
        let d = parse_stream_details(&video, "video", Some(3840), Some(1600));
        assert_eq!(d.bit_rate, Some(58_231_004));
        assert_eq!(d.aspect_ratio.as_deref(), Some("12:5"));
        assert_eq!(d.codec_level, Some(153));
        assert_eq!(d.pixel_format.as_deref(), Some("yuv420p10le"));
        assert_eq!(d.color_primaries.as_deref(), Some("bt2020"));
        assert!(!d.is_interlaced);

        let probed_dar =
            json!({ "display_aspect_ratio": "16:9", "level": -99, "field_order": "tt" });
        let d = parse_stream_details(&probed_dar, "video", Some(1440), Some(1080));
        assert_eq!(d.aspect_ratio.as_deref(), Some("16:9"));
        assert_eq!(d.codec_level, None);
        assert!(d.is_interlaced);

        let audio = json!({ "bit_rate": "640000", "sample_rate": "48000", "pix_fmt": "x" });
        let d = parse_stream_details(&audio, "audio", None, None);
        assert_eq!((d.bit_rate, d.sample_rate), (Some(640_000), Some(48_000)));
        assert_eq!(d.pixel_format, None);
    }

    #[test]
    fn parses_dtsx_hra_and_audio_channels_from_fallback_layouts() {
        assert_eq!(format_audio_codec("dts", Some("DTS:X")), "DTS:X");
        assert_eq!(format_audio_codec("dts", Some("DTS-HD HRA")), "DTS-HD.HRA");
        assert_eq!(
            format_audio_channels(Some("5.1(side)"), Some(6)).as_deref(),
            Some("5.1")
        );
        assert_eq!(
            format_audio_channels(Some("stereo"), Some(2)).as_deref(),
            Some("2.0")
        );
        assert_eq!(format_audio_channels(None, Some(8)).as_deref(), Some("7.1"));
        assert_eq!(format_audio_channels(None, Some(1)).as_deref(), Some("1.0"));
    }
}
