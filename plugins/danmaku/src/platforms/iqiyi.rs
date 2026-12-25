//! iQiyi: zlib-compressed XML in 300 s segments, addressed by the catalogue's video id (tvid).

use super::{Feed, Platform};
use crate::comment::{blocks, cue, element, unescape};
use crate::http;
use crate::meridian::plugin::types::{DanmakuItem, PluginError};

pub const PLATFORM: Platform = Platform {
    id: "iqiyi",
    label: "爱奇艺",
    sites: &["qiyi"],
    host: "iqiyi.com",
    whole_track: false,
    fetch,
};

const SEGMENT_MS: u64 = 300_000;

fn fetch(feed: &Feed, start: u64, end: u64) -> Result<Vec<DanmakuItem>, PluginError> {
    let tvid = feed.video.as_str();
    if tvid.len() < 4 || !tvid.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(Vec::new());
    }
    let (a, b) = (
        &tvid[tvid.len() - 4..tvid.len() - 2],
        &tvid[tvid.len() - 2..],
    );
    let mut out = Vec::new();
    for at in super::steps(start, end, SEGMENT_MS, 3) {
        let n = at / SEGMENT_MS + 1;
        let url = format!("https://cmts.iqiyi.com/bullet/{a}/{b}/{tvid}_300_{n}.z");
        let resp = match http::get(&url, &[], &[]) {
            Ok(resp) => resp,
            // Past the end of the video there are no more segments.
            Err(e) if e.code == "HTTP_STATUS" && !out.is_empty() => break,
            Err(e) => return Err(e),
        };
        let xml = http::inflate(&resp.body)?;
        out.extend(parse_xml(&String::from_utf8_lossy(&xml)));
    }
    Ok(out)
}

pub fn parse_xml(xml: &str) -> Vec<DanmakuItem> {
    blocks(xml, "<bulletInfo>", "</bulletInfo>")
        .filter_map(|bullet| {
            let at = element(bullet, "showTime")?.trim().parse::<f64>().ok()?;
            let text = unescape(element(bullet, "content").unwrap_or_default());
            let color = element(bullet, "color")
                .and_then(|c| i64::from_str_radix(c.trim(), 16).ok())
                .unwrap_or(0xFF_FFFF);
            cue(at * 1000.0, &text, color, 1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bullets() {
        let xml = "<danmu><data><entry><list>\
            <bulletInfo><contentId>1</contentId><content>哈哈&amp;</content><showTime>12</showTime><color>ff0000</color></bulletInfo>\
            <bulletInfo><content><![CDATA[第二条]]></content><showTime>13</showTime></bulletInfo>\
            </list></entry></data></danmu>";
        let items = parse_xml(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(
            (items[0].time_ms, items[0].text.as_str(), items[0].color_rgb),
            (12_000, "哈哈&", 0xFF_0000)
        );
        assert_eq!(items[1].text, "第二条");
    }
}
