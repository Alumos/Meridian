//! Youku: the `mopen.youku.danmu.list` mtop API, one request per minute,
//! signed with the token cookie its first answer hands out.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};

use super::{Feed, Platform};
use crate::comment::{color_of, cue};
use crate::http;
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub const PLATFORM: Platform = Platform {
    id: "youku",
    label: "优酷",
    sites: &["youku"],
    host: "youku.com",
    whole_track: false,
    fetch,
};

const APP_KEY: &str = "24679788";
const API: &str = "https://acs.youku.com/h5/mopen.youku.danmu.list/1.0/";
const SEGMENT_MS: u64 = 60_000;

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"id_([\w=]+)\.html").expect("id"));

fn vid_of(url: &str) -> Option<String> {
    let from_query = url
        .split_once('?')
        .and_then(|(_, q)| q.split('&').find_map(|kv| kv.strip_prefix("vid=")))
        .map(str::to_owned);
    let vid = from_query.or_else(|| ID.captures(url).map(|c| c[1].to_owned()))?;
    let ok = !vid.is_empty()
        && vid.len() <= 100
        && vid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '=');
    ok.then_some(vid)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn request(
    vid: &str,
    minute: u64,
    cookies: &[String],
) -> Result<(http::Response, Value), PluginError> {
    let ts = now_ms().to_string();
    let data = json!({
        "pid": 0, "ctype": 10004, "sver": "3.1.0", "cver": "v1.0",
        "cguid": ts, "guid": "meridian", "vid": vid, "mat": minute, "mcount": 1, "type": 1
    })
    .to_string();
    let token = cookies
        .iter()
        .find_map(|c| c.strip_prefix("_m_h5_tk="))
        .and_then(|v| v.split('_').next())
        .unwrap_or_default();
    let sign = format!(
        "{:x}",
        md5::compute(format!("{token}&{ts}&{APP_KEY}&{data}"))
    );
    let cookie = cookies.join("; ");
    let mut headers = vec![("Referer", "https://v.youku.com/")];
    if !cookie.is_empty() {
        headers.push(("Cookie", &cookie));
    }
    let resp = http::get(
        API,
        &[
            ("appKey", APP_KEY),
            ("t", &ts),
            ("sign", &sign),
            ("api", "mopen.youku.danmu.list"),
            ("v", "1.0"),
            ("type", "originaljson"),
            ("data", &data),
        ],
        &headers,
    )?;
    let body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    Ok((resp, body))
}

fn fetch(feed: &Feed, start: u64, end: u64) -> Result<Vec<DanmakuItem>, PluginError> {
    let Some(vid) = vid_of(&feed.url) else {
        return Ok(Vec::new());
    };
    let minutes: Vec<u64> = super::steps(start, end, SEGMENT_MS, 4)
        .iter()
        .map(|at| at / SEGMENT_MS)
        .collect();
    // The first answer only sets the signing token cookie.
    let Some(first) = minutes.first().copied() else {
        return Ok(Vec::new());
    };
    let (resp, _) = request(&vid, first, &[])?;
    let cookies = resp.cookies();
    let mut out = Vec::new();
    for minute in minutes {
        let (_, body) = request(&vid, minute, &cookies)?;
        out.extend(parse(&body));
    }
    Ok(out)
}

pub fn parse(body: &Value) -> Vec<DanmakuItem> {
    let mut result = body.pointer("/data/result").cloned().unwrap_or(Value::Null);
    if let Value::String(s) = &result {
        result = serde_json::from_str(s).unwrap_or(Value::Null);
    }
    let Some(rows) = result.pointer("/data/result").and_then(Value::as_array) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let props = match &row["propertis"] {
                Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let color = color_of(&props["color"]).unwrap_or(0xFF_FFFF);
            let at = row["playat"].as_f64()?;
            cue(at, row["content"].as_str().unwrap_or_default(), color, 1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_video_ids() {
        assert_eq!(
            vid_of("https://v.youku.com/v_show/id_XNTk2MDQ3MjI0OA==.html?s=1").as_deref(),
            Some("XNTk2MDQ3MjI0OA==")
        );
        assert_eq!(
            vid_of("https://v.youku.com/x?vid=abc").as_deref(),
            Some("abc")
        );
        assert_eq!(vid_of("https://v.youku.com/x"), None);
    }

    #[test]
    fn parses_nested_results() {
        let inner = json!({"data": {"result": [
            {"playat": 61000, "content": "好看", "propertis": "{\"color\":16711680}"},
            {"playat": 62000, "content": "默认"}
        ]}})
        .to_string();
        let items = parse(&json!({"data": {"result": inner}}));
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].time_ms, items[0].color_rgb), (61_000, 0xFF_0000));
    }
}
