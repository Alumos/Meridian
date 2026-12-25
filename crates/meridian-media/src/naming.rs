//! Classify directory matching, `MiniJinja` path rendering, and quality washing evaluation (`DOC-01B` & `DOC-08`).

use std::sync::LazyLock;

use meridian_db::LibraryRecord;
use minijinja::{Environment, Value as MjValue};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::MediaError;
use crate::recognize::types::MediaSpecTags;

static EMPTY_PARENS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(\s*\)|\[\s*\]|\{\s*\}").expect("valid empty parens regex"));
static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s{2,}").expect("valid space regex"));

/// Context passed into the active `naming.*` `MiniJinja` templates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamingContext {
    pub title: String,
    pub year: Option<u16>,
    pub tmdb_id: u64,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub episode_title: Option<String>,
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub dynamic_range: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub subtitle_tag: Option<String>,
    pub edition: Option<String>,
    pub release_group: Option<String>,
}

/// Rendered relative folder segments and sanitized file stem (without container extension).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedNaming {
    pub folder_segments: Vec<String>,
    pub file_stem: String,
    pub relative_path: String,
}

/// Quality washing evaluation result derived from `washing.*` preset config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WashingEvaluation {
    pub score: i32,
    pub excluded: bool,
    pub excluded_reason: Option<String>,
    pub meets_min_accept: bool,
    pub stop_upgrade_score: i32,
    pub min_upgrade_delta: i32,
}

/// Evaluates the active `classify.*` preset JSON to determine target subdirectory (e.g. `电影/华语电影`).
#[must_use]
pub fn evaluate_classify_subdir(
    classify_config: &Value,
    media_kind: &str,
    genre_ids: &[i32],
    origin_countries: &[String],
) -> String {
    if let Some(rules) = classify_config.get("rules").and_then(Value::as_array) {
        for rule in rules {
            let Some(when) = rule.get("when") else {
                continue;
            };
            if classify_rule_matches(when, media_kind, genre_ids, origin_countries)
                && let Some(dir) = rule.get("target_dir").and_then(Value::as_str)
                && !dir.trim().is_empty()
            {
                return dir.trim().trim_matches('/').to_owned();
            }
        }
    }

    classify_config
        .get("fallback")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未分类影视")
        .to_owned()
}

fn classify_rule_matches(
    when: &Value,
    media_kind: &str,
    genre_ids: &[i32],
    origin_countries: &[String],
) -> bool {
    if let Some(kinds) = when.get("media_kind").and_then(Value::as_array) {
        let matched = kinds
            .iter()
            .filter_map(Value::as_str)
            .any(|k| k.eq_ignore_ascii_case(media_kind));
        if !matched {
            return false;
        }
    }

    if let Some(genres) = when.get("genre_ids_any").and_then(Value::as_array) {
        let matched = genres
            .iter()
            .filter_map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()))
            .any(|g| genre_ids.contains(&g));
        if !matched {
            return false;
        }
    }

    if let Some(countries) = when.get("origin_countries_any").and_then(Value::as_array) {
        let matched = countries
            .iter()
            .filter_map(Value::as_str)
            .any(|c| origin_countries.iter().any(|oc| oc.eq_ignore_ascii_case(c)));
        if !matched {
            return false;
        }
    }

    true
}

/// Picks the best matching library row for a classified subdirectory and `media_kind`.
#[must_use]
pub fn select_target_library<'a>(
    libraries: &'a [LibraryRecord],
    classify_subdir: &str,
    media_kind: &str,
) -> Option<&'a LibraryRecord> {
    let tail_name = classify_subdir
        .rsplit('/')
        .next()
        .unwrap_or(classify_subdir)
        .trim();

    libraries
        .iter()
        .find(|lib| {
            lib.root_path
                .trim_end_matches('/')
                .ends_with(classify_subdir)
                || lib.name.trim() == tail_name
                || lib.name.trim() == classify_subdir
        })
        .or_else(|| libraries.iter().find(|lib| lib.media_kind == media_kind))
        .or_else(|| libraries.first())
}

#[derive(Clone)]
pub(crate) struct CompiledNamingTemplates {
    movie_dir: CompiledTemplate,
    movie_file: CompiledTemplate,
    series_dir: CompiledTemplate,
    season_dir: CompiledTemplate,
    episode_file: CompiledTemplate,
}

type CompiledTemplate = Result<Environment<'static>, String>;

impl CompiledNamingTemplates {
    pub(crate) fn new(config: &Value) -> Self {
        let template = |key: &str, fallback: &str| {
            let mut env = Environment::new();
            env.add_filter("compact_join", compact_join_filter);
            let src = config.get(key).and_then(Value::as_str).unwrap_or(fallback);
            env.add_template_owned("<string>", src.to_owned())
                .map(|()| env)
                .map_err(|err| format!("模板语法错误: {err}"))
        };
        let dir = "{{ title }} ({{ year }}) [tmdbid={{ tmdb_id }}]";
        Self {
            movie_dir: template("movie_dir", dir),
            movie_file: template(
                "movie_file",
                "{{ title }} ({{ year }}) - {{ [resolution, dynamic_range, video_codec] | compact_join('.') }}",
            ),
            series_dir: template("series_dir", dir),
            season_dir: template("season_dir", "Season {{ season_pad }}"),
            episode_file: template(
                "episode_file",
                "{{ title }} - S{{ season_pad }}E{{ episode_pad }}",
            ),
        }
    }

    pub(crate) fn render(
        &self,
        is_series: bool,
        ctx: &NamingContext,
    ) -> Result<RenderedNaming, MediaError> {
        let season_num = ctx.season.unwrap_or(1);
        let ep_num = ctx.episode.unwrap_or(1);
        let season_pad = format!("{season_num:02}");
        let episode_pad = format!("{ep_num:02}");

        let mj_ctx = serde_json::json!({
            "title": sanitize_path_segment(&ctx.title),
            "year": ctx.year,
            "tmdb_id": ctx.tmdb_id,
            "season": season_num,
            "season_pad": season_pad,
            "episode": ep_num,
            "episode_pad": episode_pad,
            "episode_title": ctx.episode_title.as_deref().map(sanitize_path_segment),
            "resolution": ctx.resolution,
            "source": ctx.source,
            "dynamic_range": ctx.dynamic_range,
            "video_codec": ctx.video_codec,
            "audio_codec": ctx.audio_codec,
            "subtitle_tag": ctx.subtitle_tag,
            "edition": ctx.edition,
            "release_group": ctx.release_group,
        });

        if is_series {
            let series_dir = sanitize_path_segment(&render_single(&self.series_dir, &mj_ctx)?);
            let season_dir = sanitize_path_segment(&render_single(&self.season_dir, &mj_ctx)?);
            let file_stem = sanitize_file_stem(&render_single(&self.episode_file, &mj_ctx)?);

            let relative_path = format!("{series_dir}/{season_dir}/{file_stem}");
            Ok(RenderedNaming {
                folder_segments: vec![series_dir, season_dir],
                file_stem,
                relative_path,
            })
        } else {
            let movie_dir = sanitize_path_segment(&render_single(&self.movie_dir, &mj_ctx)?);
            let file_stem = sanitize_file_stem(&render_single(&self.movie_file, &mj_ctx)?);

            let relative_path = format!("{movie_dir}/{file_stem}");
            Ok(RenderedNaming {
                folder_segments: vec![movie_dir],
                file_stem,
                relative_path,
            })
        }
    }
}

/// Evaluates washing score and upgrade/exclusion thresholds against `washing.*` preset config.
#[must_use]
pub fn compute_washing_score(
    washing_config: &Value,
    original_name: &str,
    tags: &MediaSpecTags,
) -> WashingEvaluation {
    let threshold = |key: &str, fallback: i32| {
        washing_config
            .get(key)
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(fallback)
    };
    let min_accept = threshold("min_accept_score", 200);
    let stop_upgrade = threshold("stop_upgrade_score", 620);
    let min_delta = threshold("min_upgrade_delta", 80);

    let upper_name = original_name.to_ascii_uppercase();
    if let Some(excludes) = washing_config
        .get("exclude_patterns")
        .and_then(Value::as_array)
    {
        for pat in excludes.iter().filter_map(Value::as_str) {
            let p_upper = pat.trim().to_ascii_uppercase();
            if !p_upper.is_empty()
                && upper_name
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|tok| tok == p_upper)
            {
                return WashingEvaluation {
                    score: 0,
                    excluded: true,
                    excluded_reason: Some(format!("命中洗版排除词：{pat}")),
                    meets_min_accept: false,
                    stop_upgrade_score: stop_upgrade,
                    min_upgrade_delta: min_delta,
                };
            }
        }
    }

    let mut score = 0_i32;

    if let Some(res) = tags.resolution.as_deref() {
        let key = res.to_ascii_lowercase();
        score += weight_lookup(washing_config, "resolution_weights", &key);
    }
    if let Some(src) = tags.source.as_deref() {
        let key = src.to_ascii_lowercase().replace('-', "_");
        score += weight_lookup(washing_config, "source_weights", &key);
    }
    if let Some(dr) = tags.dynamic_range.as_deref() {
        let dr_low = dr.to_ascii_lowercase();
        let key = if dr_low.contains("dv") {
            "dv"
        } else if dr_low.contains("hdr10+") {
            "hdr10_plus"
        } else if dr_low.contains("hdr") {
            "hdr10"
        } else {
            "sdr"
        };
        score += weight_lookup(washing_config, "dynamic_range_weights", key);
    }
    if let Some(audio) = tags.audio_codec.as_deref() {
        let a_low = audio.to_ascii_lowercase();
        let key = if a_low.contains("truehd") {
            "truehd_atmos"
        } else if a_low.contains("dts") {
            "dts_hd"
        } else {
            "ddp"
        };
        score += weight_lookup(washing_config, "audio_weights", key);
    }
    if let Some(sub) = tags.subtitle_tag.as_deref() {
        let key = if sub.contains("特效") {
            "ass_zh"
        } else if sub.contains("中") {
            "zh"
        } else {
            "none"
        };
        score += weight_lookup(washing_config, "subtitle_weights", key);
    }

    WashingEvaluation {
        score,
        excluded: false,
        excluded_reason: None,
        meets_min_accept: score >= min_accept,
        stop_upgrade_score: stop_upgrade,
        min_upgrade_delta: min_delta,
    }
}

/// Outcome of comparing a candidate release against the version already held for the same slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeVerdict {
    /// Nothing is held for the slot yet.
    New,
    /// The candidate beats the held version by at least `min_upgrade_delta`.
    Upgrade,
    /// The candidate hits a washing exclusion word.
    Excluded,
    /// The held version is manually locked.
    Locked,
    /// The held version already reached `stop_upgrade_score`.
    StopReached,
    /// The candidate does not beat the held version by `min_upgrade_delta`.
    NotBetter,
}

impl UpgradeVerdict {
    /// Whether the candidate should be acquired / ingested.
    #[must_use]
    pub const fn admits(self) -> bool {
        matches!(self, Self::New | Self::Upgrade)
    }
}

/// Decides whether `candidate` should replace a held version (`(score, manual_locked)`).
///
/// This is the single washing gate shared by ingest, acquisition precheck and stock recompute.
#[must_use]
pub fn decide_upgrade(candidate: &WashingEvaluation, held: Option<(i32, bool)>) -> UpgradeVerdict {
    if candidate.excluded {
        return UpgradeVerdict::Excluded;
    }
    let Some((held_score, locked)) = held else {
        return UpgradeVerdict::New;
    };
    if locked {
        UpgradeVerdict::Locked
    } else if held_score >= candidate.stop_upgrade_score {
        UpgradeVerdict::StopReached
    } else if candidate.score < held_score.saturating_add(candidate.min_upgrade_delta) {
        UpgradeVerdict::NotBetter
    } else {
        UpgradeVerdict::Upgrade
    }
}

fn weight_lookup(config: &Value, map_key: &str, item_key: &str) -> i32 {
    config
        .get(map_key)
        .and_then(|m| m.get(item_key))
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0)
}

fn render_single(template: &CompiledTemplate, ctx: &Value) -> Result<String, MediaError> {
    let env = template
        .as_ref()
        .map_err(|message| MediaError::NamingTemplate(message.clone()))?;
    let compiled = env
        .get_template("<string>")
        .map_err(|err| MediaError::NamingTemplate(format!("模板语法错误: {err}")))?;
    compiled
        .render(minijinja::value::Serde(ctx))
        .map_err(|err| MediaError::NamingTemplate(format!("模板渲染失败: {err}")))
}

fn compact_join_filter(values: Vec<MjValue>, sep: Option<String>) -> String {
    let separator = sep.unwrap_or_else(|| ".".to_owned());
    let parts: Vec<String> = values
        .into_iter()
        .filter_map(|v| {
            if v.is_none() || v.is_undefined() {
                None
            } else {
                let s = v.to_string();
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed == "none" {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            }
        })
        .collect();
    parts.join(&separator)
}

pub(crate) fn sanitize_path_segment(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            other => other,
        })
        .collect();
    let no_empty = EMPTY_PARENS_RE.replace_all(&replaced, "");
    MULTI_SPACE_RE
        .replace_all(&no_empty, " ")
        .trim()
        .trim_matches('.')
        .to_owned()
}

pub(crate) fn sanitize_file_stem(raw: &str) -> String {
    let base = sanitize_path_segment(raw);
    base.trim_end_matches(|c: char| c.is_whitespace() || c == '-' || c == '.')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use meridian_core::find_official_preset;
    use serde_json::json;

    use super::*;

    #[test]
    fn renders_presets_and_evaluates_12_split_classify_and_washing() {
        let classify = find_official_preset("classify.zh_12_standard")
            .expect("classify preset")
            .config;
        assert_eq!(
            evaluate_classify_subdir(&classify, "movie", &[878], &["CN".into()]),
            "电影/华语电影"
        );
        assert_eq!(
            evaluate_classify_subdir(&classify, "anime", &[16], &["JP".into()]),
            "动画/日番"
        );
        assert_eq!(
            evaluate_classify_subdir(&classify, "movie", &[16, 12], &["JP".into()]),
            "电影/动画电影"
        );

        let naming = find_official_preset("naming.emby_standard")
            .expect("naming preset")
            .config;
        let rendered = CompiledNamingTemplates::new(&naming)
            .render(
                false,
                &NamingContext {
                    title: "流浪地球2".into(),
                    year: Some(2023),
                    tmdb_id: 842_675,
                    season: None,
                    episode: None,
                    episode_title: None,
                    resolution: Some("2160p".into()),
                    source: None,
                    dynamic_range: Some("DV".into()),
                    video_codec: Some("HEVC".into()),
                    audio_codec: None,
                    subtitle_tag: None,
                    edition: None,
                    release_group: None,
                },
            )
            .expect("render movie");
        assert_eq!(
            rendered.folder_segments,
            vec!["流浪地球2 (2023) [tmdbid=842675]".to_owned()]
        );
        assert_eq!(rendered.file_stem, "流浪地球2 (2023) - 2160p.DV.HEVC");

        let washing = find_official_preset("washing.4k_dv_enthusiast")
            .expect("washing preset")
            .config;
        let eval = compute_washing_score(
            &washing,
            "Movie.2024.2160p.Remux.DV.TrueHD.Atmos.mkv",
            &MediaSpecTags {
                resolution: Some("2160p".into()),
                source: Some("Remux".into()),
                dynamic_range: Some("DV".into()),
                video_codec: Some("HEVC".into()),
                audio_codec: Some("TrueHD.Atmos".into()),
                subtitle_tag: Some("特效中字".into()),
                edition: None,
                release_group: None,
            },
        );
        assert!(!eval.excluded);
        assert!(eval.score >= eval.stop_upgrade_score);
    }

    #[test]
    fn upgrade_gate_follows_lock_stop_and_delta() {
        let cfg = json!({"stop_upgrade_score": 620, "min_upgrade_delta": 70, "exclude_patterns": ["CAM"]});
        let candidate = WashingEvaluation {
            score: 500,
            ..compute_washing_score(&cfg, "x.mkv", &MediaSpecTags::default())
        };
        assert_eq!(candidate.stop_upgrade_score, 620);
        assert_eq!(decide_upgrade(&candidate, None), UpgradeVerdict::New);
        assert_eq!(
            decide_upgrade(&candidate, Some((100, true))),
            UpgradeVerdict::Locked
        );
        assert_eq!(
            decide_upgrade(&candidate, Some((620, false))),
            UpgradeVerdict::StopReached
        );
        assert_eq!(
            decide_upgrade(&candidate, Some((431, false))),
            UpgradeVerdict::NotBetter
        );
        assert_eq!(
            decide_upgrade(&candidate, Some((430, false))),
            UpgradeVerdict::Upgrade
        );
        assert!(UpgradeVerdict::Upgrade.admits() && !UpgradeVerdict::NotBetter.admits());

        let cam = compute_washing_score(&cfg, "Movie.2024.CAM.mkv", &MediaSpecTags::default());
        assert!(cam.excluded);
        assert_eq!((cam.stop_upgrade_score, cam.min_upgrade_delta), (620, 70));
        assert_eq!(decide_upgrade(&cam, None), UpgradeVerdict::Excluded);
    }
}
