//! Tencent Video: an index lists 30 s segments, each a JSON list.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{Feed, Platform};
use crate::comment::{color_of, cue, flex};
use crate::http;
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub const PLATFORM: Platform = Platform {
    id: "tencent",
    label: "腾讯视频",
    sites: &["qq"],
    host: "v.qq.com",
    whole_track: false,
    fetch,
};

const SEGMENT_MS: u64 = 30_000;
const MAX_SEGMENTS: usize = 8;

static VID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/([a-zA-Z0-9]+)\.html").expect("vid"));

fn fetch(feed: &Feed, start: u64, end: u64) -> Result<Vec<DanmakuItem>, PluginError> {
    let Some(vid) = VID.captures(&feed.url).map(|c| c[1].to_owned()) else {
        return Ok(Vec::new());
    };
    let index: Value = http::json(
        &format!("https://dm.video.qq.com/barrage/base/{vid}"),
        &[],
        &[],
    )?;
    let from = start / SEGMENT_MS * SEGMENT_MS;
    let mut segments: Vec<(u64, String)> = index["segment_index"]
        .as_object()
        .map(|m| {
            m.values()
                .filter_map(|s| {
                    let at = flex(&s["segment_start"]).parse::<u64>().ok()?;
                    let name = s["segment_name"].as_str().filter(|n| !n.is_empty())?;
                    (at >= from && at < end).then(|| (at, name.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    segments.sort();
    let mut out = Vec::new();
    for (_, name) in segments.into_iter().take(MAX_SEGMENTS) {
        let seg: Value = http::json(
            &format!("https://dm.video.qq.com/barrage/segment/{vid}/{name}"),
            &[],
            &[],
        )?;
        out.extend(parse_segment(&seg));
    }
    Ok(out)
}

pub fn parse_segment(seg: &Value) -> Vec<DanmakuItem> {
    let Some(list) = seg["barrage_list"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|row| {
            let at = flex(&row["time_offset"]).parse::<f64>().ok()?;
            let style = match &row["content_style"] {
                Value::String(s) if !s.is_empty() => serde_json::from_str(s).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let color = color_of(&style["color"]).unwrap_or(0xFF_FFFF);
            cue(at, row["content"].as_str().unwrap_or_default(), color, 1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_segments() {
        let seg = serde_json::json!({"barrage_list": [
            {"time_offset": "31000", "content": "前方高能", "content_style": "{\"color\":\"ff0000\"}"},
            {"time_offset": 32000, "content": "白色", "content_style": ""},
            {"time_offset": "x", "content": "bad"}
        ]});
        let items = parse_segment(&seg);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].time_ms, items[0].color_rgb), (31_000, 0xFF_0000));
        assert_eq!(items[1].color_rgb, 0xFF_FFFF);
    }
}
