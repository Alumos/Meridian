//! Mango TV: one request per minute (`rdbarrage`).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{Feed, Platform};
use crate::comment::{color_of, cue};
use crate::http;
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub const PLATFORM: Platform = Platform {
    id: "mgtv",
    label: "芒果 TV",
    sites: &["imgo", "mgtv"],
    host: "mgtv.com",
    whole_track: false,
    fetch,
};

const SEGMENT_MS: u64 = 60_000;

static IDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/b/(\d+)/(\d+)\.html").expect("ids"));

fn fetch(feed: &Feed, start: u64, end: u64) -> Result<Vec<DanmakuItem>, PluginError> {
    let Some(ids) = IDS.captures(&feed.url) else {
        return Ok(Vec::new());
    };
    let (cid, vid) = (ids[1].to_owned(), ids[2].to_owned());
    let mut out = Vec::new();
    for at in super::steps(start, end, SEGMENT_MS, 4) {
        let res: Value = http::json(
            "https://galaxy.bz.mgtv.com/rdbarrage",
            &[("vid", &vid), ("cid", &cid), ("time", &at.to_string())],
            &[],
        )?;
        out.extend(parse(&res));
    }
    Ok(out)
}

pub fn parse(res: &Value) -> Vec<DanmakuItem> {
    let Some(items) = res.pointer("/data/items").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|it| {
            let at = it["time"].as_f64()?;
            let color = color_of(&it["color"]).unwrap_or(0xFF_FFFF);
            cue(at, it["content"].as_str().unwrap_or_default(), color, 1)
        })
        .collect()
}
