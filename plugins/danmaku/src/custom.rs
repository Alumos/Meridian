//! A dandanplay-compatible API (`/api/v2`), set as the instance's `api_url` secret
//! because its path may carry an access token.

use serde_json::Value;

use crate::comment::{cue, flex};
use crate::err;
use crate::http;
use crate::matching::{Identity, custom_episode_matches, custom_title_matches};
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

const V2: &str = "/api/v2";
const MAX_COMMENTS: usize = 100_000;
const POLLS: usize = 8;

/// Validates the configured root and returns the `/api/v2` base.
pub fn base(raw: &str) -> Result<String, PluginError> {
    let root = raw.trim().trim_end_matches('/');
    let bad = || {
        err(
            "NOT_CONFIGURED",
            "请填写 http(s) 开头的弹幕 API 地址，不含查询参数",
            false,
        )
    };
    let rest = root
        .strip_prefix("https://")
        .or_else(|| root.strip_prefix("http://"))
        .ok_or_else(bad)?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || root.contains(['?', '#']) {
        return Err(bad());
    }
    Ok(if root.ends_with(V2) {
        root.to_owned()
    } else {
        format!("{root}{V2}")
    })
}

fn animes(v: &Value) -> Vec<Value> {
    v["animes"].as_array().cloned().unwrap_or_default()
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn word(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Up to three episode ids matching `id`.
fn select(list: &[Value], id: &Identity) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for a in list.iter().take(20) {
        if !custom_title_matches(
            a["animeTitle"].as_str().unwrap_or_default(),
            a["type"].as_str().unwrap_or_default(),
            &flex(&a["year"]),
            id,
        ) {
            continue;
        }
        for e in a["episodes"].as_array().into_iter().flatten() {
            let number = if e["episodeNumber"].is_null() {
                flex(&e["episodeIndex"])
            } else {
                flex(&e["episodeNumber"])
            };
            let eid = flex(&e["episodeId"]);
            if custom_episode_matches(e["episodeTitle"].as_str().unwrap_or_default(), &number, id)
                && digits(&eid)
                && !ids.contains(&eid)
            {
                ids.push(eid);
            }
        }
    }
    ids.truncate(3);
    ids
}

/// Episode ids of `id` on the API at `base`.
pub fn matches(id: &Identity, base: &str) -> Result<Vec<String>, PluginError> {
    let keyword = id.keyword();
    let episode = id.episode.max(1).to_string();
    let res: Value = http::json(
        &format!("{base}/search/episodes"),
        &[("anime", &keyword), ("episode", &episode)],
        &[],
    )?;
    let mut ids = select(&animes(&res), id);
    if ids.is_empty() {
        // Some servers filter their own library before expanding sources.
        let res: Value = http::json(
            &format!("{base}/search/episodes"),
            &[("anime", &keyword)],
            &[],
        )?;
        ids = select(&animes(&res), id);
    }
    if !ids.is_empty() {
        return Ok(ids);
    }
    // Works not imported yet: catalogue search, then their details.
    let keyword = if id.movie {
        id.title.clone()
    } else {
        format!("{} S{:02}E{:02}", id.title, id.season, id.episode)
    };
    let res: Value = http::json(
        &format!("{base}/search/anime"),
        &[("keyword", &keyword)],
        &[],
    )?;
    let mut works: Vec<String> = Vec::new();
    for a in animes(&res).iter().take(20) {
        let mut w = flex(&a["bangumiId"]);
        if w.is_empty() {
            w = flex(&a["animeId"]);
        }
        if custom_title_matches(
            a["animeTitle"].as_str().unwrap_or_default(),
            a["type"].as_str().unwrap_or_default(),
            &flex(&a["year"]),
            id,
        ) && word(&w, 80)
            && !works.contains(&w)
        {
            works.push(w);
        }
    }
    let mut pages = Vec::new();
    let mut first_err = None;
    for w in works.iter().take(3) {
        match http::json::<Value>(&format!("{base}/bangumi/{w}"), &[], &[]) {
            Ok(page) => pages.push(page["bangumi"].clone()),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let ids = select(&pages, id);
    match first_err {
        Some(e) if ids.is_empty() => Err(e),
        _ => Ok(ids),
    }
}

/// Every comment of an episode, waiting for servers that load them in the background.
pub fn comments(base: &str, episode_id: &str) -> Result<Vec<DanmakuItem>, PluginError> {
    if !digits(episode_id) {
        return Ok(Vec::new());
    }
    let url = format!("{base}/comment/{episode_id}");
    let mut res: Value = http::json(
        &url,
        &[("withRelated", "true"), ("chConvert", "1"), ("async", "1")],
        &[],
    )?;
    for _ in 0..POLLS {
        let task = flex(&res["taskId"]);
        if res["status"].as_str() != Some("pending") || task.is_empty() {
            break;
        }
        if !word(&task, 120) {
            return Ok(Vec::new());
        }
        std::thread::sleep(std::time::Duration::from_millis(750));
        let status: Value = http::json(&format!("{base}/taskcomment/{task}"), &[], &[])?;
        res = if status["status"].as_str() == Some("completed") {
            http::json(&url, &[("withRelated", "true"), ("chConvert", "1")], &[])?
        } else {
            status
        };
    }
    if matches!(res["status"].as_str(), Some("pending" | "failed")) {
        return Err(err("BUSY", "弹幕任务尚未完成", true));
    }
    Ok(parse(&res))
}

pub fn parse(res: &Value) -> Vec<DanmakuItem> {
    let Some(list) = res["comments"].as_array() else {
        return Vec::new();
    };
    list.iter()
        .take(MAX_COMMENTS)
        .filter_map(|e| {
            let p = e["p"].as_str()?;
            let mut parts = p.split(',');
            let at = parts.next()?.parse::<f64>().ok()?;
            let mode = parts.next()?.parse::<i64>().ok()?;
            let color = parts.next()?.parse::<i64>().ok()?;
            cue(
                at * 1000.0,
                e["m"].as_str().unwrap_or_default(),
                color,
                mode,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_roots() {
        assert_eq!(
            base("https://dm.example.com/token123/").expect("ok"),
            "https://dm.example.com/token123/api/v2"
        );
        assert_eq!(
            base("http://10.0.0.2:9321/api/v2").expect("ok"),
            "http://10.0.0.2:9321/api/v2"
        );
        assert!(base("ftp://x").is_err());
        assert!(base("https://u:p@x.com").is_err());
        assert!(base("https://x.com/?a=1").is_err());
    }

    #[test]
    fn selects_episodes() {
        let id = Identity {
            title: "葬送的芙莉莲".into(),
            season: 1,
            episode: 2,
            ..Identity::default()
        };
        let list = vec![json!({
            "animeTitle": "葬送的芙莉莲 (2023)【动漫】 from bilibili",
            "type": "tvseries",
            "episodes": [
                {"episodeId": 11, "episodeTitle": "第1集"},
                {"episodeId": "12", "episodeTitle": "第2集"},
                {"episodeId": 13, "episodeTitle": "预告：第2集"}
            ]
        })];
        assert_eq!(select(&list, &id), vec!["12".to_owned()]);
    }

    #[test]
    fn parses_comments() {
        let res = json!({"comments": [{"p": "1.5,1,16777215,[bilibili]", "m": "好"}, {"p": "bad", "m": "x"}]});
        let items = parse(&res);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].time_ms, 1500);
    }
}
