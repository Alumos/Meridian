//! Official one-click presets, RFC 7396 JSON Merge Patch evaluator, and setup wizard matrix
//! aligned with `DOC-01` §4.3 and `DOC-01B`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

/// The four Meridian preset domains (`DOC-01B` & `preset_bindings.domain`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetDomain {
    Naming,
    Classify,
    Washing,
    P115Guard,
}

impl PresetDomain {
    /// Returns all four domains in stable UI display order.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::Naming, Self::Classify, Self::Washing, Self::P115Guard]
    }

    /// Returns the database string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Naming => "naming",
            Self::Classify => "classify",
            Self::Washing => "washing",
            Self::P115Guard => "p115_guard",
        }
    }

    /// Human-readable domain title.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Naming => "命名模板",
            Self::Classify => "分类目录",
            Self::Washing => "洗版优先级",
            Self::P115Guard => "115 风控护号",
        }
    }

    /// Short plain-language summary of what the domain controls.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Naming => "控制整理后电影与剧集的文件夹命名、分辨率及字幕后缀格式",
            Self::Classify => "控制影视如何按体裁、地区与类型自动归档到对应目录",
            Self::Washing => "控制资源评分标准、止洗阈值与防频繁换源分差门槛",
            Self::P115Guard => "控制 115 网盘读写速率、轮询周期与 429/403/911 熔断保护",
        }
    }
}

impl fmt::Display for PresetDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PresetDomain {
    type Err = PresetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "naming" => Ok(Self::Naming),
            "classify" => Ok(Self::Classify),
            "washing" => Ok(Self::Washing),
            "p115_guard" => Ok(Self::P115Guard),
            other => Err(PresetError::UnknownDomain(other.to_owned())),
        }
    }
}

/// Preset override inheritance mode (`DOC-01B` §1.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InheritanceMode {
    #[default]
    Linked,
    Detached,
}

impl InheritanceMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linked => "linked",
            Self::Detached => "detached",
        }
    }
}

impl FromStr for InheritanceMode {
    type Err = PresetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "linked" => Ok(Self::Linked),
            "detached" => Ok(Self::Detached),
            other => Err(PresetError::InvalidInheritanceMode(other.to_owned())),
        }
    }
}

/// Errors emitted when looking up, evaluating, or validating preset configurations.
#[derive(Debug, Error)]
pub enum PresetError {
    #[error("未知的预设域: {0}")]
    UnknownDomain(String),

    #[error("未知的继承模式: {0}")]
    InvalidInheritanceMode(String),

    #[error("未找到官方预设: {0}")]
    UnknownPresetId(String),

    #[error("预设 {preset_id} 不属于 {expected_domain} 域")]
    DomainMismatch {
        preset_id: String,
        expected_domain: String,
    },

    #[error("预设配置校验失败: {0}")]
    ValidationFailed(String),
}

/// Metadata and full default payload for a built-in official preset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialPreset {
    pub id: &'static str,
    pub version: &'static str,
    pub domain: PresetDomain,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub recommended_for: &'static str,
    pub highlights: Vec<&'static str>,
    pub config: Value,
}

/// Binding state needed to evaluate an effective configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetBindingSpec {
    pub domain: PresetDomain,
    pub preset_id: String,
    pub preset_version: String,
    pub inheritance_mode: InheritanceMode,
    pub override_patch: Value,
}

/// Looks up one of the 12 built-in official presets by `id`.
#[must_use]
pub fn find_official_preset(id: &str) -> Option<OfficialPreset> {
    official_preset_catalog()
        .into_iter()
        .find(|preset| preset.id == id)
}

/// Returns built-in official presets belonging to `domain`.
#[must_use]
pub fn official_presets_for_domain(domain: PresetDomain) -> Vec<OfficialPreset> {
    official_preset_catalog()
        .into_iter()
        .filter(|preset| preset.domain == domain)
        .collect()
}

/// Returns all 12 built-in official presets strictly aligned with `DOC-01B`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn official_preset_catalog() -> Vec<OfficialPreset> {
    vec![
        // ---- Domain A: Naming ----
        OfficialPreset {
            id: "naming.emby_standard",
            version: "1.0",
            domain: PresetDomain::Naming,
            title: "Emby / Jellyfin 标准规范",
            subtitle: "附带 [tmdbid=...] 精确识别锚点，适合多数媒体库与外部协同",
            recommended_for: "Emby / Jellyfin / 混合双模",
            highlights: vec!["自带 tmdbid 锚点", "Season 01 标准目录", "多版本后缀清晰"],
            config: json!({
                "movie_dir": "{{ title }} ({{ year }}) [tmdbid={{ tmdb_id }}]",
                "movie_file": "{{ title }} ({{ year }}) - {{ [resolution, dynamic_range, video_codec, edition] | compact_join('.') }}",
                "series_dir": "{{ title }} ({{ year }}) [tmdbid={{ tmdb_id }}]",
                "season_dir": "Season {{ season_pad }}",
                "episode_file": "{{ title }} - S{{ season_pad }}E{{ episode_pad }}{% if episode_title %} - {{ episode_title }}{% endif %} [{{ [resolution, dynamic_range, audio_codec] | compact_join(' ') }}]"
            }),
        },
        OfficialPreset {
            id: "naming.infuse_zh_friendly",
            version: "1.0",
            domain: PresetDomain::Naming,
            title: "Infuse 中文极简友好",
            subtitle: "目录清爽无技术括号，文件名突出分辨率、字幕与发布组",
            recommended_for: "Apple TV / Infuse / VidHub 直连",
            highlights: vec!["目录整洁直观", "突出中字标签", "Infuse 零误判"],
            config: json!({
                "movie_dir": "{{ title }} ({{ year }})",
                "movie_file": "{{ title }}.{{ year }}.{{ [resolution, dynamic_range, subtitle_tag, release_group] | compact_join('.') }}",
                "series_dir": "{{ title }} ({{ year }})",
                "season_dir": "Season {{ season_pad }}",
                "episode_file": "{{ title }}.S{{ season_pad }}E{{ episode_pad }}.{{ [resolution, subtitle_tag] | compact_join('.') }}"
            }),
        },
        OfficialPreset {
            id: "naming.anime_seasonal",
            version: "1.0",
            domain: PresetDomain::Naming,
            title: "动漫分季与字幕组规范",
            subtitle: "保留发布组与特效字幕标记，兼容番剧分季整理",
            recommended_for: "重度番剧/新番追更库",
            highlights: vec!["保留字幕组方括号", "突出特效中字", "tmdbid 防撞名"],
            config: json!({
                "movie_dir": "{{ title }} ({{ year }}) [tmdbid={{ tmdb_id }}]",
                "movie_file": "{{ title }} ({{ year }}) [{{ [resolution, video_codec, subtitle_tag, release_group] | compact_join('][') }}]",
                "series_dir": "{{ title }} ({{ year }}) [tmdbid={{ tmdb_id }}]",
                "season_dir": "Season {{ season_pad }}",
                "episode_file": "{{ title }} - S{{ season_pad }}E{{ episode_pad }}{% if episode_title %} - {{ episode_title }}{% endif %} [{{ [resolution, subtitle_tag, release_group] | compact_join(' ') }}]"
            }),
        },
        // ---- Domain B: Classify ----
        OfficialPreset {
            id: "classify.simple_two_way",
            version: "1.0",
            domain: PresetDomain::Classify,
            title: "影视极简三分法",
            subtitle: "按电影、剧集、动画三类归档，心智最轻、最适合开箱即用",
            recommended_for: "绝大多数家庭影音库",
            highlights: vec!["动画 / 电影 / 剧集", "零复杂子目录", "兜底其他影视"],
            config: json!({
                "rules": [
                    { "id": "anime", "target_dir": "动画", "when": { "media_kind": ["anime"] } },
                    { "id": "movie", "target_dir": "电影", "when": { "media_kind": ["movie"] } },
                    { "id": "tv", "target_dir": "剧集", "when": { "media_kind": ["tv"] } }
                ],
                "fallback": "其他影视"
            }),
        },
        OfficialPreset {
            id: "classify.region_genre_split",
            version: "1.0",
            domain: PresetDomain::Classify,
            title: "华语 · 欧美 · 日韩 · 动漫细分",
            subtitle: "按体裁与原产国自动分库，适合片源上千的大型收藏库",
            recommended_for: "大型媒体库 / 外部媒体服务器协同",
            highlights: vec![
                "纪录片独立分区",
                "华语 / 海外电影区分",
                "国产 / 日韩 / 欧美剧分流",
            ],
            config: json!({
                "rules": [
                    { "id": "doc", "target_dir": "纪录片", "when": { "genre_ids_any": [99] } },
                    { "id": "anime_series", "target_dir": "动画番剧", "when": { "media_kind": ["anime"] } },
                    { "id": "cn_movie", "target_dir": "电影/华语电影", "when": { "media_kind": ["movie"], "origin_countries_any": ["CN", "HK", "TW"] } },
                    { "id": "movie_other", "target_dir": "电影/海外电影", "when": { "media_kind": ["movie"] } },
                    { "id": "cn_tv", "target_dir": "剧集/国产剧", "when": { "media_kind": ["tv"], "origin_countries_any": ["CN", "HK", "TW"] } },
                    { "id": "jp_kr_tv", "target_dir": "剧集/日韩剧", "when": { "media_kind": ["tv"], "origin_countries_any": ["JP", "KR"] } },
                    { "id": "west_tv", "target_dir": "剧集/欧美剧", "when": { "media_kind": ["tv"] } }
                ],
                "fallback": "未分类影视"
            }),
        },
        OfficialPreset {
            id: "classify.anime_doc_dedicated",
            version: "1.0",
            domain: PresetDomain::Classify,
            title: "纪录片与动画剧场版独立库",
            subtitle: "将动画剧场版、连载番剧、纪录片与少儿内容拆分成清晰专题库",
            recommended_for: "亲子家庭 + 二次元双修",
            highlights: vec!["剧场版与番剧分离", "少儿合家欢专属目录", "纪录片独立管理"],
            config: json!({
                "rules": [
                    { "id": "anime_movie", "target_dir": "动画/剧场版", "when": { "media_kind": ["movie"], "genre_ids_any": [16] } },
                    { "id": "anime_tv", "target_dir": "动画/连载番剧", "when": { "media_kind": ["anime"] } },
                    { "id": "doc", "target_dir": "纪录片", "when": { "genre_ids_any": [99] } },
                    { "id": "kids", "target_dir": "少儿与合家欢", "when": { "genre_ids_any": [10762] } },
                    { "id": "movie", "target_dir": "电影", "when": { "media_kind": ["movie"] } },
                    { "id": "tv", "target_dir": "剧集", "when": { "media_kind": ["tv"] } }
                ],
                "fallback": "未分类影视"
            }),
        },
        OfficialPreset {
            id: "classify.zh_12_standard",
            version: "1.0",
            domain: PresetDomain::Classify,
            title: "中文影音 12 细分标准库",
            subtitle: "细化华语/外语/动画电影、国产/日韩/欧美剧、国漫/日番/欧美动漫与纪录片/少儿/综艺",
            recommended_for: "收藏级完整中文片库",
            highlights: vec![
                "12 个精准细分库",
                "国漫 / 日番 / 欧美动漫拆分",
                "纪录片 / 少儿 / 综艺独立成库",
            ],
            config: json!({
                "rules": [
                    { "id": "doc", "target_dir": "纪录片", "when": { "genre_ids_any": [99] } },
                    { "id": "kids", "target_dir": "少儿", "when": { "genre_ids_any": [10762] } },
                    { "id": "variety", "target_dir": "综艺", "when": { "media_kind": ["tv"], "genre_ids_any": [10764, 10767] } },
                    { "id": "anime_movie", "target_dir": "电影/动画电影", "when": { "media_kind": ["movie"], "genre_ids_any": [16] } },
                    { "id": "cn_movie", "target_dir": "电影/华语电影", "when": { "media_kind": ["movie"], "origin_countries_any": ["CN", "HK", "TW"] } },
                    { "id": "foreign_movie", "target_dir": "电影/外语电影", "when": { "media_kind": ["movie"] } },
                    { "id": "cn_anime", "target_dir": "动画/国漫", "when": { "media_kind": ["anime"], "origin_countries_any": ["CN", "HK", "TW"] } },
                    { "id": "jp_anime", "target_dir": "动画/日番", "when": { "media_kind": ["anime"], "origin_countries_any": ["JP"] } },
                    { "id": "west_anime", "target_dir": "动画/欧美动漫", "when": { "media_kind": ["anime"] } },
                    { "id": "cn_tv", "target_dir": "剧集/国产剧", "when": { "media_kind": ["tv"], "origin_countries_any": ["CN", "HK", "TW"] } },
                    { "id": "jp_kr_tv", "target_dir": "剧集/日韩剧", "when": { "media_kind": ["tv"], "origin_countries_any": ["JP", "KR"] } },
                    { "id": "west_tv", "target_dir": "剧集/欧美剧", "when": { "media_kind": ["tv"] } }
                ],
                "fallback": "未分类影视"
            }),
        },
        // ---- Domain C: Washing ----
        OfficialPreset {
            id: "washing.4k_dv_enthusiast",
            version: "1.0",
            domain: PresetDomain::Washing,
            title: "4K 杜比视界发烧流",
            subtitle: "优先追求 4K Remux、杜比视界与全景声音轨，满足最高画质收藏",
            recommended_for: "Apple TV + OLED 影院发烧友",
            highlights: vec!["4K 权重 500", "DV +150 / Remux +220", "达 820 分自动止洗"],
            config: json!({
                "resolution_weights": { "2160p": 500, "1080p": 260, "720p": 80 },
                "source_weights": { "remux": 220, "bluray": 180, "web_dl": 130, "hdtv": 40 },
                "dynamic_range_weights": { "dv": 150, "hdr10_plus": 110, "hdr10": 90, "sdr": 0 },
                "audio_weights": { "truehd_atmos": 80, "dts_hd": 65, "ddp": 40 },
                "subtitle_weights": { "ass_zh": 120, "zh": 90, "none": 0 },
                "min_accept_score": 350,
                "stop_upgrade_score": 820,
                "min_upgrade_delta": 80,
                "exclude_patterns": ["CAM", "TS", "TC", "枪版"]
            }),
        },
        OfficialPreset {
            id: "washing.balanced_1080p_4k",
            version: "1.0",
            domain: PresetDomain::Washing,
            title: "1080p - 4K 均衡流",
            subtitle: "画质、中字与体积平衡兼顾，避免为细微差距频繁重复换源",
            recommended_for: "大多数日常家庭观影（推荐）",
            highlights: vec!["WEB-DL / 4K 均衡", "中字优先 +110", "620 分止洗省心"],
            config: json!({
                "resolution_weights": { "2160p": 400, "1080p": 320, "720p": 120 },
                "source_weights": { "remux": 120, "bluray": 150, "web_dl": 160, "hdtv": 60 },
                "dynamic_range_weights": { "dv": 80, "hdr10_plus": 60, "hdr10": 50, "sdr": 10 },
                "audio_weights": { "truehd_atmos": 50, "dts_hd": 40, "ddp": 40 },
                "subtitle_weights": { "ass_zh": 110, "zh": 90, "none": 0 },
                "min_accept_score": 300,
                "stop_upgrade_score": 620,
                "min_upgrade_delta": 70,
                "exclude_patterns": ["CAM", "TS", "TC", "枪版"]
            }),
        },
        OfficialPreset {
            id: "washing.fast_series_lightweight",
            version: "1.0",
            domain: PresetDomain::Washing,
            title: "追剧极速小体积流",
            subtitle: "优先 1080p WEB-DL 与中字版本，单集超 15GB 自动跳过",
            recommended_for: "高产追剧 / 轻量带宽与存储",
            highlights: vec!["1080p WEB-DL 最优", "单集 >15GB 跳过", "540 分快速达标"],
            config: json!({
                "resolution_weights": { "2160p": 260, "1080p": 350, "720p": 180 },
                "source_weights": { "remux": 40, "bluray": 90, "web_dl": 180, "hdtv": 100 },
                "dynamic_range_weights": { "dv": 20, "hdr10_plus": 15, "hdr10": 10, "sdr": 20 },
                "audio_weights": { "truehd_atmos": 20, "dts_hd": 20, "ddp": 30 },
                "subtitle_weights": { "ass_zh": 120, "zh": 100, "none": 0 },
                "min_accept_score": 250,
                "stop_upgrade_score": 540,
                "min_upgrade_delta": 60,
                "max_episode_size_gb": 15,
                "exclude_patterns": ["CAM", "TS", "TC", "枪版"]
            }),
        },
        // ---- Domain D: 115 Guard ----
        OfficialPreset {
            id: "p115_guard.conservative",
            version: "1.0",
            domain: PresetDomain::P115Guard,
            title: "极低风控保守流",
            subtitle: "严格限速 1.5 QPS 读 / 0.5 QPS 写，遇到 911 秒断保护主号安全",
            recommended_for: "单一 115 主号托管（强烈推荐）",
            highlights: vec![
                "读 1.5 / 写 0.5 QPS",
                "30 秒生活事件轮询",
                "3 次 429 即熔断 30 分钟",
            ],
            config: json!({
                "read_qps": 1.5,
                "write_qps": 0.5,
                "burst_capacity": 3,
                "life_poll_interval_sec": 30,
                "singleflight_ttl_ms": 1500,
                "url_cache_ttl_sec": 900,
                "trip_429_in_5m": 3,
                "trip_403_in_5m": 2,
                "trip_on_911": true,
                "open_cooldown_sec": 1800,
                "half_open_max_probes": 3
            }),
        },
        OfficialPreset {
            id: "p115_guard.balanced",
            version: "1.0",
            domain: PresetDomain::P115Guard,
            title: "日常均衡流",
            subtitle: "适合中等规模入库与日常播放，兼顾扫描响应速度与护号稳定",
            recommended_for: "日常主力账号 + 适中批量入库",
            highlights: vec![
                "读 3.0 / 写 1.0 QPS",
                "15 秒生活事件轮询",
                "15 分钟熔断冷却",
            ],
            config: json!({
                "read_qps": 3.0,
                "write_qps": 1.0,
                "burst_capacity": 6,
                "life_poll_interval_sec": 15,
                "singleflight_ttl_ms": 1000,
                "url_cache_ttl_sec": 900,
                "trip_429_in_5m": 5,
                "trip_403_in_5m": 3,
                "trip_on_911": true,
                "open_cooldown_sec": 900,
                "half_open_max_probes": 3
            }),
        },
        OfficialPreset {
            id: "p115_guard.multi_pool_fast",
            version: "1.0",
            domain: PresetDomain::P115Guard,
            title: "多小号高并发池",
            subtitle: "面向多个播放小号并行的场景，提供高突发与 10 秒增量感应",
            recommended_for: "多账号 7 因子分流播放池",
            highlights: vec!["读 5.0 / 写 1.5 QPS", "10 突发令牌", "10 秒快轮询"],
            config: json!({
                "read_qps": 5.0,
                "write_qps": 1.5,
                "burst_capacity": 10,
                "life_poll_interval_sec": 10,
                "singleflight_ttl_ms": 800,
                "url_cache_ttl_sec": 600,
                "trip_429_in_5m": 8,
                "trip_403_in_5m": 5,
                "trip_on_911": true,
                "open_cooldown_sec": 600,
                "half_open_max_probes": 3
            }),
        },
    ]
}

/// Applies an RFC 7396 JSON Merge Patch onto `target`, returning the merged JSON document.
#[must_use]
fn apply_merge_patch(target: &Value, patch: &Value) -> Value {
    let Some(patch_obj) = patch.as_object() else {
        return patch.clone();
    };

    let mut result = match target.as_object() {
        Some(obj) => obj.clone(),
        None => Map::new(),
    };

    for (key, patch_val) in patch_obj {
        if patch_val.is_null() {
            result.remove(key);
        } else if let Some(existing) = result.get(key) {
            result.insert(key.clone(), apply_merge_patch(existing, patch_val));
        } else {
            result.insert(
                key.clone(),
                apply_merge_patch(&Value::Object(Map::new()), patch_val),
            );
        }
    }

    Value::Object(result)
}

/// Evaluates effective configuration for a binding using `DOC-01B` rules.
pub fn evaluate_effective_config(binding: &PresetBindingSpec) -> Result<Value, PresetError> {
    let official = find_official_preset(&binding.preset_id)
        .ok_or_else(|| PresetError::UnknownPresetId(binding.preset_id.clone()))?;

    if official.domain != binding.domain {
        return Err(PresetError::DomainMismatch {
            preset_id: binding.preset_id.clone(),
            expected_domain: binding.domain.as_str().to_owned(),
        });
    }

    let effective = match binding.inheritance_mode {
        InheritanceMode::Linked => apply_merge_patch(&official.config, &binding.override_patch),
        InheritanceMode::Detached => {
            if !binding.override_patch.is_object() {
                return Err(PresetError::ValidationFailed(
                    "独立副本模式要求配置根对象为 JSON Object".to_owned(),
                ));
            }
            binding.override_patch.clone()
        }
    };

    validate_effective_config(binding.domain, &effective)?;
    Ok(effective)
}

/// Validates critical invariants on an evaluated preset document before persistence.
fn validate_effective_config(domain: PresetDomain, effective: &Value) -> Result<(), PresetError> {
    let obj = effective
        .as_object()
        .ok_or_else(|| PresetError::ValidationFailed("生效配置必须是 JSON 对象".to_owned()))?;

    match domain {
        PresetDomain::Naming => {
            for field in [
                "movie_dir",
                "movie_file",
                "series_dir",
                "season_dir",
                "episode_file",
            ] {
                let valid = obj
                    .get(field)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if !valid {
                    return Err(PresetError::ValidationFailed(format!(
                        "命名模板缺少非空字段 `{field}`"
                    )));
                }
            }
        }
        PresetDomain::Classify => {
            let has_rules = obj.get("rules").and_then(Value::as_array).is_some();
            let has_fallback = obj
                .get("fallback")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_rules || !has_fallback {
                return Err(PresetError::ValidationFailed(
                    "分类预设必须包含 `rules` 数组与非空 `fallback` 兜底目录".to_owned(),
                ));
            }
        }
        PresetDomain::Washing => {
            let min_accept = obj.get("min_accept_score").and_then(Value::as_i64);
            let stop_upgrade = obj.get("stop_upgrade_score").and_then(Value::as_i64);
            let min_delta = obj.get("min_upgrade_delta").and_then(Value::as_i64);
            match (min_accept, stop_upgrade, min_delta) {
                (Some(min_a), Some(stop_u), Some(delta))
                    if min_a >= 0 && min_a <= stop_u && delta >= 0 => {}
                _ => {
                    return Err(PresetError::ValidationFailed(
                        "洗版阈值需满足 0 <= min_accept_score <= stop_upgrade_score 且 min_upgrade_delta >= 0"
                            .to_owned(),
                    ));
                }
            }
        }
        PresetDomain::P115Guard => {
            let read_qps = obj.get("read_qps").and_then(Value::as_f64).unwrap_or(0.0);
            let write_qps = obj.get("write_qps").and_then(Value::as_f64).unwrap_or(0.0);
            let burst = obj
                .get("burst_capacity")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let cooldown = obj
                .get("open_cooldown_sec")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if read_qps <= 0.0 || write_qps <= 0.0 || burst < 1 || cooldown < 60 {
                return Err(PresetError::ValidationFailed(
                    "115 风控参数需满足 read_qps/write_qps > 0、burst_capacity >= 1、open_cooldown_sec >= 60"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Setup wizard delivery mode axis (`DOC-01` §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    BuiltinCinemaEmby,
    ExternalMediaServer,
    HybridDual,
}

/// Setup wizard media source axis (`DOC-01` §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaSource {
    P115Primary,
    LocalNas,
    ExistingStrm,
    P115LocalHybrid,
}

/// Library artifact delivery mode (`libraries.delivery_mode` CHECK constraint).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryDeliveryMode {
    Strm,
    Hardlink,
    CloudDirect,
}

impl LibraryDeliveryMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strm => "strm",
            Self::Hardlink => "hardlink",
            Self::CloudDirect => "cloud_direct",
        }
    }
}

/// Recommended scenario bundle computed from `DeliveryMode × MediaSource`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendedScenarioBundle {
    pub delivery_mode: DeliveryMode,
    pub media_source: MediaSource,
    pub naming_preset_id: &'static str,
    pub classify_preset_id: &'static str,
    pub washing_preset_id: &'static str,
    pub p115_guard_preset_id: &'static str,
    pub default_library_delivery: LibraryDeliveryMode,
    pub enabled_capabilities: Vec<&'static str>,
    pub summary: &'static str,
}

/// Computes the `DOC-01` §4.3 scenario preset bundle for a given delivery/source combination.
#[must_use]
pub fn recommend_presets_for_scenario(
    delivery: DeliveryMode,
    source: MediaSource,
) -> RecommendedScenarioBundle {
    match (delivery, source) {
        (DeliveryMode::BuiltinCinemaEmby, MediaSource::P115Primary) => RecommendedScenarioBundle {
            delivery_mode: delivery,
            media_source: source,
            naming_preset_id: "naming.emby_standard",
            classify_preset_id: "classify.simple_two_way",
            washing_preset_id: "washing.balanced_1080p_4k",
            p115_guard_preset_id: "p115_guard.conservative",
            default_library_delivery: LibraryDeliveryMode::Strm,
            enabled_capabilities: vec![
                "p115-rs 防风控协议栈",
                "生活事件增量同步",
                "STRM / 302 秒开直链代理",
                "内置 Apple 质感 Web 影院",
                "原生 Emby/Jellyfin 兼容协议",
            ],
            summary: "单端口开箱即用：115 极速 STRM 直连 + 极低风控单号保护 + Web/Infuse 双端秒播",
        },
        (DeliveryMode::BuiltinCinemaEmby, MediaSource::LocalNas) => RecommendedScenarioBundle {
            delivery_mode: delivery,
            media_source: source,
            naming_preset_id: "naming.emby_standard",
            classify_preset_id: "classify.simple_two_way",
            washing_preset_id: "washing.balanced_1080p_4k",
            p115_guard_preset_id: "p115_guard.conservative",
            default_library_delivery: LibraryDeliveryMode::Hardlink,
            enabled_capabilities: vec![
                "本地 / NAS 文件监听",
                "同盘硬链接零额外占用整理",
                "TMDb / 豆瓣精准刮削",
                "内置 Web 影院与 Emby 直连",
            ],
            summary: "适合已有 NAS 本地影音盘：同盘硬链接整理不额外占空间，单端口直连播放",
        },
        (DeliveryMode::BuiltinCinemaEmby, MediaSource::ExistingStrm) => RecommendedScenarioBundle {
            delivery_mode: delivery,
            media_source: source,
            naming_preset_id: "naming.infuse_zh_friendly",
            classify_preset_id: "classify.simple_two_way",
            washing_preset_id: "washing.balanced_1080p_4k",
            p115_guard_preset_id: "p115_guard.conservative",
            default_library_delivery: LibraryDeliveryMode::Strm,
            enabled_capabilities: vec![
                "已有 STRM 快速解析建库",
                "中文友好命名与刮削补全",
                "302 播放代理与分流池",
                "内置 Web 影院",
            ],
            summary: "保留现有 STRM 目录结构零破坏接入，立即获得拼音搜片与 Web/Infuse 影院",
        },
        (DeliveryMode::ExternalMediaServer, _) => RecommendedScenarioBundle {
            delivery_mode: delivery,
            media_source: source,
            naming_preset_id: "naming.emby_standard",
            classify_preset_id: "classify.region_genre_split",
            washing_preset_id: "washing.4k_dv_enthusiast",
            p115_guard_preset_id: "p115_guard.conservative",
            default_library_delivery: if source == MediaSource::LocalNas {
                LibraryDeliveryMode::Hardlink
            } else {
                LibraryDeliveryMode::Strm
            },
            enabled_capabilities: vec![
                "自动化识别整理与刮削",
                "4K 杜比视界发烧洗版引擎",
                "华语/欧美/日韩多库精细分类",
                "外部 Emby/Jellyfin/Plex/飞牛刷新同步",
            ],
            summary: "专注后台自动化整理、精细分区与 4K 洗版，输出标准目录供现有媒体服务器消费",
        },
        (DeliveryMode::HybridDual, _)
        | (DeliveryMode::BuiltinCinemaEmby, MediaSource::P115LocalHybrid) => {
            RecommendedScenarioBundle {
                delivery_mode: delivery,
                media_source: source,
                naming_preset_id: "naming.emby_standard",
                classify_preset_id: "classify.region_genre_split",
                washing_preset_id: "washing.balanced_1080p_4k",
                p115_guard_preset_id: "p115_guard.conservative",
                default_library_delivery: LibraryDeliveryMode::Strm,
                enabled_capabilities: vec![
                    "115 网盘 + 本地混合存储",
                    "多区细分自动归档",
                    "内置 Web 影院 + Emby 协议",
                    "外部媒体库双向进度协同",
                ],
                summary: "全能力旗舰方案：115 与本地混用统一编目，兼顾内置播放与外部生态联动",
            }
        }
    }
}

/// Returns the full scenario matrix across all 3×4 combinations for UI discovery.
#[must_use]
pub fn scenario_matrix() -> Vec<RecommendedScenarioBundle> {
    let deliveries = [
        DeliveryMode::BuiltinCinemaEmby,
        DeliveryMode::ExternalMediaServer,
        DeliveryMode::HybridDual,
    ];
    let sources = [
        MediaSource::P115Primary,
        MediaSource::LocalNas,
        MediaSource::ExistingStrm,
        MediaSource::P115LocalHybrid,
    ];
    let mut out = Vec::with_capacity(deliveries.len() * sources.len());
    for d in deliveries {
        for s in sources {
            out.push(recommend_presets_for_scenario(d, s));
        }
    }
    out
}

/// Concrete media library derived from an evaluated `classify.*` preset configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedLibrarySpec {
    pub name: String,
    pub media_kind: String,
    pub root_path: String,
    pub delivery_mode: LibraryDeliveryMode,
    pub pending_cid: Option<String>,
    pub target_root_cid: Option<String>,
}

/// Derives all concrete sub-libraries from an effective `classify.*` preset document so choosing a
/// fine-grained preset creates every corresponding library (e.g. 7 or 12 split libraries) instead
/// of only 3 generic buckets.
#[must_use]
pub fn derive_libraries_from_classify_config(
    effective_classify: &Value,
    root_path: &str,
    delivery_mode: LibraryDeliveryMode,
    pending_cid: Option<&str>,
    target_root_cid: Option<&str>,
) -> Vec<DerivedLibrarySpec> {
    let normalized_root = root_path.trim().trim_end_matches('/');
    let base = if normalized_root.is_empty() {
        "/media"
    } else {
        normalized_root
    };
    let pending_owned = pending_cid.map(str::to_owned);
    let target_owned = target_root_cid.map(str::to_owned);

    let mut specs = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    if let Some(rules) = effective_classify.get("rules").and_then(Value::as_array) {
        for rule in rules {
            let Some(target_dir) = rule.get("target_dir").and_then(Value::as_str) else {
                continue;
            };
            let clean_dir = target_dir.trim().trim_matches('/');
            if clean_dir.is_empty() {
                continue;
            }
            let full_path = format!("{base}/{clean_dir}");
            if !seen_paths.insert(full_path.clone()) {
                continue;
            }

            let name = derive_library_display_name(clean_dir);
            let media_kind = infer_library_media_kind(rule, clean_dir).to_owned();
            specs.push(DerivedLibrarySpec {
                name,
                media_kind,
                root_path: full_path,
                delivery_mode,
                pending_cid: pending_owned.clone(),
                target_root_cid: target_owned.clone(),
            });
        }
    }

    if specs.is_empty() {
        for (name, kind, dir) in [
            ("电影", "movie", "电影"),
            ("剧集", "tv", "剧集"),
            ("动画", "anime", "动画"),
        ] {
            specs.push(DerivedLibrarySpec {
                name: name.to_owned(),
                media_kind: kind.to_owned(),
                root_path: format!("{base}/{dir}"),
                delivery_mode,
                pending_cid: pending_owned.clone(),
                target_root_cid: target_owned.clone(),
            });
        }
    }

    specs
}

fn derive_library_display_name(clean_dir: &str) -> String {
    let segments: Vec<&str> = clean_dir.split('/').filter(|s| !s.is_empty()).collect();
    if let [parent, child] = segments.as_slice() {
        if *child == "剧场版" || *child == "连载番剧" {
            return format!("{parent}{child}");
        }
        return (*child).to_owned();
    }
    segments
        .last()
        .map_or_else(|| clean_dir.to_owned(), |s| (*s).to_owned())
}

fn infer_library_media_kind(rule: &Value, clean_dir: &str) -> &'static str {
    if let Some(kinds) = rule
        .get("when")
        .and_then(|w| w.get("media_kind"))
        .and_then(Value::as_array)
        && let Some(first) = kinds.first().and_then(Value::as_str)
    {
        match first {
            "movie" => return "movie",
            "anime" => return "anime",
            "tv" => return "tv",
            _ => {}
        }
    }

    if clean_dir.contains("动画") || clean_dir.contains("番") || clean_dir.contains("漫") {
        "anime"
    } else if clean_dir.contains("剧") || clean_dir.contains("综艺") || clean_dir.contains("少儿")
    {
        "tv"
    } else {
        "movie"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_13_official_presets_validate_cleanly() {
        let catalog = official_preset_catalog();
        assert_eq!(catalog.len(), 13);
        assert_eq!(official_presets_for_domain(PresetDomain::Naming).len(), 3);
        assert_eq!(official_presets_for_domain(PresetDomain::Classify).len(), 4);
        assert_eq!(official_presets_for_domain(PresetDomain::Washing).len(), 3);
        assert_eq!(
            official_presets_for_domain(PresetDomain::P115Guard).len(),
            3
        );
        for preset in catalog {
            let binding = PresetBindingSpec {
                domain: preset.domain,
                preset_id: preset.id.to_owned(),
                preset_version: preset.version.to_owned(),
                inheritance_mode: InheritanceMode::Linked,
                override_patch: json!({}),
            };
            let effective = evaluate_effective_config(&binding).expect("preset valid");
            assert_eq!(effective, preset.config);
        }
    }

    #[test]
    fn derive_libraries_respects_selected_classify_granularity() {
        let simple = find_official_preset("classify.simple_two_way").expect("simple");
        let simple_libs = derive_libraries_from_classify_config(
            &simple.config,
            "/media",
            LibraryDeliveryMode::Strm,
            None,
            None,
        );
        assert_eq!(simple_libs.len(), 3);

        let split = find_official_preset("classify.region_genre_split").expect("split");
        let split_libs = derive_libraries_from_classify_config(
            &split.config,
            "/media",
            LibraryDeliveryMode::Strm,
            None,
            None,
        );
        assert_eq!(split_libs.len(), 7);
        assert!(
            split_libs
                .iter()
                .any(|l| l.name == "华语电影" && l.root_path == "/media/电影/华语电影")
        );

        let zh12 = find_official_preset("classify.zh_12_standard").expect("zh12");
        let zh12_libs = derive_libraries_from_classify_config(
            &zh12.config,
            "/media",
            LibraryDeliveryMode::Hardlink,
            None,
            None,
        );
        assert_eq!(zh12_libs.len(), 12);
        assert!(
            zh12_libs
                .iter()
                .any(|l| l.name == "日番" && l.media_kind == "anime")
        );
        assert!(
            zh12_libs
                .iter()
                .any(|l| l.name == "综艺" && l.media_kind == "tv")
        );
    }

    #[test]
    fn rfc7396_merge_patch_and_round_trip_diff() {
        let base = json!({
            "read_qps": 1.5,
            "write_qps": 0.5,
            "nested": { "a": 1, "b": 2 },
            "tags": ["one", "two"]
        });
        let patch = json!({
            "read_qps": 2.5,
            "nested": { "b": null, "c": 3 },
            "tags": ["three"]
        });

        let effective = apply_merge_patch(&base, &patch);
        assert_eq!(
            effective,
            json!({
                "read_qps": 2.5,
                "write_qps": 0.5,
                "nested": { "a": 1, "c": 3 },
                "tags": ["three"]
            })
        );
    }

    #[test]
    fn invalid_override_is_rejected_by_validator() {
        let binding = PresetBindingSpec {
            domain: PresetDomain::P115Guard,
            preset_id: "p115_guard.conservative".to_owned(),
            preset_version: "1.0".to_owned(),
            inheritance_mode: InheritanceMode::Linked,
            override_patch: json!({ "read_qps": -1.0 }),
        };
        assert!(matches!(
            evaluate_effective_config(&binding),
            Err(PresetError::ValidationFailed(_))
        ));
    }

    #[test]
    fn scenario_matrix_covers_all_combinations_with_valid_preset_ids() {
        let matrix = scenario_matrix();
        assert_eq!(matrix.len(), 12);
        for entry in matrix {
            assert!(find_official_preset(entry.naming_preset_id).is_some());
            assert!(find_official_preset(entry.classify_preset_id).is_some());
            assert!(find_official_preset(entry.washing_preset_id).is_some());
            assert!(find_official_preset(entry.p115_guard_preset_id).is_some());
        }
    }
}
