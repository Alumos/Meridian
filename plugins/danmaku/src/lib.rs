//! Official "弹幕" plugin (`subtitle-danmaku` capability).
//!
//! Built-in mode finds a title on the 360 catalogue (or Bilibili's own search) and reads
//! the public comment feeds of Bilibili, Tencent Video, iQiyi, Youku and Mango TV; each
//! platform is a module under `platforms/`. Custom mode reads any dandanplay-compatible API.

wit_bindgen::generate!({
    world: "subtitle-danmaku-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

mod catalog;
mod comment;
mod custom;
mod http;
mod matching;
mod platforms;

use exports::meridian::plugin::subtitle_danmaku::Guest as Danmaku;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_secrets::get_secret;
use meridian::plugin::types::{
    DanmakuItem, DanmakuQuery, DanmakuSource, MediaIdentity, MediaKind, PluginError, SubtitleItem,
};
use serde_json::Value;

use matching::Identity;
use platforms::{Feed, PLATFORMS, Platform};

const CUSTOM: &str = "custom";

pub(crate) fn err(code: &str, message: impl Into<String>, retryable: bool) -> PluginError {
    PluginError {
        code: code.to_owned(),
        message: message.into(),
        retryable,
    }
}

struct Settings {
    custom: bool,
    platforms: Vec<&'static Platform>,
}

fn settings() -> Settings {
    let cfg: Value = serde_json::from_str(&get_config()).unwrap_or(Value::Null);
    Settings {
        custom: cfg["source"].as_str() == Some(CUSTOM),
        platforms: PLATFORMS
            .iter()
            .filter(|p| cfg[p.id].as_bool().unwrap_or(true))
            .collect(),
    }
}

fn custom_base() -> Result<String, PluginError> {
    let raw = get_secret("api_url")?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写弹幕 API 地址", false))?;
    custom::base(&raw)
}

fn identity(q: &DanmakuQuery) -> Identity {
    let movie = matches!(q.kind, MediaKind::Movie);
    let default = u32::from(!movie);
    Identity {
        title: q.title.trim().to_owned(),
        year: q.year,
        season: q.season.unwrap_or(default),
        episode: q.episode.unwrap_or(default),
        movie,
        anime: matches!(q.kind, MediaKind::Anime),
    }
}

fn find(id: &Identity, s: &Settings) -> Result<Vec<DanmakuSource>, PluginError> {
    if s.custom {
        let base = custom_base()?;
        return Ok(custom::matches(id, &base)?
            .into_iter()
            .map(|episode| DanmakuSource {
                platform: CUSTOM.to_owned(),
                token: episode,
                whole_track: true,
            })
            .collect());
    }
    if s.platforms.is_empty() {
        return Ok(Vec::new());
    }
    Ok(catalog::matches(id, &s.platforms)?
        .into_iter()
        .map(|f| DanmakuSource {
            platform: f.platform.id.to_owned(),
            token: serde_json::to_string(&f.feed).unwrap_or_default(),
            whole_track: f.platform.whole_track,
        })
        .collect())
}

struct Plugin;

impl Danmaku for Plugin {
    fn search_subtitles(
        _media: MediaIdentity,
        _filename: String,
    ) -> Result<Vec<SubtitleItem>, PluginError> {
        Ok(Vec::new())
    }

    fn download_subtitle(_token: String) -> Result<Vec<u8>, PluginError> {
        Err(err("UNSUPPORTED", "这个插件只提供弹幕", false))
    }

    fn match_danmaku(query: DanmakuQuery) -> Result<Vec<DanmakuSource>, PluginError> {
        let id = identity(&query);
        if id.title.is_empty() {
            return Ok(Vec::new());
        }
        find(&id, &settings())
    }

    fn fetch_danmaku(
        source: DanmakuSource,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<DanmakuItem>, PluginError> {
        if source.platform == CUSTOM {
            return custom::comments(&custom_base()?, &source.token);
        }
        let Some(platform) = platforms::by_id(&source.platform) else {
            return Ok(Vec::new());
        };
        let Ok(feed) = serde_json::from_str::<Feed>(&source.token) else {
            return Ok(Vec::new());
        };
        let feed = Feed {
            url: feed.url.replacen("http://", "https://", 1),
            video: feed.video,
        };
        if !platforms::on_host(&feed.url, platform.host) {
            return Ok(Vec::new());
        }
        let mut items = (platform.fetch)(&feed, start_ms, end_ms)?;
        if !platform.whole_track {
            items.retain(|c| c.time_ms >= start_ms && c.time_ms < end_ms);
        }
        Ok(items)
    }
}

impl UiActions for Plugin {
    fn handle_action(action_id: String, _payload_json: String) -> Result<String, PluginError> {
        if action_id != "test" {
            return Err(err(
                "UNKNOWN_ACTION",
                format!("不支持的操作：{action_id}"),
                false,
            ));
        }
        let s = settings();
        // A widely licensed film, to see which sources answer.
        let sample = Identity {
            title: "流浪地球".to_owned(),
            year: Some(2019),
            movie: true,
            ..Identity::default()
        };
        if s.custom {
            let n = custom::matches(&sample, &custom_base()?)?.len();
            return Ok(if n > 0 {
                format!("弹幕 API 可用，样片《流浪地球》找到 {n} 个分集")
            } else {
                "弹幕 API 可以访问，但没有找到样片《流浪地球》".to_owned()
            });
        }
        if s.platforms.is_empty() {
            return Err(err("NOT_CONFIGURED", "请至少开启一个平台", false));
        }
        let found = catalog::matches(&sample, &s.platforms)?;
        if found.is_empty() {
            return Ok("影视目录可以访问，但已开启的平台上没有样片《流浪地球》".to_owned());
        }
        let names: Vec<&str> = found.iter().map(|f| f.platform.label).collect();
        Ok(format!(
            "样片《流浪地球》在 {} 找到弹幕来源",
            names.join("、")
        ))
    }
}

export!(Plugin);
