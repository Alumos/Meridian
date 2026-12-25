//! Bilibili: comments of an episode are one XML file (`comment.bilibili.com/{cid}.xml`).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{Feed, Platform};
use crate::comment::{blocks, cue, flex, unescape};
use crate::err;
use crate::http;
use crate::matching::{Identity, title_matches};
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub const PLATFORM: Platform = Platform {
    id: "bilibili",
    label: "B 站",
    sites: &["bilibili1", "bilibili"],
    host: "bilibili.com",
    whole_track: true,
    fetch,
};

const REFERER: (&str, &str) = ("Referer", "https://www.bilibili.com/");

static EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/ep(\d+)").expect("ep"));

fn episodes(param: (&str, &str), cookie: Option<&str>) -> Result<Vec<Value>, PluginError> {
    let mut headers = vec![REFERER];
    if let Some(c) = cookie {
        headers.push(("Cookie", c));
    }
    let d: Value = http::json(
        "https://api.bilibili.com/pgc/view/web/season",
        &[param],
        &headers,
    )?;
    // Taken down: the catalogue still links it, but there is nothing to read.
    if d["code"].as_i64() == Some(-404) {
        return Ok(Vec::new());
    }
    if d["code"].as_i64().is_some_and(|c| c != 0) {
        return Err(err("UNAVAILABLE", "B 站剧集信息不可用", true));
    }
    Ok(d.pointer("/result/episodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn fetch(feed: &Feed, _start: u64, _end: u64) -> Result<Vec<DanmakuItem>, PluginError> {
    let Some(ep) = EP.captures(&feed.url).map(|c| c[1].to_owned()) else {
        return Ok(Vec::new());
    };
    let cid = episodes(("ep_id", &ep), None)?
        .iter()
        .find(|e| flex(&e["id"]) == ep)
        .map(|e| flex(&e["cid"]))
        .filter(|c| !c.is_empty() && c != "0");
    let Some(cid) = cid else {
        return Ok(Vec::new());
    };
    let xml = http::get(&format!("https://comment.bilibili.com/{cid}.xml"), &[], &[])?;
    Ok(parse_xml(&String::from_utf8_lossy(&xml.body)))
}

/// `<d p="time,mode,size,color,…">text</d>` elements.
pub fn parse_xml(xml: &str) -> Vec<DanmakuItem> {
    blocks(xml, "<d p=\"", "</d>")
        .filter_map(|d| {
            let (p, text) = d.split_once("\">")?;
            let f: Vec<&str> = p.split(',').collect();
            if f.len() < 4 {
                return None;
            }
            let at = f[0].parse::<f64>().ok()?;
            let mode = f[1].parse::<i64>().ok()?;
            let color = f[3].parse::<i64>().ok()?;
            cue(at * 1000.0, &unescape(text), color, mode)
        })
        .collect()
}

/// Bilibili's own search, for titles the 360 catalogue misses.
pub fn search(id: &Identity) -> Result<Option<Feed>, PluginError> {
    let visitor: Value = http::json(
        "https://api.bilibili.com/x/frontend/finger/spi",
        &[],
        &[REFERER],
    )?;
    let mut cookies = Vec::new();
    for (key, name) in [("b_3", "buvid3"), ("b_4", "buvid4")] {
        if let Some(v) = visitor
            .pointer(&format!("/data/{key}"))
            .and_then(Value::as_str)
            && !v.is_empty()
        {
            cookies.push(format!("{name}={v}"));
        }
    }
    let cookie = cookies.join("; ");
    let cookie = Some(cookie.as_str()).filter(|c| !c.is_empty());
    let kinds: &[&str] = if id.anime {
        &["media_bangumi", "media_ft"]
    } else {
        &["media_ft"]
    };
    let keyword = id.keyword();
    for kind in kinds {
        let mut headers = vec![REFERER];
        if let Some(c) = cookie {
            headers.push(("Cookie", c));
        }
        let found: Value = http::json(
            "https://api.bilibili.com/x/web-interface/search/type",
            &[("search_type", kind), ("keyword", &keyword)],
            &headers,
        )?;
        if found["code"].as_i64().is_some_and(|c| c != 0) {
            return Err(err("UNAVAILABLE", "B 站搜索不可用", true));
        }
        let rows = found
            .pointer("/data/result")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for row in rows {
            let title = row["title"].as_str().unwrap_or_default();
            if !title_matches(title, id) || id.movie != (row["season_type"].as_i64() == Some(2)) {
                continue;
            }
            if id.movie
                && let Some(published) = row["pubtime"].as_i64().filter(|t| *t > 0)
                && !id.year_close(year_of(published))
            {
                continue;
            }
            let season = flex(&row["season_id"]);
            if season.is_empty() {
                continue;
            }
            let list = episodes(("season_id", &season), cookie)?;
            let episode = id.episode.to_string();
            let pick = if id.movie {
                list.first()
            } else {
                list.iter().find(|e| flex(&e["title"]) == episode)
            };
            if let Some(ep) = pick
                .map(|e| flex(&e["id"]))
                .filter(|e| !e.is_empty() && e != "0")
            {
                return Ok(Some(Feed {
                    url: format!("https://www.bilibili.com/bangumi/play/ep{ep}"),
                    video: ep,
                }));
            }
        }
    }
    Ok(None)
}

/// Calendar year (UTC) of a Unix time.
fn year_of(unix: i64) -> i64 {
    // Howard Hinnant's days-to-civil.
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    yoe + era * 400 + i64::from(month <= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comment_xml() {
        let xml = r#"<i><d p="12.5,1,25,16777215,0,0,0,0">好&amp;耶</d><d p="3,5,25,255">顶部</d><d p="bad">x</d></i>"#;
        let items = parse_xml(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(
            (items[0].time_ms, items[0].text.as_str()),
            (12_500, "好&耶")
        );
        assert_eq!((items[1].mode, items[1].color_rgb), (5, 255));
    }

    #[test]
    fn computes_years() {
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(1_546_300_800), 2019); // 2019-01-01
        assert_eq!(year_of(1_546_300_799), 2018);
    }
}
