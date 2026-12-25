//! Simplified Chinese subtitle fill: the one pipeline every translated subtitle comes
//! from, run per title from the library preview (an Outbox job) or per video when the Web
//! Cinema's AI track is picked ([`fill_file`]).
//!
//! For each video:
//! 1. [`precheck`] on what the database knows skips videos that have Chinese or nothing
//!    to make it from, without touching storage.
//! 2. The readable sidecars are read; the best one is the source. Without one, the
//!    embedded Matroska text track is read in full ([`crate::embedded_subtitle`]).
//! 3. The source's text decides what it needs ([`SourceKind`]): Chinese is left alone,
//!    Traditional Chinese is converted and anything else translated, both through the
//!    first enabled `subtitle-translate` plugin, distinct lines only, in batches.
//! 4. The result is stored as the video's generated subtitle in the database.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt as _;
use meridian_db::{
    EmbeddedSubtitleTag, GeneratedSubtitle, MediaSubtitleRecord, PlayableFileInfo, PlaybackRepo,
    PluginInstanceRecord, SubtitleFillTarget, SubtitleRepo,
};
use meridian_media::TaskProgress;
use meridian_media::subtitle_fill::{
    EmbeddedView, LABEL_CONVERTED, LABEL_TRANSLATED, ParsedSubtitle, SidecarView, Sniffed,
    SourceKind, batches, choose_sidecar, generated_file_name, is_matroska, pick_embedded, precheck,
    sniff_texts,
};
use meridian_plugin_host::{PluginHostError, SubtitleBatch};
use meridian_plugin_sdk::PluginCapability;
use serde::Serialize;
use serde_json::json;
use tokio::sync::watch;
use uuid::Uuid;

use crate::embedded_subtitle;
use crate::state::AppState;
use crate::subtitles::{readable, subtitle_text};

/// Batches of one file sent to the plugin at the same time, unless its `concurrency`
/// setting says otherwise (up to [`MAX_CONCURRENCY`]).
const DEFAULT_CONCURRENCY: usize = 3;
const MAX_CONCURRENCY: usize = 8;
/// Source lines given as context before each batch.
const CONTEXT_LINES: usize = 3;
const ATTEMPTS: u32 = 3;

/// What one fill job did.
#[derive(Debug, Default, Serialize)]
pub struct SubtitleFillReport {
    pub converted: usize,
    pub translated: usize,
    /// `S01E02：reason` per skipped video.
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
}

enum Outcome {
    Converted,
    Translated,
    Skipped(&'static str),
}

/// Whether a plugin able to fill subtitles is enabled.
pub async fn plugin_ready(state: &AppState) -> bool {
    state
        .plugin_runtime
        .enabled_with(PluginCapability::SubtitleTranslate)
        .await
        .is_ok_and(|list| !list.is_empty())
}

async fn first_plugin(state: &AppState) -> Result<PluginInstanceRecord, String> {
    state
        .plugin_runtime
        .enabled_with(PluginCapability::SubtitleTranslate)
        .await
        .map_err(|err| err.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| "请先在插件中心安装并开启字幕翻译插件".to_owned())
}

/// Fills one video's missing Simplified Chinese subtitle; `Ok(Some(reason))` when it was
/// skipped.
///
/// # Errors
/// User-facing text when the video or its subtitles cannot be read or translated.
pub async fn fill_file(state: &AppState, media_file_id: Uuid) -> Result<Option<String>, String> {
    let plugin = first_plugin(state).await?;
    let pool = state.db.pool();
    let db = |err: meridian_db::DbError| err.to_string();
    let file = PlaybackRepo::get_playable_file(pool, media_file_id)
        .await
        .map_err(db)?
        .ok_or("视频文件已不存在")?;
    let target = SubtitleRepo::list_fill_targets(pool, file.media_item_id)
        .await
        .map_err(db)?
        .into_iter()
        .find(|t| t.media_file_id == media_file_id)
        .ok_or("视频文件已不存在")?;
    let tags = SubtitleRepo::embedded_tags(pool, &[media_file_id])
        .await
        .map_err(db)?;
    let subs = SubtitleRepo::list_for_file(pool, media_file_id)
        .await
        .map_err(db)?;
    let label = video_label(&target);
    let progress = watch::Sender::new(TaskProgress::default());
    let cancel = AtomicBool::new(false);
    let job = FileJob {
        state,
        plugin: &plugin,
        target: &target,
        label: &label,
        progress: &progress,
        cancel: &cancel,
        done: 0,
        total: 1,
    };
    Ok(match job.fill(&subs, &tags).await? {
        Outcome::Skipped(reason) => Some(reason.to_owned()),
        Outcome::Converted | Outcome::Translated => None,
    })
}

/// Fills missing Simplified Chinese subtitles of every current video of `item_id`.
pub async fn run(
    state: &AppState,
    item_id: Uuid,
    progress: &watch::Sender<TaskProgress>,
    cancel: &AtomicBool,
) -> Result<SubtitleFillReport, String> {
    let plugin = first_plugin(state).await?;
    let pool = state.db.pool();
    let db = |err: meridian_db::DbError| err.to_string();
    let targets = SubtitleRepo::list_fill_targets(pool, item_id)
        .await
        .map_err(db)?;
    if targets.is_empty() {
        return Err("这部作品没有可用的视频文件".to_owned());
    }
    let ids: Vec<Uuid> = targets.iter().map(|t| t.media_file_id).collect();
    let mut embedded: HashMap<Uuid, Vec<EmbeddedSubtitleTag>> = HashMap::new();
    for tag in SubtitleRepo::embedded_tags(pool, &ids).await.map_err(db)? {
        embedded.entry(tag.media_file_id).or_default().push(tag);
    }
    let mut sidecars: HashMap<Uuid, Vec<MediaSubtitleRecord>> = HashMap::new();
    for sub in SubtitleRepo::list_for_files(pool, &ids).await.map_err(db)? {
        sidecars.entry(sub.media_file_id).or_default().push(sub);
    }

    let mut report = SubtitleFillReport::default();
    let total = targets.len();
    for (done, target) in targets.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let label = video_label(target);
        progress.send_replace(TaskProgress {
            done,
            total,
            current: Some(label.clone()),
        });
        let file = FileJob {
            state,
            plugin: &plugin,
            target,
            label: &label,
            progress,
            cancel,
            done,
            total,
        };
        let subs = sidecars
            .get(&target.media_file_id)
            .map_or(&[][..], Vec::as_slice);
        let streams = embedded
            .get(&target.media_file_id)
            .map_or(&[][..], Vec::as_slice);
        let outcome = file.fill(subs, streams).await;
        match outcome {
            Ok(Outcome::Converted) => report.converted += 1,
            Ok(Outcome::Translated) => report.translated += 1,
            Ok(Outcome::Skipped(reason)) => report.skipped.push(format!("{label}：{reason}")),
            Err(_) if cancel.load(Ordering::Relaxed) => break,
            Err(err) => report.failed.push(format!("{label}：{err}")),
        }
    }
    progress.send_replace(TaskProgress {
        done: total,
        total,
        current: None,
    });
    Ok(report)
}

fn video_label(t: &SubtitleFillTarget) -> String {
    match (t.season_number, t.episode_number) {
        (Some(s), Some(e)) => format!("S{s:02}E{e:02}"),
        _ if t.media_kind == "movie" => "正片".to_owned(),
        _ => t
            .video_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&t.video_name)
            .to_owned(),
    }
}

struct FileJob<'a> {
    state: &'a AppState,
    plugin: &'a PluginInstanceRecord,
    target: &'a SubtitleFillTarget,
    label: &'a str,
    progress: &'a watch::Sender<TaskProgress>,
    cancel: &'a AtomicBool,
    done: usize,
    total: usize,
}

impl FileJob<'_> {
    async fn fill(
        &self,
        subs: &[MediaSubtitleRecord],
        tags: &[EmbeddedSubtitleTag],
    ) -> Result<Outcome, String> {
        let pool = self.state.db.pool();
        let file = PlaybackRepo::get_playable_file(pool, self.target.media_file_id)
            .await
            .map_err(|err| err.to_string())?
            .ok_or("视频文件已不存在")?;
        let subs: Vec<&MediaSubtitleRecord> = subs.iter().filter(|s| readable(&file, s)).collect();
        let matroska = is_matroska(&self.target.video_name);
        let embedded: Vec<EmbeddedView<'_>> = tags
            .iter()
            .map(|t| {
                EmbeddedView::from_stream(
                    &t.codec,
                    t.language.as_deref(),
                    t.title.as_deref(),
                    t.forced,
                    matroska,
                )
            })
            .collect();
        let languages: Vec<Option<&str>> = subs.iter().map(|s| s.language.as_deref()).collect();
        if let Some(reason) = precheck(&languages, &embedded) {
            return Ok(Outcome::Skipped(reason));
        }

        let (doc, kind) = match self.read_sidecars(&file, &subs).await? {
            Some(found) => found,
            None if pick_embedded(&embedded).is_some() => self.read_embedded(&file).await?,
            None => return Ok(Outcome::Skipped("没有可翻译的字幕")),
        };
        let (source_language, label) = match kind {
            SourceKind::Chinese => return Ok(Outcome::Skipped("已有中文字幕")),
            SourceKind::Traditional => ("zh-Hant".to_owned(), LABEL_CONVERTED),
            SourceKind::Foreign(lang) => (lang, LABEL_TRANSLATED),
        };
        let translations = self.translate(&doc, &source_language).await?;
        let content = doc.render(&translations);
        let format = doc.output_format();
        let file_name = generated_file_name(&self.target.video_name, format);
        SubtitleRepo::insert_generated(
            pool,
            self.target.media_file_id,
            &GeneratedSubtitle {
                file_name: &file_name,
                format,
                language: "zh-Hans",
                label,
                content: &content,
            },
        )
        .await
        .map_err(|err| err.to_string())?;
        if let Err(err) =
            SubtitleRepo::clear_translation_cache(pool, self.target.media_file_id).await
        {
            tracing::warn!(%err, "clearing translated subtitle lines failed");
        }
        export_beside_strm(self.state, &file, format, &content).await;
        Ok(if label == LABEL_CONVERTED {
            Outcome::Converted
        } else {
            Outcome::Translated
        })
    }

    /// Reads every readable sidecar and picks the source among them; `None` when there is
    /// none with text. A sidecar that fails to download may be the Chinese one, so that
    /// fails the video (to be tried again) rather than falling back to something else.
    async fn read_sidecars(
        &self,
        file: &PlayableFileInfo,
        subs: &[&MediaSubtitleRecord],
    ) -> Result<Option<(ParsedSubtitle, SourceKind)>, String> {
        let mut parsed = Vec::new();
        for sub in subs {
            let text = subtitle_text(self.state, file, sub)
                .await
                .map_err(|err| format!("读取外挂字幕失败：{err}"))?;
            if let Some(doc) = ParsedSubtitle::parse(&sub.format, &text) {
                let sniffed = sniff_texts(doc.texts());
                remember_language(self.state, sub, sniffed).await;
                parsed.push((sub.language.as_deref(), doc, sniffed));
            }
        }
        let views: Vec<SidecarView<'_>> = parsed
            .iter()
            .map(|(language, _, sniffed)| SidecarView {
                language: *language,
                sniffed: *sniffed,
            })
            .collect();
        Ok(choose_sidecar(&views).map(|(idx, kind)| (parsed.swap_remove(idx).1, kind)))
    }

    /// Reads the embedded text track [`crate::embedded_subtitle`] picks, in full.
    async fn read_embedded(
        &self,
        file: &PlayableFileInfo,
    ) -> Result<(ParsedSubtitle, SourceKind), String> {
        self.progress.send_replace(TaskProgress {
            done: self.done,
            total: self.total,
            current: Some(format!("{} · 读取内封字幕", self.label)),
        });
        let track = embedded_subtitle::extract(self.state, file).await?;
        let doc = ParsedSubtitle::parse(track.format, &track.text).ok_or("内封字幕是空的")?;
        // Judged by the text: an untagged track is often Chinese already.
        let kind = SourceKind::classify(sniff_texts(doc.texts()), Some(&track.language));
        Ok((doc, kind))
    }

    /// Translates the distinct lines of `doc`. Lines translated by an earlier run under the
    /// same plugin settings are reused, and each finished batch is kept at once, so a run
    /// that fails part way loses nothing it paid for.
    async fn translate(
        &self,
        doc: &ParsedSubtitle,
        source_language: &str,
    ) -> Result<HashMap<String, String>, String> {
        let pool = self.state.db.pool();
        let file_id = self.target.media_file_id;
        let variant = variant(self.plugin.id, &self.plugin.config_json, source_language);
        let units = doc.units();
        let cached: HashMap<String, String> =
            SubtitleRepo::cached_translations(pool, file_id, &variant)
                .await
                .map_err(|err| err.to_string())?
                .into_iter()
                .collect();
        let mut translations = HashMap::with_capacity(units.len());
        // Indexes into `units` of the lines still to translate.
        let mut pending = Vec::new();
        for (idx, unit) in units.iter().enumerate() {
            match cached.get(&line_hash(unit)) {
                Some(text) => {
                    translations.insert(unit.clone(), text.clone());
                }
                None => pending.push(idx),
            }
        }
        let todo: Vec<String> = pending.iter().map(|&idx| units[idx].clone()).collect();
        // Local conversion has no model behind it, so batches can be much larger.
        let ranges = if source_language == "zh-Hant" {
            batches(&todo, 400, 40_000)
        } else {
            batches(&todo, 40, 2_400)
        };
        let context = batch_context(self.target);
        let stop = AtomicBool::new(false);
        let jobs = ranges.into_iter().map(|range| {
            let first = pending[range.start];
            let batch = SubtitleBatch {
                source_language: source_language.to_owned(),
                context: context.clone(),
                preceding: units[first.saturating_sub(CONTEXT_LINES)..first].to_vec(),
                lines: todo[range.clone()].to_vec(),
            };
            let stop = &stop;
            async move {
                // After a failure, batches not started yet are left for the next run.
                if stop.load(Ordering::Relaxed) {
                    return (range, None);
                }
                (range, Some(self.translate_batch(batch).await))
            }
        });
        let mut stream = futures_util::stream::iter(jobs)
            .buffer_unordered(concurrency(&self.plugin.config_json));
        let mut failure = None;
        while let Some((range, result)) = stream.next().await {
            if self.cancel.load(Ordering::Relaxed) {
                return Err("已停止".to_owned());
            }
            let lines = match result {
                Some(Ok(lines)) => lines,
                Some(Err(err)) => {
                    stop.store(true, Ordering::Relaxed);
                    failure.get_or_insert(err);
                    continue;
                }
                None => continue,
            };
            let mut fresh = Vec::with_capacity(range.len());
            for (source, text) in todo[range].iter().zip(lines) {
                if !text.trim().is_empty() {
                    fresh.push((line_hash(source), text.clone()));
                    translations.insert(source.clone(), text);
                }
            }
            if let Err(err) =
                SubtitleRepo::cache_translations(pool, file_id, &variant, &fresh).await
            {
                tracing::warn!(%file_id, %err, "keeping translated subtitle lines failed");
            }
            self.progress.send_replace(TaskProgress {
                done: self.done,
                total: self.total,
                current: Some(format!(
                    "{} · {}/{} 句",
                    self.label,
                    translations.len(),
                    units.len()
                )),
            });
        }
        match failure {
            Some(err) => Err(format!(
                "{err}（已译 {}/{} 句已保存，重试时接着翻）",
                translations.len(),
                units.len()
            )),
            None => Ok(translations),
        }
    }

    /// Translates one batch, retrying timeouts and errors the plugin marks as retryable.
    async fn translate_batch(&self, batch: SubtitleBatch) -> Result<Vec<String>, String> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self
                .state
                .plugin_runtime
                .translate_subtitle_lines(self.plugin, batch.clone())
                .await
            {
                Ok(lines) => return Ok(lines),
                Err(err) if attempt < ATTEMPTS && retryable(&err) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err("已停止".to_owned());
                    }
                    tokio::time::sleep(Duration::from_secs(u64::from(attempt * attempt) * 3)).await;
                }
                Err(err) => return Err(err.to_string()),
            }
        }
    }
}

/// With the organizer's subtitle export on (as it checks: the export switch and its
/// subtitle option), writes the stored subtitle next to the video's `.strm`
/// as `{stem}.zh-CN.{format}`, for media servers that scan the `.strm` folder themselves.
/// Only `.strm` files under the `.strm` root are written beside; deleting the video removes
/// it with the other sidecars.
async fn export_beside_strm(
    state: &AppState,
    file: &PlayableFileInfo,
    format: &str,
    content: &str,
) {
    let paths = match state.media_pipeline.load_storage_paths().await {
        Ok(paths) if paths.external_export_enabled && paths.export_subtitles => paths,
        Ok(_) => return,
        Err(err) => {
            tracing::warn!(%err, "reading storage paths failed");
            return;
        }
    };
    let strm_path = std::path::Path::new(&file.local_or_strm_path);
    let root = paths.strm_root_dir.trim();
    let is_strm = strm_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("strm"));
    let Some(stem) = strm_path.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    if !is_strm || root.is_empty() || !strm_path.starts_with(root) {
        return;
    }
    let target = strm_path.with_file_name(format!("{stem}.zh-CN.{format}"));
    if let Err(err) = state
        .local_fs
        .atomic_write_if_changed(&target, content.as_bytes())
    {
        tracing::warn!(file_id = %file.media_file_id, %err, "writing subtitle beside .strm failed");
    }
}

/// Batches sent at the same time, from the plugin's `concurrency` setting (a number, or
/// the string its select stores).
fn concurrency(config: &serde_json::Value) -> usize {
    config
        .get("concurrency")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .and_then(|n| usize::try_from(n).ok())
        .map_or(DEFAULT_CONCURRENCY, |n| n.clamp(1, MAX_CONCURRENCY))
}

/// Fingerprint of what a cached line was translated with: the plugin instance, its
/// settings (concurrency aside, it does not change a line) and the source language.
fn variant(plugin_id: Uuid, config: &serde_json::Value, source_language: &str) -> String {
    let mut config = config.clone();
    if let Some(map) = config.as_object_mut() {
        map.remove("concurrency");
    }
    let key = json!([plugin_id, config, source_language]).to_string();
    meridian_plugin_host::sha256_hex(key.as_bytes())
}

fn line_hash(line: &str) -> String {
    meridian_plugin_host::sha256_hex(line.as_bytes())
}

/// Writes down the language a sidecar's text turned out to be in, when its name did not
/// say, so lists label it and later checks skip it without reading it again.
async fn remember_language(state: &AppState, sub: &MediaSubtitleRecord, sniffed: Sniffed) {
    if sub.language.is_some() {
        return;
    }
    let language = match sniffed {
        Sniffed::Hans => "zh-Hans",
        Sniffed::Hant => "zh-Hant",
        Sniffed::Chinese => "zh",
        Sniffed::Japanese => "ja",
        Sniffed::Korean => "ko",
        Sniffed::Other => return,
    };
    if let Err(err) = SubtitleRepo::set_language(state.db.pool(), sub.id, language).await {
        tracing::warn!(subtitle_id = %sub.id, %err, "recording subtitle language failed");
    }
}

/// What the plugin is told about the video being translated.
fn batch_context(t: &SubtitleFillTarget) -> serde_json::Value {
    json!({
        "title": t.title,
        "original_title": t.original_title,
        "year": t.release_year,
        "kind": t.media_kind,
        "season": t.season_number,
        "episode": t.episode_number,
        "episode_title": t.episode_title,
    })
}

const fn retryable(err: &PluginHostError) -> bool {
    matches!(
        err,
        PluginHostError::Timeout
            | PluginHostError::Plugin {
                retryable: true,
                ..
            }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrency_comes_from_the_plugin_setting() {
        assert_eq!(concurrency(&json!({})), DEFAULT_CONCURRENCY);
        assert_eq!(concurrency(&json!({"concurrency": "6"})), 6);
        assert_eq!(concurrency(&json!({"concurrency": 20})), MAX_CONCURRENCY);
        assert_eq!(concurrency(&json!({"concurrency": 0})), 1);
    }

    #[test]
    fn cached_lines_follow_model_settings_but_not_concurrency() {
        let id = Uuid::now_v7();
        let base = variant(id, &json!({"model": "a", "concurrency": "3"}), "en");
        assert_eq!(
            base,
            variant(id, &json!({"model": "a", "concurrency": "8"}), "en")
        );
        assert_ne!(base, variant(id, &json!({"model": "b"}), "en"));
        assert_ne!(
            base,
            variant(id, &json!({"model": "a", "bilingual": true}), "en")
        );
        assert_ne!(base, variant(id, &json!({"model": "a"}), "ja"));
    }
}
