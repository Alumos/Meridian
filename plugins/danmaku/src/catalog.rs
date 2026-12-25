//! The 360 catalogue (`360kan.com`) links a title to its play pages on each platform.

use serde_json::Value;

use crate::comment::flex;
use crate::http;
use crate::matching::{Identity, title_matches};
use crate::meridian::plugin::types::PluginError;
use crate::platforms::{Feed, Platform, bilibili};

const SEARCH: &str = "https://api.so.360kan.com/index";
const DETAIL: &str = "https://api.web.360kan.com/v1/detail";

pub struct Found {
    pub platform: &'static Platform,
    pub feed: Feed,
}

/// Play pages of `id` on each `wanted` platform.
pub fn matches(id: &Identity, wanted: &[&'static Platform]) -> Result<Vec<Found>, PluginError> {
    let keyword = id.keyword();
    let found: Value = http::json(
        SEARCH,
        &[
            ("force_v", "1"),
            ("kw", &keyword),
            ("pageno", "1"),
            ("v_ap", "1"),
            ("tab", "all"),
        ],
        &[],
    )?;
    let rows = found
        .pointer("/data/longData/rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let episode = id.episode.to_string();
    let mut out: Vec<Found> = Vec::new();
    for row in rows.iter().take(8) {
        let title = row["titleTxt"]
            .as_str()
            .filter(|t| !t.is_empty())
            .or_else(|| row["title"].as_str())
            .unwrap_or_default();
        let cat = flex(&row["cat_id"]);
        if !title_matches(title, id) || id.movie != (cat == "1") {
            continue;
        }
        if id.movie
            && let Ok(year) = flex(&row["year"]).parse::<i64>()
            && !id.year_close(year)
        {
            continue;
        }
        let en_id = flex(&row["en_id"]);
        let detail: Value = http::json(DETAIL, &[("cat", &cat), ("id", &en_id)], &[])?;
        let data = &detail["data"];
        for platform in wanted {
            for site in platform.sites {
                let feed = if id.movie {
                    movie_feed(data, site)
                } else {
                    episode_feed(data, site, &cat, &en_id, &episode)?
                };
                if let Some(feed) = feed {
                    out.push(Found { platform, feed });
                    break;
                }
            }
        }
        // Similarly named catalogue entries are not combined.
        if !out.is_empty() {
            break;
        }
    }
    if out.is_empty()
        && let Some(platform) = wanted.iter().find(|p| p.id == bilibili::PLATFORM.id)
        && let Some(feed) = bilibili::search(id)?
    {
        // The catalogue can miss titles Bilibili still carries.
        out.push(Found { platform, feed });
    }
    Ok(out)
}

fn movie_feed(data: &Value, site: &str) -> Option<Feed> {
    let mut url = data["playlinks"][site]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let mut video = String::new();
    let detail = &data["playlinksdetail"][site];
    let detail = detail.as_array().and_then(|a| a.first()).unwrap_or(detail);
    if detail.is_object() {
        if url.is_empty() {
            url = ["url", "default_url"]
                .iter()
                .find_map(|k| detail[*k].as_str().filter(|u| !u.is_empty()))
                .unwrap_or_default()
                .to_owned();
        }
        video = flex(&detail["api_video_id"]);
    }
    (!url.is_empty()).then_some(Feed { url, video })
}

fn episode_feed(
    data: &Value,
    site: &str,
    cat: &str,
    en_id: &str,
    episode: &str,
) -> Result<Option<Feed>, PluginError> {
    let pick = |d: &Value| {
        d["allepidetail"][site]
            .as_array()
            .and_then(|list| list.iter().find(|e| flex(&e["playlink_num"]) == episode))
            .cloned()
    };
    let mut entry = pick(data);
    let listed = data["playlink_sites"]
        .as_array()
        .is_some_and(|s| s.iter().any(|v| v == site));
    if entry.is_none() && listed {
        // Long series list only part of their episodes in the first answer.
        let sliced: Value = http::json(
            DETAIL,
            &[
                ("cat", cat),
                ("id", en_id),
                ("site", site),
                ("start", episode),
                ("end", episode),
            ],
            &[],
        )?;
        entry = pick(&sliced["data"]);
    }
    Ok(entry.and_then(|e| {
        let url = e["url"].as_str().filter(|u| !u.is_empty())?.to_owned();
        Some(Feed {
            url,
            video: flex(&e["api_video_id"]),
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_movie_links() {
        let data = json!({
            "playlinks": {"qq": "https://v.qq.com/x/cover/a.html"},
            "playlinksdetail": {
                "qiyi": [{"url": "https://www.iqiyi.com/v_1.html", "api_video_id": 123_456_789}],
                "bilibili1": {"default_url": "https://www.bilibili.com/bangumi/play/ep1", "api_video_id": "1"}
            }
        });
        assert_eq!(
            movie_feed(&data, "bilibili1").expect("bili").url,
            "https://www.bilibili.com/bangumi/play/ep1"
        );
        assert_eq!(
            movie_feed(&data, "qq").expect("qq").url,
            "https://v.qq.com/x/cover/a.html"
        );
        let iqiyi = movie_feed(&data, "qiyi").expect("qiyi");
        assert_eq!(
            (iqiyi.url.as_str(), iqiyi.video.as_str()),
            ("https://www.iqiyi.com/v_1.html", "123456789")
        );
        assert!(movie_feed(&data, "youku").is_none());
    }

    #[test]
    fn picks_listed_episodes() {
        let data = json!({"allepidetail": {"qq": [
            {"url": "https://v.qq.com/1.html", "playlink_num": "1"},
            {"url": "https://v.qq.com/2.html", "playlink_num": 2}
        ]}});
        let feed = episode_feed(&data, "qq", "2", "x", "2")
            .expect("ok")
            .expect("found");
        assert_eq!(feed.url, "https://v.qq.com/2.html");
        assert!(
            episode_feed(&data, "youku", "2", "x", "2")
                .expect("ok")
                .is_none()
        );
    }
}
