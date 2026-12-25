//! L3 deterministic media filename lexical parser (`DOC-08` §1.4).

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::recognize::l0_filter::extract_external_anchors;
use crate::recognize::types::{MediaKindHint, MediaSpecTags, ParsedMedia};

static SXX_EXX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])S(\d{1,3})[\s._-]*E(\d{1,4})(?:v\d+)?(?:[\s._\-~]+E?(\d{1,4})(?:v\d+)?)?(?:$|[^A-Za-z0-9])")
        .expect("valid SxxExx regex")
});
static SEASON_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s._\-\[\]()])(?:Season[\s._-]*(\d{1,3})|S(\d{1,3}))(?:$|[\s._\-\[\]()])",
    )
    .expect("valid season-only regex")
});
static EP_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\]()])(?:Episode[\s._-]+|Ep[\s.]*|E|第|#)(\d{1,4})(?:v\d+)?(?:$|[\s._\-\[\]()集话話])")
        .expect("valid ep-only regex")
});
static ALT_SLOT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:(\d{1,2})x(\d{1,4})|S(\d{1,2})[\s.-]+(\d{2,4}))(?:v\d+)?(?:$|[^A-Za-z0-9])").expect("valid alternate slot regex")
});
static ALT_SEASON_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\]()])(?:(\d{1,2})(?:st|nd|rd|th)\s+season|season\s+(II|III|IV|V))(?:$|[\s._\-\[\]()])").expect("valid alternate season regex")
});
static CJK_EP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s._\-\[\]()])([0-9]{1,4})[集话話](?:$|[\s._\-\[\]()])")
        .expect("valid episode suffix regex")
});
static TRAILING_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.*?[^0-9])([0-9]{2,4})$").expect("valid trailing number regex")
});
static PACK_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s.\[\](_-])(?:全[0-9]+[集话話期]|共[0-9]+[集话話]|更至[0-9]+|更新至[0-9]*|完结|连载中|持续更新|全集|合集|未删减|无修|高码|内封|外挂|中日双语|国日双语|双语|日语中字|粤语中字|蓝光|原盘|收藏版|TV版|修正版|简日|繁日|简繁|简繁中字)(?:$|[\s.\]\)-_])").expect("valid share pack tags")
});

static SPECIAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\]()])(?:SP(\d{0,3})|OVA(\d{0,3})|OAD(\d{0,3})|Specials?|特典|番外)(?:$|[\s._\-\[\]()])")
        .expect("valid special regex")
});
static ZH_SEASON_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"第([一二三四五六七八九十百零两\d]+)[季期]").expect("valid zh season regex")
});
static ZH_EPISODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"第([一二三四五六七八九十百零两\d]+)[集话話回幕章]")
        .expect("valid zh episode regex")
});
static DATE_EP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s._\-\[\]()])(20\d{2}[.-]\d{2}[.-]\d{2})(?:$|[\s._\-\[\]()])")
        .expect("valid date ep regex")
});
static YEAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._\-\[\]()【】])((?:19|20)\d{2})").expect("valid year regex")
});
static ANCHOR_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\[|\{)?(?:tmdb(?:id)?|imdb|douban|bgm|bangumi)[=:-][A-Za-z0-9]+(?:\]|\})?")
        .expect("valid anchor strip regex")
});
static TRAILING_SPEC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s.\[\](_-])(?:2160p|4k|uhd|1080p|1080i|720p|480p|ma10p|hi10p|h\.264|h\.265|avc|opus|jpn|jap|remux|bdremux|bluray|blu-ray|bdrip|web-dl|webdl|webrip|hdtv|dvdrip|x265|h265|hevc|x264|h264|av1|10bit|8bit|hdr10\+?|hdr|dovi|dolby\.?vision|dv|hlg|truehd|atmos|dts-hd|dtshd|ddp|eac3|ac3|aac|flac|chs|cht|sc|tc|gb|big5|简繁内封|特效中字|中字|简中|繁中|国语|粤语|director'?s\.?cut|imax|extended|repack|proper)(?:$|[\s.\]\)-_])")
        .expect("valid trailing spec regex")
});
static MULTI_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s{2,}").expect("valid space regex"));
static BRACKET_GROUP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[([^\[\]]{1,40})\]\s*").expect("valid bracket group regex"));
static SUBGROUP_EP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\d{1,3})(?:v\d)?\]").expect("valid subgroup ep regex"));

static DASH_EP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\s-\s+(\d{1,4})(?:v\d+)?(?:$|[\s.\[\](_-])").expect("valid dash episode regex")
});
static LEADING_DASH_EP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(\d{2,4})(?:v\d+)?\s*-\s+\S").expect("valid leading episode regex")
});
static PACK_COUNT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9]+\s*部$").expect("valid pack count regex"));

/// Normalizes a title into a loose comparison key (`loose_title` from `DOC-08` §1.4).
///
/// Applies NFKC normalization, case folding, simplified Chinese folding for frequent variants,
/// macron/romaji folding (`ou` -> `o`, `uu` -> `u`), and punctuation removal.
#[must_use]
pub fn loose_title(raw: &str) -> String {
    let nfkc: String = raw.nfkc().collect();
    let lower = fold_traditional_common(&nfkc).to_ascii_lowercase();
    let mut cleaned = String::with_capacity(lower.len());
    for ch in lower.chars() {
        if ch.is_alphanumeric() {
            cleaned.push(ch);
        }
    }
    cleaned.replace("ou", "o").replace("uu", "u")
}

/// Parses a filename plus optional 2-level parent folder context into structured metadata and tags.
#[must_use]
pub fn parse_media_filename(
    file_name: &str,
    parent_dir: Option<&str>,
    grandparent_dir: Option<&str>,
) -> ParsedMedia {
    parse_media_filename_with_siblings(file_name, parent_dir, grandparent_dir, &[])
}

pub(crate) fn parse_media_filename_with_siblings(
    file_name: &str,
    parent_dir: Option<&str>,
    grandparent_dir: Option<&str>,
    sibling_names: &[String],
) -> ParsedMedia {
    let anchors = collect_anchors(file_name, parent_dir, grandparent_dir);
    let stem = strip_video_extension(file_name);
    let normalized = normalize_delimiters(&stem);
    let spec_tags = extract_spec_tags(&normalized, parent_dir);

    let (mut season, mut episodes, is_special, date_episode) =
        extract_season_and_episodes(&normalized);
    if season.is_none()
        && let Some(parent) = parent_dir
    {
        let p_norm = normalize_delimiters(parent);
        if is_special_dir(&p_norm) {
            season = Some(0);
        } else if let Some(s) = extract_season_only(&p_norm) {
            season = Some(s);
        }
    }

    if episodes.is_empty()
        && is_pure_number_episode(&normalized)
        && let Ok(ep) = normalized.trim().parse::<i32>()
        && (0..=2000).contains(&ep)
    {
        episodes.push(ep);
        if season.is_none() {
            season = Some(1);
        }
    }

    let (year, year_is_title_part) = extract_year_safely(&normalized, parent_dir, grandparent_dir);
    let raw_release_group = spec_tags.release_group.clone();
    let mut cleaned_from_file = extract_title_candidate(
        &normalized,
        year,
        year_is_title_part,
        raw_release_group.as_deref(),
    );

    let folder = folder_title(parent_dir, grandparent_dir, year, year_is_title_part);
    if episodes.is_empty()
        && date_episode.is_none()
        && !is_special
        && let Some((stem, ep)) = confirmed_trailing_episode(
            &cleaned_from_file,
            folder.as_deref(),
            season,
            sibling_names,
            (year, year_is_title_part),
        )
    {
        episodes.push(ep);
        cleaned_from_file.truncate(stem.len());
    }
    let bare_episode = if episodes.is_empty()
        && let Some(folder) = folder.as_deref()
        && loose_title(folder) != loose_title(&cleaned_from_file)
        && let Some(ep) = bare_episode_number(&normalized, &cleaned_from_file)
    {
        episodes.push(ep);
        season = season.or(Some(1));
        true
    } else {
        false
    };
    let title = if bare_episode
        || (is_generic_episode_stub(&cleaned_from_file)
            && year.is_none_or(|_| {
                !episodes.is_empty() || !is_pure_number_episode(&cleaned_from_file)
            })) {
        folder.clone().unwrap_or(cleaned_from_file)
    } else {
        cleaned_from_file
    };
    let alternate_title = folder.filter(|folder| loose_title(folder) != loose_title(&title));
    let (title_aliases, theatrical) = collect_title_aliases(&title, alternate_title.as_deref());

    let kind_hint =
        if season.is_some() || !episodes.is_empty() || is_special || date_episode.is_some() {
            MediaKindHint::Series
        } else if year.is_some() || theatrical {
            MediaKindHint::Movie
        } else {
            MediaKindHint::Unknown
        };

    ParsedMedia {
        original_name: file_name.to_owned(),
        cleaned_name: normalized,
        title,
        alternate_title,
        title_aliases,
        year,
        year_is_title_part,
        season,
        episodes,
        is_special,
        date_episode,
        kind_hint,
        spec_tags,
        anchors,
        applied_rules: Vec::new(),
    }
}

fn collect_title_aliases(title: &str, alternate: Option<&str>) -> (Vec<String>, bool) {
    let mut title_aliases = extract_bilingual_aliases(title);
    let theatrical = ["剧场版", "电影版"].into_iter().find_map(|tag| {
        title
            .strip_prefix(tag)
            .or_else(|| title.strip_suffix(tag))
            .map(str::trim)
            .filter(|t| !t.is_empty())
    });
    if let Some(base) = theatrical {
        title_aliases.push(base.to_owned());
    }
    if let Some(folder) = alternate {
        title_aliases.extend(extract_bilingual_aliases(folder));
    }
    let mut seen = std::collections::HashSet::from([loose_title(title)]);
    if let Some(folder) = alternate {
        seen.insert(loose_title(folder));
    }
    title_aliases.retain(|alias| seen.insert(loose_title(alias)));

    (title_aliases, theatrical.is_some())
}

/// Title named by the nearest folder that is neither a library root nor a bare season folder,
/// such as the folder a share was saved under (`凡人修仙传/Season 1/…`).
fn folder_title(
    parent_dir: Option<&str>,
    grandparent_dir: Option<&str>,
    year: Option<u16>,
    year_is_title_part: bool,
) -> Option<String> {
    [parent_dir, grandparent_dir]
        .into_iter()
        .flatten()
        .filter(|dir| is_work_folder(dir))
        .map(|dir| {
            extract_title_candidate(&normalize_delimiters(dir), year, year_is_title_part, None)
        })
        .find(|title| {
            !is_special_dir(title)
                && (!is_generic_episode_stub(title) || is_pure_number_episode(title))
        })
}

fn confirmed_trailing_episode<'a>(
    title: &'a str,
    folder: Option<&str>,
    season: Option<i32>,
    siblings: &[String],
    (year, year_in_title): (Option<u16>, bool),
) -> Option<(&'a str, i32)> {
    let (stem, episode) = trailing_episode(title)?;
    let normalized_stem = loose_title(stem);
    if season.is_none() && folder.is_none_or(|folder| loose_title(folder) != normalized_stem) {
        return None;
    }
    siblings
        .iter()
        .any(|name| {
            let normalized = normalize_delimiters(&strip_video_extension(name));
            let peer = extract_title_candidate(&normalized, year, year_in_title, None);
            trailing_episode(&peer)
                .is_some_and(|(peer, num)| num != episode && loose_title(peer) == normalized_stem)
        })
        .then_some((stem, episode))
}

fn trailing_episode(title: &str) -> Option<(&str, i32)> {
    let captures = TRAILING_NUMBER_RE.captures(title)?;
    let stem = captures
        .get(1)?
        .as_str()
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'));
    let ep = captures.get(2)?.as_str().parse().ok()?;
    (stem.chars().any(char::is_alphabetic) && valid_bare_episode(ep)).then_some((stem, ep))
}

fn valid_bare_episode(ep: i32) -> bool {
    (1..1900).contains(&ep) && ![480, 720, 1080, 2160].contains(&ep)
}

fn extract_bilingual_aliases(title: &str) -> Vec<String> {
    fn cjk(text: &str) -> bool {
        text.chars().filter(|ch| matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')).take(2).count() >= 2
    }
    fn latin(text: &str) -> bool {
        text.chars()
            .all(|ch| ch.is_ascii() || matches!(ch, '\u{00c0}'..='\u{024f}'))
            && text.chars().any(char::is_alphabetic)
            && (text.split_whitespace().count() >= 2
                || (text.bytes().filter(u8::is_ascii_alphabetic).count() >= 4
                    && text.bytes().any(|b| b.is_ascii_lowercase())))
    }
    let explicit: Vec<_> = title
        .split(['/', '|'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if explicit.len() > 1 && explicit.iter().any(|part| cjk(part)) {
        return explicit.into_iter().map(str::to_owned).collect();
    }
    for (idx, ch) in title.char_indices() {
        if ch.is_whitespace() {
            let left = title[..idx].trim();
            let right = title[idx..].trim();
            if (cjk(left) && latin(right)) || (latin(left) && cjk(right)) {
                return vec![left.to_owned(), right.to_owned()];
            }
        }
    }
    Vec::new()
}

fn collect_anchors(
    file_name: &str,
    parent_dir: Option<&str>,
    grandparent_dir: Option<&str>,
) -> Vec<crate::recognize::types::ExternalAnchor> {
    let mut anchors = Vec::new();
    for text in [Some(file_name), parent_dir, grandparent_dir]
        .into_iter()
        .flatten()
    {
        for anchor in extract_external_anchors(text) {
            if !anchors.contains(&anchor) {
                anchors.push(anchor);
            }
        }
    }
    anchors
}

fn strip_video_extension(file_name: &str) -> String {
    crate::recognize::l0_filter::strip_video_extension(file_name).to_owned()
}

fn normalize_delimiters(raw: &str) -> String {
    let nfkc: String = raw.nfkc().collect();
    let simplified = fold_traditional_common(&nfkc);
    let brackets = simplified
        .replace('【', "[")
        .replace('】', "]")
        .replace('［', "[")
        .replace('］', "]")
        .replace('（', "(")
        .replace('）', ")");
    let stripped = ANCHOR_STRIP_RE.replace_all(&brackets, " ");
    MULTI_SPACE_RE.replace_all(&stripped, " ").trim().to_owned()
}

fn find_dash_episode(text: &str) -> Option<(usize, i32)> {
    DASH_EP_RE.captures_iter(text).find_map(|cap| {
        let marker = cap.get(0)?;
        let digits = cap.get(1)?;
        let ep = digits.as_str().parse::<i32>().ok()?;
        let tail = &text[digits.end()..];
        (marker.start() > 0
            && (1..=2000).contains(&ep)
            && !(1900..=2099).contains(&ep)
            && ![480, 720, 1080, 2160].contains(&ep)
            && (digits.len() >= 2
                || tail.trim_start().starts_with(['[', '('])
                || TRAILING_SPEC_RE.is_match(tail)))
        .then_some((marker.start(), ep))
    })
}

fn extract_season_and_episodes(text: &str) -> (Option<i32>, Vec<i32>, bool, Option<String>) {
    if let Some(cap) = SXX_EXX_RE.captures(text) {
        let season = cap.get(1).and_then(|m| m.as_str().parse::<i32>().ok());
        let ep_start = cap.get(2).and_then(|m| m.as_str().parse::<i32>().ok());
        let ep_end = cap.get(3).and_then(|m| m.as_str().parse::<i32>().ok());
        let mut episodes = Vec::new();
        if let Some(start) = ep_start {
            if let Some(end) = ep_end
                && end >= start
                && (end - start) <= 24
            {
                episodes.extend(start..=end);
            } else {
                episodes.push(start);
            }
        }
        return (season, episodes, season == Some(0), None);
    }

    if let Some((_, season, ep)) = alternate_slot(text) {
        return (Some(season), vec![ep], season == 0, None);
    }

    if let Some(cap) = special_marker(text) {
        let ep = cap
            .get(1)
            .or_else(|| cap.get(2))
            .or_else(|| cap.get(3))
            .and_then(|m| m.as_str().parse::<i32>().ok())
            .unwrap_or(1);
        return (Some(0), vec![ep], true, None);
    }

    let zh_season = ZH_SEASON_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| parse_zh_or_digits(m.as_str()));
    let zh_episode = ZH_EPISODE_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| parse_zh_or_digits(m.as_str()));
    if zh_season.is_some() || zh_episode.is_some() {
        return (
            zh_season.or(Some(1)),
            zh_episode.into_iter().collect(),
            false,
            None,
        );
    }

    if let Some(cap) = DATE_EP_RE.captures(text)
        && let Some(date_m) = cap.get(1)
    {
        let date_str = date_m.as_str().replace('.', "-");
        return (Some(1), Vec::new(), false, Some(date_str));
    }

    if let Some(cap) = EP_ONLY_RE.captures(text)
        && let Some(ep) = cap.get(1).and_then(|m| m.as_str().parse::<i32>().ok())
    {
        return (extract_season_only(text), vec![ep], false, None);
    }

    if let Some(cap) = SUBGROUP_EP_RE.captures(text)
        && let Some(ep) = cap.get(1).and_then(|m| m.as_str().parse::<i32>().ok())
        && (1..=999).contains(&ep)
        && ep != 720
        && ep != 480
    {
        return (extract_season_only(text), vec![ep], false, None);
    }

    if let Some(ep) = CJK_EP_RE
        .captures(text)
        .and_then(|cap| cap.get(1))
        .and_then(|ep| ep.as_str().parse::<i32>().ok())
        && valid_bare_episode(ep)
    {
        return (extract_season_only(text), vec![ep], false, None);
    }

    if let Some((_, ep)) = find_dash_episode(text) {
        return (extract_season_only(text), vec![ep], false, None);
    }

    (extract_season_only(text), Vec::new(), false, None)
}

fn alternate_slot(text: &str) -> Option<(usize, i32, i32)> {
    let cap = ALT_SLOT_RE.captures(text)?;
    let season = cap.get(1).or_else(|| cap.get(3))?.as_str().parse().ok()?;
    let episode = cap.get(2).or_else(|| cap.get(4))?.as_str().parse().ok()?;
    valid_bare_episode(episode).then(|| (cap.get(0).unwrap().start(), season, episode))
}

fn alternate_season(text: &str) -> Option<i32> {
    let cap = ALT_SEASON_RE.captures(text)?;
    if let Some(value) = cap.get(1) {
        return value.as_str().parse().ok();
    }
    match cap.get(2)?.as_str().to_ascii_uppercase().as_str() {
        "II" => Some(2),
        "III" => Some(3),
        "IV" => Some(4),
        "V" => Some(5),
        _ => None,
    }
}

fn extract_season_only(text: &str) -> Option<i32> {
    if let Some(cap) = ZH_SEASON_RE.captures(text)
        && let Some(m) = cap.get(1)
    {
        return parse_zh_or_digits(m.as_str());
    }
    if let Some(cap) = SEASON_ONLY_RE.captures(text) {
        return cap
            .get(1)
            .or_else(|| cap.get(2))
            .and_then(|m| m.as_str().parse::<i32>().ok());
    }
    alternate_season(text)
}

fn is_special_dir(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower == "specials" || lower == "season 0" || lower == "season 00" || text == "特典"
}

fn is_season_folder_only(raw: &str) -> bool {
    let norm = normalize_delimiters(raw);
    let without_season = SEASON_ONLY_RE.replace_all(&norm, " ");
    let without_alt = ALT_SEASON_RE.replace_all(&without_season, " ");
    let without_zh = ZH_SEASON_RE.replace_all(&without_alt, " ");
    without_zh
        .trim_matches(|c: char| !c.is_alphanumeric())
        .is_empty()
}

fn is_root_like_dir(raw: &str) -> bool {
    matches!(
        raw.trim(),
        "" | "/"
            | "0"
            | "电影"
            | "剧集"
            | "动画"
            | "番剧"
            | "待整理"
            | "media"
            | "strm"
            | "动漫"
            | "日漫"
            | "国漫"
            | "剧场版"
            | "综艺"
            | "纪录片"
            | "电影合集"
            | "动漫合集"
    )
}

fn is_work_folder(raw: &str) -> bool {
    !is_root_like_dir(raw)
        && !is_season_folder_only(raw)
        && !is_special_dir(&normalize_delimiters(raw))
        && !["已刮削", "已经刮削", "待整理"]
            .iter()
            .any(|label| raw.contains(label))
        && !PACK_COUNT_RE.is_match(raw.trim())
}

fn is_pure_number_episode(norm: &str) -> bool {
    let trimmed = norm.trim();
    !trimmed.is_empty() && trimmed.len() <= 4 && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn bare_episode_number(normalized: &str, cleaned: &str) -> Option<i32> {
    let ep = if is_pure_number_episode(cleaned) {
        cleaned.parse().ok()?
    } else {
        LEADING_DASH_EP_RE
            .captures(normalized)?
            .get(1)?
            .as_str()
            .parse()
            .ok()?
    };
    valid_bare_episode(ep).then_some(ep)
}

fn special_marker(text: &str) -> Option<regex::Captures<'_>> {
    let captures = SPECIAL_RE.captures(text)?;
    let marker = captures.get(0)?;
    let word = marker.as_str().trim_matches(|ch: char| !ch.is_alphabetic());
    if marker.start() == 0
        && (word.eq_ignore_ascii_case("special") || word.eq_ignore_ascii_case("specials"))
        && text[marker.end()..]
            .trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '_' | '-'))
            .starts_with(char::is_alphabetic)
    {
        return None;
    }
    Some(captures)
}

fn is_generic_episode_stub(title: &str) -> bool {
    let trimmed = title.trim();
    trimmed.is_empty()
        || trimmed.chars().all(|c| c.is_ascii_digit())
        || [&*SXX_EXX_RE, &*EP_ONLY_RE, &*SPECIAL_RE]
            .iter()
            .any(|re| re.find(trimmed).is_some_and(|m| m.as_str() == trimmed))
        || is_season_folder_only(trimmed)
}

fn extract_year_safely(
    file_norm: &str,
    parent_dir: Option<&str>,
    grandparent_dir: Option<&str>,
) -> (Option<u16>, bool) {
    let mut candidate_year = find_valid_year(file_norm);
    if candidate_year.is_none()
        && let Some(p) = parent_dir.filter(|dir| is_work_folder(dir))
    {
        candidate_year = find_valid_year(&normalize_delimiters(p));
    }
    if candidate_year.is_none()
        && let Some(gp) = grandparent_dir.filter(|dir| is_work_folder(dir))
    {
        candidate_year = find_valid_year(&normalize_delimiters(gp));
    }

    // Only treat the matched year as an indivisible part of the title when stripping
    // it would leave no preceding title text (e.g. `1917.1080p.mkv`), never when a separate
    // release year follows a year-titled movie (`1917.2019` or `银翼杀手2049.2017`).
    if let Some(y) = candidate_year {
        let y_str = y.to_string();
        let paren_y = format!("({y_str})");
        let bracket_y = format!("[{y_str}]");
        if !file_norm.contains(&paren_y) && !file_norm.contains(&bracket_y) {
            let cut = file_norm.split(&y_str).next().unwrap_or("").trim();
            if cut.is_empty() {
                return (Some(y), true);
            }
        }
        return (Some(y), false);
    }

    (None, false)
}

fn find_valid_year(text: &str) -> Option<u16> {
    let mut found = None;
    for cap in YEAR_RE.captures_iter(text) {
        if let Some(m) = cap.get(1)
            && let Ok(year) = m.as_str().parse::<u16>()
            && (1900..=2099).contains(&year)
        {
            // Check boundary without consuming trailing delimiter so consecutive years (e.g. `1917.2019`) both match
            let tail = &text[m.end()..];
            let has_valid_delimiter = tail.chars().next().is_none_or(|ch| {
                matches!(
                    ch,
                    ' ' | '.' | '_' | '-' | '[' | ']' | '(' | ')' | '【' | '】'
                )
            });
            if !has_valid_delimiter {
                continue;
            }
            found = Some(year);
        }
    }
    found
}

fn extract_title_candidate(
    norm: &str,
    year: Option<u16>,
    year_is_title_part: bool,
    release_group: Option<&str>,
) -> String {
    let mut s = norm.to_owned();
    if let Some(group) = release_group {
        let prefixed = format!("[{group}]");
        if s.starts_with(&prefixed) {
            s = s[prefixed.len()..].trim().to_owned();
        }
    } else if let Some(cap) = BRACKET_GROUP_RE.captures(&s)
        && let Some(full_m) = cap.get(0)
        && let Some(inner) = cap.get(1)
        && !YEAR_RE.is_match(inner.as_str())
    {
        s = s[full_m.end()..].trim().to_owned();
    }

    while let Some(cap) = BRACKET_GROUP_RE.captures(&s) {
        let full = cap.get(0).unwrap();
        let inner = cap.get(1).unwrap().as_str();
        let after = s[full.end()..].trim();
        if after.is_empty()
            || ![&*TRAILING_SPEC_RE, &*PACK_TAG_RE]
                .iter()
                .any(|re| re.find(inner).is_some_and(|m| m.as_str().trim() == inner))
        {
            break;
        }
        s = after.to_owned();
    }

    // Cut at the earliest structural separator (SxxExx, SP, date episode, or trailing spec tag).
    let mut cut_idx = find_dash_episode(&s).map_or(s.len(), |(idx, _)| idx);
    if let Some((idx, _, _)) = alternate_slot(&s) {
        cut_idx = cut_idx.min(idx);
    }
    for re in [
        &*SXX_EXX_RE,
        &*ALT_SEASON_RE,
        &*CJK_EP_RE,
        &*SEASON_ONLY_RE,
        &*ZH_SEASON_RE,
        &*ZH_EPISODE_RE,
        &*DATE_EP_RE,
        &*EP_ONLY_RE,
        &*SUBGROUP_EP_RE,
    ] {
        if let Some(m) = re.find(&s) {
            cut_idx = cut_idx.min(m.start());
        }
    }
    if let Some(marker) = special_marker(&s).and_then(|cap| cap.get(0)) {
        cut_idx = cut_idx.min(marker.start());
    }
    if let Some(marker) = TRAILING_SPEC_RE.find(&s).filter(|m| m.start() > 0) {
        cut_idx = cut_idx.min(marker.start());
    }
    if let Some(m) = PACK_TAG_RE.find(&s).filter(|m| m.start() > 0) {
        cut_idx = cut_idx.min(m.start());
    }
    if let Some(y) = year
        && !year_is_title_part
    {
        let y_str = y.to_string();
        for needle in [format!("({y_str})"), format!("[{y_str}]"), y_str] {
            if let Some(pos) = s.find(&needle)
                && pos > 0
            {
                cut_idx = cut_idx.min(pos);
            }
        }
    }

    let head = &s[..cut_idx];
    let spaced = head
        .replace(['.', '_'], " ")
        .replace(['[', ']', '(', ')'], " ");
    let cleaned = MULTI_SPACE_RE.replace_all(&spaced, " ");
    cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '-' || c == '·')
        .to_owned()
}

#[allow(clippy::too_many_lines)]
fn extract_spec_tags(norm: &str, parent_dir: Option<&str>) -> MediaSpecTags {
    let mut combined = norm.to_owned();
    if let Some(parent) = parent_dir {
        combined.push(' ');
        combined.push_str(parent);
    }
    let lower = combined.to_ascii_lowercase();

    let resolution = if lower.contains("2160p") || lower.contains("4k") || lower.contains("uhd") {
        Some("2160p".to_owned())
    } else if lower.contains("1080p") || lower.contains("1080i") {
        Some("1080p".to_owned())
    } else if lower.contains("720p") {
        Some("720p".to_owned())
    } else if lower.contains("480p") {
        Some("480p".to_owned())
    } else {
        None
    };

    let source = if lower.contains("remux") || lower.contains("bdremux") {
        Some("Remux".to_owned())
    } else if lower.contains("bluray") || lower.contains("blu-ray") || lower.contains("bdrip") {
        Some("BluRay".to_owned())
    } else if lower.contains("web-dl") || lower.contains("webdl") {
        Some("WEB-DL".to_owned())
    } else if lower.contains("webrip") {
        Some("WEBRip".to_owned())
    } else if lower.contains("hdtv") {
        Some("HDTV".to_owned())
    } else {
        None
    };

    let has_dv = lower.contains("dovi")
        || lower.contains("dolby vision")
        || lower.contains("dolby.vision")
        || contains_token(&lower, "dv");
    let has_hdr10p = lower.contains("hdr10+") || lower.contains("hdr10plus");
    let has_hdr10 = lower.contains("hdr10") || lower.contains("hdr");
    let has_hlg = lower.contains("hlg");
    let dynamic_range =
        crate::probe::classify_hdr_label(has_dv, has_hdr10p, has_hdr10, has_hlg).map(str::to_owned);

    let video_codec = if lower.contains("x265")
        || lower.contains("h265")
        || lower.contains("h.265")
        || lower.contains("hevc")
    {
        Some("HEVC".to_owned())
    } else if lower.contains("av1") {
        Some("AV1".to_owned())
    } else if lower.contains("x264")
        || lower.contains("h264")
        || lower.contains("h.264")
        || lower.contains("avc")
    {
        Some("H264".to_owned())
    } else {
        None
    };

    let audio_codec = if lower.contains("truehd") && lower.contains("atmos") {
        Some("TrueHD.Atmos".to_owned())
    } else if lower.contains("truehd") {
        Some("TrueHD".to_owned())
    } else if lower.contains("dts-hd") || lower.contains("dtshd") {
        Some("DTS-HD.MA".to_owned())
    } else if (lower.contains("ddp") || lower.contains("eac3")) && lower.contains("atmos") {
        Some("DDP.Atmos".to_owned())
    } else if lower.contains("ddp") || lower.contains("eac3") {
        Some("DDP".to_owned())
    } else if lower.contains("flac") {
        Some("FLAC".to_owned())
    } else if lower.contains("aac") {
        Some("AAC".to_owned())
    } else {
        None
    };

    let subtitle_tag = if combined.contains("特效中字") {
        Some("特效中字".to_owned())
    } else if combined.contains("简繁内封") || (lower.contains("chs") && lower.contains("cht"))
    {
        Some("简繁中字".to_owned())
    } else if combined.contains("中字")
        || combined.contains("简中")
        || combined.contains("繁中")
        || contains_token(&lower, "chs")
        || contains_token(&lower, "cht")
    {
        Some("中字".to_owned())
    } else {
        None
    };

    let edition = if lower.contains("director's cut") || lower.contains("directors.cut") {
        Some("Director's Cut".to_owned())
    } else if contains_token(&lower, "imax") {
        Some("IMAX".to_owned())
    } else if contains_token(&lower, "extended") {
        Some("Extended".to_owned())
    } else {
        None
    };

    let release_group = extract_release_group(norm);

    MediaSpecTags {
        resolution,
        source,
        dynamic_range,
        video_codec,
        audio_codec,
        subtitle_tag,
        edition,
        release_group,
    }
}

fn extract_release_group(norm: &str) -> Option<String> {
    if let Some(cap) = BRACKET_GROUP_RE.captures(norm)
        && let Some(inner) = cap.get(1)
    {
        let candidate = inner.as_str().trim();
        if !candidate.is_empty()
            && !TRAILING_SPEC_RE.is_match(candidate)
            && !PACK_TAG_RE.is_match(candidate)
            && !YEAR_RE.is_match(candidate)
        {
            return Some(candidate.to_owned());
        }
    }
    if let Some((_, tail)) = norm.rsplit_once('-') {
        let clean = tail.trim();
        if !clean.is_empty()
            && clean.len() <= 24
            && !clean.contains(' ')
            && clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !clean.chars().all(|c| c.is_ascii_digit())
            && !TRAILING_SPEC_RE.is_match(clean)
        {
            return Some(clean.to_owned());
        }
    }
    None
}

fn contains_token(haystack: &str, token: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == token)
}

fn fold_traditional_common(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '話' => '话',
            '電' => '电',
            '劇' => '剧',
            '國' => '国',
            '語' => '语',
            '體' => '体',
            '龍' => '龙',
            '門' => '门',
            '開' => '开',
            '關' => '关',
            '風' => '风',
            '雲' => '云',
            '俠' => '侠',
            '戰' => '战',
            '無' => '无',
            '間' => '间',
            '殺' => '杀',
            '萬' => '万',
            '華' => '华',
            '東' => '东',
            '愛' => '爱',
            '變' => '变',
            '學' => '学',
            '園' => '园',
            '滅' => '灭',
            '進' => '进',
            '擊' => '击',
            '靈' => '灵',
            '異' => '异',
            '動' => '动',
            '畫' => '画',
            '簡' => '简',
            '繁' => '繁',
            '雙' => '双',
            '專' => '专',
            other => fold_extra_title_char(other),
        })
        .collect()
}

fn fold_extra_title_char(ch: char) -> char {
    match ch {
        '銀' => '银',
        '偵' => '侦',
        '鋼' => '钢',
        '術' => '术',
        '鍊' => '链',
        '獵' => '猎',
        '齊' => '齐',
        '遊' => '游',
        '櫻' => '樱',
        '劍' => '剑',
        '聖' => '圣',
        '鬥' => '斗',
        '騎' => '骑',
        '傳' => '传',
        '說' => '说',
        '機' => '机',
        '網' => '网',
        '貓' => '猫',
        '獸' => '兽',
        '終' => '终',
        '結' => '结',
        '轉' => '转',
        '複' => '复',
        '衛' => '卫',
        '夢' => '梦',
        '時' => '时',
        '鐵' => '铁',
        '煉' => '炼',
        '藥' => '药',
        '師' => '师',
        '記' => '记',
        '錄' => '录',
        '書' => '书',
        '館' => '馆',
        '會' => '会',
        '長' => '长',
        '對' => '对',
        '決' => '决',
        '極' => '极',
        '惡' => '恶',
        '誕' => '诞',
        '歲' => '岁',
        '與' => '与',
        '場' => '场',
        '藍' => '蓝',
        '刪' => '删',
        '續' => '续',
        '載' => '载',
        '羅' => '罗',
        '賽' => '赛',
        '寶' => '宝',
        '盜' => '盗',
        '澤' => '泽',
        '傑' => '杰',
        '粵' => '粤',
        '數' => '数',
        '飛' => '飞',
        '鐘' => '钟',
        '遠' => '远',
        '來' => '来',
        '頭' => '头',
        '獨' => '独',
        '歸' => '归',
        '觀' => '观',
        '尋' => '寻',
        '歷' => '历',
        '險' => '险',
        '劃' => '划',
        '錯' => '错',
        '隱' => '隐',
        '祕' => '秘',
        '線' => '线',
        '劉' => '刘',
        '緣' => '缘',
        '謎' => '谜',
        '貝' => '贝',
        '賊' => '贼',
        '義' => '义',
        '詩' => '诗',
        '軍' => '军',
        '詭' => '诡',
        '淚' => '泪',
        '殘' => '残',
        other => other,
    }
}

/// Deterministic Chinese numeral state machine (`第一季` / `第十二集` / `第03话`).
fn parse_zh_or_digits(token: &str) -> Option<i32> {
    let trimmed = token.trim();
    if let Ok(num) = trimmed.parse::<i32>() {
        return Some(num);
    }
    let mut total = 0_i32;
    let mut current = 0_i32;
    for ch in trimmed.chars() {
        let digit = match ch {
            '零' => Some(0),
            '一' => Some(1),
            '二' | '两' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        };
        if let Some(d) = digit {
            current = d;
            continue;
        }
        match ch {
            '十' => {
                let mult = if current == 0 { 1 } else { current };
                total = total.saturating_add(mult * 10);
                current = 0;
            }
            '百' => {
                let mult = if current == 0 { 1 } else { current };
                total = total.saturating_add(mult * 100);
                current = 0;
            }
            _ => return None,
        }
    }
    Some(total.saturating_add(current))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anime_pack_tags_leave_titles_and_episode_evidence_intact() {
        for (name, title) in [
            ("[1080p][简繁中字] 葬送的芙莉莲 S01E01.mkv", "葬送的芙莉莲"),
            ("[VCB-Studio][1080p][CHS] Frieren - 01.mkv", "Frieren"),
            ("[完结][1080p] 凡人修仙传 全124集 完结 4K.mkv", "凡人修仙传"),
        ] {
            let p = parse_media_filename(name, None, None);
            assert_eq!(p.title, title, "{name}");
            assert_eq!(
                p.episodes,
                if title == "凡人修仙传" {
                    vec![]
                } else {
                    vec![1]
                }
            );
            assert_eq!(
                p.spec_tags.release_group.as_deref(),
                (title == "Frieren").then_some("VCB-Studio")
            );
        }
        let p = parse_media_filename("S01E01.mkv", Some("鬼灭之刃 (2019) 中日双语 完结"), None);
        assert_eq!(p.title, "鬼灭之刃");
    }

    #[test]
    fn disc_image_names_parse_like_video_files() {
        let p = parse_media_filename(
            "Avatar.2009.2160p.UHD.BluRay.HEVC.TrueHD-FGT.iso",
            None,
            None,
        );
        assert_eq!(p.title, "Avatar");
        assert_eq!(p.year, Some(2009));
        assert!(p.spec_tags.resolution.is_some());
        assert_eq!(p.spec_tags.release_group.as_deref(), Some("FGT"));
    }

    #[test]
    fn alternate_episode_and_season_markers() {
        for (name, folder, season, episode) in [
            ("1x05.mkv", "鬼灭之刃", 1, 5),
            ("S01.05.mkv", "鬼灭之刃", 1, 5),
            ("Episode 05.mkv", "第二期", 2, 5),
            ("#05.mkv", "2nd Season", 2, 5),
            ("01话.mkv", "Season II", 2, 1),
            ("[01话].mkv", "鬼灭之刃", 1, 1),
        ] {
            let p = parse_media_filename(name, Some(folder), Some("鬼灭之刃"));
            assert_eq!(
                (
                    p.title.as_str(),
                    p.season.unwrap_or(1),
                    p.episodes.as_slice()
                ),
                ("鬼灭之刃", season, &[episode][..]),
                "{name}"
            );
        }
        assert!(
            parse_media_filename("鬼灭之刃 全12集.mkv", None, None)
                .episodes
                .is_empty()
        );
    }

    #[test]
    fn explicit_aliases_and_title_folding() {
        for (name, aliases) in [
            (
                "葬送的芙莉莲 / Sousou no Frieren S01E01.mkv",
                ["葬送的芙莉莲", "Sousou no Frieren"],
            ),
            ("航海王 | ワンピース S01E01.mkv", ["航海王", "ワンピース"]),
        ] {
            assert_eq!(
                parse_media_filename(name, None, None).title_aliases,
                aliases
            );
        }
        let movie = parse_media_filename("鬼灭之刃 剧场版.mkv", None, None);
        assert_eq!(movie.kind_hint, MediaKindHint::Movie);
        assert_eq!(movie.title_aliases, ["鬼灭之刃"]);
        for (a, b) in [
            ("銀魂", "银魂"),
            ("進擊的巨人", "进击的巨人"),
            ("名偵探柯南", "名侦探柯南"),
            ("鋼之鍊金術師", "钢之链金术师"),
        ] {
            assert_eq!(loose_title(a), loose_title(b));
        }
    }

    #[test]
    fn trailing_number_requires_series_folder_and_sibling_evidence() {
        let p = parse_media_filename_with_siblings(
            "凡人修仙传 01.mkv",
            Some("凡人修仙传"),
            None,
            &["凡人修仙传 02.mkv".into()],
        );
        assert_eq!(p.title, "凡人修仙传");
        assert_eq!(p.episodes, [1]);
        for name in ["Dune 2.mkv", "300.2006.mkv", "Blade Runner 2049.mkv"] {
            assert!(
                parse_media_filename_with_siblings(
                    name,
                    Some("电影"),
                    None,
                    &["Dune 01.mkv".into()]
                )
                .episodes
                .is_empty(),
                "{name}"
            );
        }
    }

    #[test]
    fn recognizes_fansub_and_share_pack_names_without_cutting_legitimate_titles() {
        let pack = Some("动漫 已经刮削整理 394部");
        let input = parse_media_filename(
            "DT战士.DT.Eightron.1998.S01E24.720p.DVDrip.x265.AC3.mkv",
            pack,
            None,
        );
        assert_eq!(input.title, "DT战士 DT Eightron");
        assert_eq!(input.title_aliases, ["DT战士", "DT Eightron"]);
        assert_eq!(
            (input.year, input.season, input.episodes),
            (Some(1998), Some(1), vec![24])
        );
        assert_eq!(input.alternate_title, None);
        assert_eq!(
            parse_media_filename("12.mkv", Some("DT战士"), pack).title,
            "DT战士"
        );
        assert_eq!(
            parse_media_filename("SP01.mkv", Some("Specials"), Some("DT战士")).title,
            "DT战士"
        );
        let fansub = parse_media_filename("[Group] Frieren - 01v2 [Ma10p_1080p].mkv", None, None);
        assert_eq!(
            (fansub.title.as_str(), fansub.episodes.as_slice()),
            ("Frieren", &[1][..])
        );
        for (file, title) in [
            ("Film - 2.mkv", "Film - 2"),
            ("Film - 1984.mkv", "Film"),
            ("Film - 1080p.mkv", "Film"),
            ("Film - 1080.mkv", "Film - 1080"),
        ] {
            let parsed = parse_media_filename(file, None, None);
            assert_eq!(parsed.title, title);
            assert!(parsed.episodes.is_empty());
        }
        assert!(
            parse_media_filename("机动战士高达 SEED.S01E01.mkv", None, None)
                .title_aliases
                .is_empty()
        );
    }

    #[test]
    fn episode_only_files_use_the_series_folder() {
        for (name, parent, grandparent, season) in [
            ("S01E01.mkv", "绝命毒师 (2008)", None, 1),
            (
                "s01e01.1080p.WEB-DL.mkv",
                "Season 01 [1080p]",
                Some("绝命毒师 (2008)"),
                1,
            ),
            ("S01E01 - 试播集.1080p.mkv", "绝命毒师 S01", None, 1),
            ("S01E01v2.mkv", "绝命毒师", None, 1),
            ("E01 - 序章.mkv", "Season 02", Some("绝命毒师"), 2),
            ("第一集.mp4", "绝命毒师", None, 1),
            ("01.1080p.mkv", "S02.WEB-DL", Some("绝命毒师"), 2),
            ("01 - 序章.mkv", "绝命毒师", None, 1),
            ("SP01 - 特典.mkv", "Specials [BD]", Some("绝命毒师"), 0),
            ("[Sub][01].mkv", "绝命毒师", None, 1),
        ] {
            let parsed = parse_media_filename(name, Some(parent), grandparent);
            assert_eq!(parsed.title, "绝命毒师", "{name}");
            assert_eq!(parsed.season.or(Some(1)), Some(season), "{name}");
            assert_eq!(parsed.episodes, [1], "{name}");
            assert_eq!(parsed.kind_hint, MediaKindHint::Series, "{name}");
        }
    }

    #[test]
    fn retains_named_works_that_resemble_episode_markers() {
        assert_eq!(
            parse_media_filename("Special Ops.S01E01.mkv", None, None).title,
            "Special Ops"
        );
        for (file, folder, title) in [
            ("300.2006.1080p.mkv", Some("300 (2006)"), "300"),
            ("12 Angry Men.1957.mkv", None, "12 Angry Men"),
        ] {
            let parsed = parse_media_filename(file, folder, None);
            assert_eq!(parsed.title, title);
            assert_eq!(parsed.kind_hint, MediaKindHint::Movie);
            assert!(parsed.episodes.is_empty());
        }
    }

    #[test]
    fn folder_title_becomes_alternate_title() {
        let shared = parse_media_filename(
            "A Record of a Mortal's Journey to Immortality.2020.S01E198.2160p.BILI.WEB-DL.SDR.AVC.AAC 2.0.mkv",
            Some("凡人修仙传"),
            Some("0"),
        );
        assert_eq!(
            shared.title,
            "A Record of a Mortal's Journey to Immortality"
        );
        assert_eq!(shared.alternate_title.as_deref(), Some("凡人修仙传"));
        assert_eq!(
            (shared.season, shared.episodes.as_slice()),
            (Some(1), &[198][..])
        );

        let nested =
            parse_media_filename("Frieren.S01E01.mkv", Some("Season 1"), Some("葬送的芙莉莲"));
        assert_eq!(nested.alternate_title.as_deref(), Some("葬送的芙莉莲"));

        let same = parse_media_filename("Dune.2021.2160p.mkv", Some("Dune (2021)"), None);
        assert_eq!(same.alternate_title, None);
    }

    #[test]
    fn parses_movies_series_chinese_numerals_and_parent_fallback() {
        let movie = parse_media_filename(
            "Dune.Part.Two.2024.2160p.WEB-DL.DV.HDR10+.HEVC.TrueHD.Atmos-FLUX.mkv",
            None,
            None,
        );
        assert_eq!(movie.title, "Dune Part Two");
        assert_eq!(movie.year, Some(2024));
        assert_eq!(movie.kind_hint, MediaKindHint::Movie);
        assert_eq!(movie.spec_tags.resolution.as_deref(), Some("2160p"));
        assert_eq!(movie.spec_tags.source.as_deref(), Some("WEB-DL"));
        assert_eq!(movie.spec_tags.dynamic_range.as_deref(), Some("DV HDR10+"));
        assert_eq!(movie.spec_tags.video_codec.as_deref(), Some("HEVC"));
        assert_eq!(movie.spec_tags.audio_codec.as_deref(), Some("TrueHD.Atmos"));
        assert_eq!(movie.spec_tags.release_group.as_deref(), Some("FLUX"));

        let year_title = parse_media_filename("1917.2019.1080p.BluRay.x264.mkv", None, None);
        assert_eq!(year_title.title, "1917");
        assert_eq!(year_title.year, Some(2019));

        let br2049 = parse_media_filename("银翼杀手2049.2017.2160p.Remux.mkv", None, None);
        assert_eq!(br2049.title, "银翼杀手2049");
        assert_eq!(br2049.year, Some(2017));

        let anime = parse_media_filename(
            "【LoliHouse】葬送的芙莉莲 [01v2][1080p][CHS].mkv",
            None,
            None,
        );
        assert_eq!(anime.title, "葬送的芙莉莲");
        assert_eq!(anime.episodes, vec![1]);
        assert_eq!(anime.spec_tags.release_group.as_deref(), Some("LoliHouse"));
        assert_eq!(anime.spec_tags.subtitle_tag.as_deref(), Some("中字"));

        let zh_ep = parse_media_filename("庆余年 第二季 第十二集.mp4", None, None);
        assert_eq!(zh_ep.title, "庆余年");
        assert_eq!(zh_ep.season, Some(2));
        assert_eq!(zh_ep.episodes, vec![12]);

        let stub = parse_media_filename("05.mkv", Some("Season 02"), Some("Severance (2022)"));
        assert_eq!(stub.title, "Severance");
        assert_eq!(stub.year, Some(2022));
        assert_eq!(stub.season, Some(2));
        assert_eq!(stub.episodes, vec![5]);
    }
}
