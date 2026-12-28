//! Telegram HTML layout of notifications, search results and menus.

use std::fmt::Write as _;

use meridian_plugin_host::{MediaCard, MediaSpecs, Notification};
use serde_json::{Value, json};

/// Photo captions are limited to 1024 characters.
const CAPTION_LIMIT: usize = 1024;
/// Name of the artwork inside a rich message.
pub const PHOTO_ID: &str = "cover";

pub const MENU_SEARCH: &str = "🔍 搜片";
pub const MENU_REQUESTS: &str = "🙋 求片";
pub const MENU_RECENT: &str = "🆕 最近入库";
pub const MENU_TASKS: &str = "📥 下载任务";
pub const MENU_HELP: &str = "❓ 帮助";

/// Escapes text for Telegram's HTML parse mode.
#[must_use]
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

#[must_use]
pub fn shorten(text: &str, max_chars: usize) -> String {
    crate::notifications::truncate_ellipsis(text.trim(), max_chars)
}

#[must_use]
pub fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "movie" => "🎬",
        "anime" => "🌸",
        _ => "📺",
    }
}

#[must_use]
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "movie" => "电影",
        "anime" => "动漫",
        _ => "剧集",
    }
}

#[must_use]
pub fn tmdb_url(kind: &str, id: &str) -> String {
    let path = if kind == "movie" { "movie" } else { "tv" };
    format!("https://www.themoviedb.org/{path}/{id}")
}

/// The persistent menu under the input box.
#[must_use]
pub fn menu_keyboard() -> Value {
    json!({
        "keyboard": [[MENU_SEARCH, MENU_REQUESTS], [MENU_RECENT, MENU_TASKS], [MENU_HELP]],
        "resize_keyboard": true,
        "is_persistent": true,
        "input_field_placeholder": "片名、网盘分享链接或磁力链",
    })
}

/// Inline keyboard from rows of `(label, callback_data)`.
#[must_use]
pub fn inline(rows: Vec<Vec<(String, String)>>) -> Value {
    let rows: Vec<Vec<Value>> = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|(text, data)| json!({ "text": text, "callback_data": data }))
                .collect()
        })
        .collect();
    json!({ "inline_keyboard": rows })
}

/// Caption of a title card. `head` is the first line's tag (e.g. `新片入库`), `tags` the
/// trailing hashtags. The overview is trimmed so the caption fits Telegram's limit.
#[must_use]
pub fn card_caption(card: &MediaCard, tags: &[&str]) -> String {
    let mut top = format!("{} <b>{}</b>", kind_icon(&card.kind), esc(&card.title));
    if let Some(y) = card.year {
        let _ = write!(top, " ({y})");
    }
    let mut lines = vec![top];
    if let Some(o) = &card.original_title {
        lines.push(format!("<i>{}</i>", esc(o)));
    }
    lines.push(String::new());

    let mut facts = Vec::new();
    if let Some(id) = &card.tmdb_id {
        facts.push(format!(
            "<a href=\"{}\">TMDB {}</a>",
            tmdb_url(&card.kind, id),
            esc(id)
        ));
    }
    if let Some(r) = card.rating {
        facts.push(format!("⭐ {r:.1}"));
    }
    if !card.genres.is_empty() {
        facts.push(esc(&card.genres.join(" / ")));
    }
    if !facts.is_empty() {
        lines.push(format!("🆔 {}", facts.join(" · ")));
    }
    if let Some(e) = &card.episodes {
        lines.push(format!("🗂 {}", esc(e)));
    }
    if !card.quality.is_empty() {
        lines.push(format!("🎞 <code>{}</code>", esc(&card.quality.join(" · "))));
    }
    let place: Vec<String> = [card.ingest.as_deref(), card.library.as_deref()]
        .into_iter()
        .flatten()
        .map(esc)
        .collect();
    if !place.is_empty() {
        lines.push(format!("📂 {}", place.join(" · ")));
    }

    let mut tag_line: Vec<String> = tags.iter().map(|t| format!("#{t}")).collect();
    tag_line.push(format!("#{}", kind_label(&card.kind)));
    let tail = tag_line.join(" ");

    let head = lines.join("\n");
    let Some(overview) = card.overview.as_deref().filter(|o| !o.trim().is_empty()) else {
        return format!("{head}\n\n{tail}");
    };
    // Room left for the overview, counting the characters Telegram shows (tags excluded).
    let visible = visible_len(&head) + visible_len(&tail) + 8;
    let room = CAPTION_LIMIT.saturating_sub(visible).min(360);
    if room < 40 {
        return format!("{head}\n\n{tail}");
    }
    format!(
        "{head}\n\n<blockquote expandable>{}</blockquote>\n{tail}",
        esc(&shorten(overview, room))
    )
}

/// Overview length of a rich card; the block is collapsed until tapped.
const RICH_OVERVIEW_LIMIT: usize = 600;

/// A labelled value of the fact table. Short ones share a row, two by two.
struct Fact {
    label: &'static str,
    /// Already escaped.
    html: String,
    wide: bool,
}

fn fact(label: &'static str, html: String, wide: bool) -> Option<Fact> {
    (!html.is_empty()).then_some(Fact { label, html, wide })
}

/// Rows of a four-column table (label, value, label, value).
fn fact_rows(facts: &[Fact]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < facts.len() {
        let left = &facts[i];
        let right = facts.get(i + 1).filter(|r| !left.wide && !r.wide);
        let _ = match right {
            Some(r) => write!(
                out,
                "<tr><th>{}</th><td>{}</td><th>{}</th><td>{}</td></tr>",
                left.label, left.html, r.label, r.html
            ),
            None => write!(
                out,
                "<tr><th>{}</th><td colspan=\"3\">{}</td></tr>",
                left.label, left.html
            ),
        };
        i += if right.is_some() { 2 } else { 1 };
    }
    out
}

/// `2160p` is better known as `4K`.
fn resolution_name(resolution: &str) -> &str {
    if resolution.eq_ignore_ascii_case("2160p") {
        "4K"
    } else {
        resolution
    }
}

fn picture(specs: &MediaSpecs) -> String {
    [
        specs.resolution.as_deref().map(resolution_name),
        specs.source.as_deref(),
        specs.dynamic_range.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(esc)
    .collect::<Vec<_>>()
    .join(" · ")
}

/// Rich message of a newly indexed title: artwork, heading, fact table and a collapsed
/// overview. `photo` tells whether the artwork [`PHOTO_ID`] is sent along.
#[must_use]
pub fn rich_card(card: &MediaCard, tag: &str, photo: bool) -> String {
    let mut out = String::new();
    if photo {
        let _ = write!(out, "<img src=\"tg://photo?id={PHOTO_ID}\"/>");
    }
    let year = card.year.map(|y| format!(" ({y})")).unwrap_or_default();
    let _ = write!(
        out,
        "<h3>{} {}{year} · {}</h3>",
        kind_icon(&card.kind),
        esc(&card.title),
        esc(tag)
    );
    if let Some(o) = &card.original_title {
        let _ = write!(out, "<p><i>{}</i></p>", esc(o));
    }

    let opt = |v: &Option<String>| v.as_deref().map(esc).unwrap_or_default();
    let specs = &card.specs;
    let rating = card
        .rating
        .map(|r| format!("⭐ {r:.1}"))
        .unwrap_or_default();
    let genres: Vec<&str> = card.genres.iter().take(2).map(String::as_str).collect();
    let link = card.tmdb_id.as_ref().map(|id| {
        format!(
            "<a href=\"{}\">TMDB {}</a>",
            tmdb_url(&card.kind, id),
            esc(id)
        )
    });
    let facts: Vec<Fact> = [
        fact("季集", opt(&card.episodes), true),
        fact("评分", rating, false),
        fact("类型", esc(&genres.join(" / ")), false),
        fact("画质", picture(specs), true),
        fact("音轨", opt(&specs.audio), true),
        fact("字幕", opt(&specs.subtitles), true),
        fact("编码", opt(&specs.video_codec), false),
        fact("码率", opt(&specs.bit_rate), false),
        fact("大小", opt(&specs.size), false),
        fact("方式", opt(&card.ingest), false),
        fact("媒体库", opt(&card.library), false),
        fact("链接", link.unwrap_or_default(), false),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !facts.is_empty() {
        let _ = write!(out, "<table bordered compact>{}</table>", fact_rows(&facts));
    }

    if let Some(o) = card.overview.as_deref().filter(|o| !o.trim().is_empty()) {
        let text = esc(&shorten(o, RICH_OVERVIEW_LIMIT)).replace('\n', "<br>");
        let _ = write!(
            out,
            "<blockquote expandable><b>📖 简介</b><br>{text}</blockquote>"
        );
    }
    let _ = write!(
        out,
        "<footer>#{} #{}</footer>",
        esc(tag),
        kind_label(&card.kind)
    );
    out
}

/// Rich message of a digest covering many titles: one table row each.
#[must_use]
pub fn rich_digest(title: &str, cards: &[MediaCard]) -> String {
    let mut out = format!(
        "<h3>🆕 {}</h3><table bordered striped compact><tr><th align=\"left\">片名</th><th align=\"left\">内容</th></tr>",
        esc(title)
    );
    for card in cards {
        let year = card.year.map(|y| format!(" ({y})")).unwrap_or_default();
        let detail = match &card.episodes {
            Some(e) => esc(e),
            None => picture(&card.specs),
        };
        let _ = write!(
            out,
            "<tr><td>{} {}{year}</td><td>{detail}</td></tr>",
            kind_icon(&card.kind),
            esc(&card.title)
        );
    }
    out.push_str("</table><footer>#新入库</footer>");
    out
}

/// Characters Telegram counts for an HTML string: tags dropped, entities as one character.
fn visible_len(html: &str) -> usize {
    let mut n = 0;
    let mut in_tag = false;
    let mut in_entity = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            '&' => {
                in_entity = true;
                n += 1;
            }
            ';' if in_entity => in_entity = false,
            _ if in_entity => {}
            _ => n += 1,
        }
    }
    n
}

/// HTML of a notification without a card.
#[must_use]
pub fn plain_notification(msg: &Notification) -> String {
    let icon = match msg.level.as_str() {
        "warning" | "critical" => "⚠️",
        _ => "🔔",
    };
    if msg.body.trim().is_empty() {
        format!("{icon} <b>{}</b>", esc(&msg.title))
    } else {
        format!("{icon} <b>{}</b>\n{}", esc(&msg.title), esc(&msg.body))
    }
}

/// `80.6 GB` / `512 MB`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn human_size(bytes: u64) -> String {
    let gib = bytes as f64 / 1_073_741_824.0;
    if gib >= 1.0 {
        format!("{gib:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1_048_576.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> MediaCard {
        MediaCard {
            kind: "movie".to_owned(),
            title: "挽救计划".to_owned(),
            original_title: Some("Project Hail Mary".to_owned()),
            year: Some(2026),
            tmdb_id: Some("687163".to_owned()),
            rating: Some(8.61),
            genres: vec!["科幻".to_owned(), "冒险".to_owned()],
            quality: vec![
                "2160p".to_owned(),
                "DV HDR10".to_owned(),
                "73.7 Mb/s".to_owned(),
            ],
            ingest: Some("分享入库".to_owned()),
            library: Some("外语电影".to_owned()),
            specs: MediaSpecs {
                resolution: Some("2160p".to_owned()),
                source: Some("Remux".to_owned()),
                video_codec: Some("HEVC".to_owned()),
                dynamic_range: Some("DV HDR10".to_owned()),
                audio: Some("英语 · TrueHD Atmos 7.1".to_owned()),
                subtitles: Some("简中 · 英语".to_owned()),
                bit_rate: Some("73.7 Mb/s".to_owned()),
                size: None,
            },
            overview: Some("一名中学科学老师在宇宙飞船上醒来<…>".repeat(40)),
            ..MediaCard::default()
        }
    }

    #[test]
    fn caption_is_escaped_and_fits_the_limit() {
        let caption = card_caption(&card(), &["新片入库"]);
        assert!(caption.starts_with("🎬 <b>挽救计划</b> (2026)\n<i>Project Hail Mary</i>"));
        assert!(caption.contains("<a href=\"https://www.themoviedb.org/movie/687163\">TMDB 687163</a> · ⭐ 8.6 · 科幻 / 冒险"));
        assert!(caption.contains("<code>2160p · DV HDR10 · 73.7 Mb/s</code>"));
        assert!(caption.contains("📂 分享入库 · 外语电影"));
        assert!(caption.contains("&lt;…&gt;"));
        assert!(caption.ends_with("#新片入库 #电影"));
        assert!(visible_len(&caption) <= CAPTION_LIMIT);
    }

    #[test]
    fn rich_card_lays_facts_out_in_pairs() {
        let html = rich_card(&card(), "新片入库", true);
        assert!(html.starts_with(
            "<img src=\"tg://photo?id=cover\"/><h3>🎬 挽救计划 (2026) · 新片入库</h3><p><i>Project Hail Mary</i></p><table bordered compact>"
        ));
        assert!(
            html.contains("<tr><th>评分</th><td>⭐ 8.6</td><th>类型</th><td>科幻 / 冒险</td></tr>")
        );
        assert!(
            html.contains("<tr><th>画质</th><td colspan=\"3\">4K · Remux · DV HDR10</td></tr>")
        );
        // Missing facts close the gap, and a single one left over takes the whole row.
        assert!(!html.contains("季集") && !html.contains("大小"));
        assert!(
            html.contains("<th>方式</th><td>分享入库</td><th>媒体库</th><td>外语电影</td></tr>")
        );
        assert!(html.contains(
            "<tr><th>链接</th><td colspan=\"3\"><a href=\"https://www.themoviedb.org/movie/687163\">"
        ));
        assert!(html.contains("&lt;…&gt;"));
        assert!(html.ends_with("</blockquote><footer>#新片入库 #电影</footer>"));
        assert!(!rich_card(&card(), "新片入库", false).contains("<img"));
    }

    #[test]
    fn rich_digest_has_a_row_per_title() {
        let series = MediaCard {
            kind: "tv".to_owned(),
            title: "A<B".to_owned(),
            episodes: Some("S01 E01–E08 · 8 集".to_owned()),
            ..MediaCard::default()
        };
        let html = rich_digest("新入库 2 部", &[card(), series]);
        assert!(html.contains("<td>🎬 挽救计划 (2026)</td><td>4K · Remux · DV HDR10</td>"));
        assert!(html.contains("<td>📺 A&lt;B</td><td>S01 E01–E08 · 8 集</td>"));
    }

    #[test]
    fn visible_length_ignores_tags_and_entities() {
        assert_eq!(visible_len("<b>a&amp;b</b>"), 3);
    }
}
