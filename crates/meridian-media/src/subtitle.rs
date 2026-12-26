//! External (sidecar) subtitle helpers for FR-05: charset decoding, language tagging, and `WebVTT` conversion.
//!
//! Everything here is pure so it can be unit-tested without storage or network access.

use std::fmt::Write as _;

/// Largest sidecar subtitle Meridian will fetch and cache (`I-05` text subtitle cap).
pub const MAX_SUBTITLE_FETCH_BYTES: usize = 10 * 1024 * 1024;

/// Decodes raw subtitle bytes into UTF-8 text with LF line endings.
///
/// Order: BOM (UTF-8 / UTF-16LE / UTF-16BE) → strict UTF-8 → GB18030 → Big5 → lossy GB18030.
#[must_use]
pub fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    let text = if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let body = bytes.get(bom_len..).unwrap_or_default();
        encoding.decode_without_bom_handling(body).0.into_owned()
    } else if let Ok(utf8) = std::str::from_utf8(bytes) {
        utf8.to_owned()
    } else if let Some(text) =
        encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(bytes)
    {
        text.into_owned()
    } else if let Some(text) =
        encoding_rs::BIG5.decode_without_bom_handling_and_without_replacement(bytes)
    {
        text.into_owned()
    } else {
        encoding_rs::GB18030
            .decode_without_bom_handling(bytes)
            .0
            .into_owned()
    };
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\0', "")
}

/// Language guessed from a subtitle file name: BCP-47-ish code plus a display label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleLanguage {
    pub code: Option<&'static str>,
    pub label: &'static str,
}

const UNKNOWN_LANGUAGE: SubtitleLanguage = SubtitleLanguage {
    code: None,
    label: "字幕",
};

const LANGUAGE_TAGS: &[(&[&str], Option<&str>, &str)] = &[
    (
        &[
            "chs&eng",
            "chs_eng",
            "chs+eng",
            "sc&en",
            "简英",
            "中英",
            "双语",
            "简体&英文",
        ],
        Some("zh-Hans"),
        "简英双语",
    ),
    (
        &["cht&eng", "cht_eng", "cht+eng", "tc&en", "繁英"],
        Some("zh-Hant"),
        "繁英双语",
    ),
    (
        &[
            "chs",
            "sc",
            "zh-cn",
            "zh-hans",
            "zh_cn",
            "zh_hans",
            "gb",
            "简体",
            "简中",
            "简体中文",
            "简",
        ],
        Some("zh-Hans"),
        "简体中文",
    ),
    (
        &[
            "cht",
            "tc",
            "zh-tw",
            "zh-hk",
            "zh-hant",
            "zh_tw",
            "zh_hant",
            "big5",
            "繁体",
            "繁體",
            "繁中",
            "繁体中文",
            "繁",
        ],
        Some("zh-Hant"),
        "繁体中文",
    ),
    (
        &["zh", "chi", "zho", "chinese", "中文", "中字"],
        Some("zh"),
        "中文",
    ),
    (
        &["eng", "en", "english", "英文", "英"],
        Some("en"),
        "English",
    ),
    (
        &["jpn", "ja", "jp", "japanese", "日文", "日"],
        Some("ja"),
        "日本語",
    ),
    (&["kor", "ko", "korean", "韩文"], Some("ko"), "한국어"),
];

/// Guesses the subtitle language from the trailing tokens of its file name (e.g. `Movie.chs.srt`).
#[must_use]
pub fn detect_subtitle_language(file_name: &str) -> SubtitleLanguage {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let lower = stem.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(['.', ' ', '[', ']', '(', ')', '【', '】'])
        .filter(|t| !t.is_empty())
        .collect();
    for token in tokens.iter().rev().take(3) {
        for (tags, code, label) in LANGUAGE_TAGS {
            if tags.contains(token) {
                return SubtitleLanguage { code: *code, label };
            }
        }
    }
    UNKNOWN_LANGUAGE
}

/// Preference order for picking the default track: Simplified Chinese first, unknown last.
#[must_use]
pub fn language_rank(code: Option<&str>) -> u8 {
    match code {
        Some("zh-Hans") => 0,
        Some("zh") => 1,
        Some("zh-Hant") => 2,
        Some(_) => 3,
        None => 4,
    }
}

/// Display plan for one sidecar subtitle of a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSubtitle {
    pub file_name: String,
    pub format: &'static str,
    pub language: Option<&'static str>,
    pub label: String,
    pub is_default: bool,
    pub sort_order: i32,
}

/// Orders a video's sidecar subtitles (same-stem first, then Chinese before others), numbers duplicate
/// labels, and marks the first Chinese track as default.
#[must_use]
pub fn plan_subtitles<'a>(
    video_name: &str,
    file_names: impl IntoIterator<Item = &'a str>,
) -> Vec<PlannedSubtitle> {
    let video_stem = video_name
        .rsplit_once('.')
        .map_or(video_name, |(s, _)| s)
        .to_lowercase();
    let mut entries: Vec<(bool, SubtitleLanguage, &'static str, &str)> = file_names
        .into_iter()
        .filter_map(|name| {
            let ext = name.rsplit_once('.').map(|(_, e)| e)?;
            let format = subtitle_format(ext)?;
            let same_stem = name.to_lowercase().starts_with(&video_stem);
            Some((same_stem, detect_subtitle_language(name), format, name))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(language_rank(a.1.code).cmp(&language_rank(b.1.code)))
            .then(a.3.cmp(b.3))
    });

    let mut seen: Vec<(&'static str, u32)> = Vec::new();
    let mut planned = Vec::with_capacity(entries.len());
    for (idx, (_, lang, format, name)) in entries.into_iter().enumerate() {
        let count = if let Some(slot) = seen.iter_mut().find(|(l, _)| *l == lang.label) {
            slot.1 += 1;
            slot.1
        } else {
            seen.push((lang.label, 1));
            1
        };
        let label = if count == 1 {
            lang.label.to_owned()
        } else {
            format!("{} {count}", lang.label)
        };
        planned.push(PlannedSubtitle {
            file_name: name.to_owned(),
            format,
            language: lang.code,
            label,
            is_default: idx == 0 && language_rank(lang.code) <= 2,
            sort_order: i32::try_from(idx).unwrap_or(i32::MAX),
        });
    }
    planned
}

/// Name of a subtitle beside its `.strm`: `{stem}.zh-CN.srt`, or `{stem}.2.zh-CN.srt` for the
/// second of the same language and format. The language stays last, where media servers look
/// for it.
#[must_use]
pub fn export_file_name(stem: &str, language: Option<&str>, format: &str, nth: usize) -> String {
    let suffix = match language {
        Some("zh-Hans") => format!("zh-CN.{format}"),
        Some("zh-Hant") => format!("zh-TW.{format}"),
        Some(code) => format!("{code}.{format}"),
        None => format.to_owned(),
    };
    if nth <= 1 {
        format!("{stem}.{suffix}")
    } else {
        format!("{stem}.{nth}.{suffix}")
    }
}

/// [`export_file_name`] for all subtitles of a video, given each one's language and format in
/// display order.
#[must_use]
pub fn export_file_names<'a>(
    stem: &str,
    subtitles: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (language, format) in subtitles {
        let mut nth = 1;
        let mut name = export_file_name(stem, language, format, nth);
        while names.contains(&name) {
            nth += 1;
            name = export_file_name(stem, language, format, nth);
        }
        names.push(name);
    }
    names
}

/// Normalizes a sidecar extension to one of `srt` / `ass` / `ssa` / `vtt`.
#[must_use]
pub fn subtitle_format(extension: &str) -> Option<&'static str> {
    match extension.to_ascii_lowercase().as_str() {
        "srt" => Some("srt"),
        "ass" => Some("ass"),
        "ssa" => Some("ssa"),
        "vtt" => Some("vtt"),
        _ => None,
    }
}

/// Converts decoded subtitle text of `format` into a `WebVTT` document for browser `<track>` playback.
#[must_use]
pub fn to_webvtt(format: &str, text: &str) -> String {
    match format {
        "vtt" => {
            if text.trim_start_matches('\u{feff}').starts_with("WEBVTT") {
                text.to_owned()
            } else {
                format!("WEBVTT\n\n{text}")
            }
        }
        "ass" | "ssa" => ass_to_vtt(text),
        _ => srt_to_vtt(text),
    }
}

/// Parses `H:MM:SS,mmm` / `H:MM:SS.cc` style timestamps into milliseconds.
pub(crate) fn parse_timestamp_ms(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let (hms, frac) = raw
        .rsplit_once([',', '.'])
        .map_or((raw, ""), |(a, b)| (a, b));
    let mut parts = hms.split(':').rev();
    let secs: u64 = parts.next()?.trim().parse().ok()?;
    let mins: u64 = parts.next().map_or(Some(0), |p| p.trim().parse().ok())?;
    let hours: u64 = parts.next().map_or(Some(0), |p| p.trim().parse().ok())?;
    let frac_ms = if frac.is_empty() {
        0
    } else {
        let digits: String = frac
            .chars()
            .take_while(char::is_ascii_digit)
            .take(3)
            .collect();
        let value: u64 = digits.parse().ok()?;
        match digits.len() {
            1 => value * 100,
            2 => value * 10,
            _ => value,
        }
    };
    Some(((hours * 60 + mins) * 60 + secs) * 1000 + frac_ms)
}

pub(crate) fn format_timestamp(ms: u64, sep: char) -> String {
    let hours = ms / 3_600_000;
    let mins = (ms / 60_000) % 60;
    let secs = (ms / 1000) % 60;
    let millis = ms % 1000;
    format!("{hours:02}:{mins:02}:{secs:02}{sep}{millis:03}")
}

pub(crate) fn parse_cue_timing(line: &str) -> Option<(u64, u64)> {
    let (start, rest) = line.split_once("-->")?;
    let end = rest.split_whitespace().next().unwrap_or_default();
    Some((parse_timestamp_ms(start)?, parse_timestamp_ms(end)?))
}

/// Removes ASS-style `{...}` override blocks that some SRT files also carry (e.g. `{\an8}`).
pub(crate) fn strip_override_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0_u32;
    for ch in text.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Converts SRT text into `WebVTT`, normalizing timing lines and dropping `{\...}` override tags.
#[must_use]
pub fn srt_to_vtt(text: &str) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for line in text.trim_start_matches('\u{feff}').lines() {
        if let Some((s, e)) = parse_cue_timing(line) {
            let _ = writeln!(
                out,
                "{} --> {}",
                format_timestamp(s, '.'),
                format_timestamp(e, '.')
            );
            continue;
        }
        out.push_str(&strip_override_blocks(line));
        out.push('\n');
    }
    out
}

/// Numpad alignment (`1`–`9`, `2` = bottom centre) from a legacy SSA `\a` / `[V4 Styles]` value.
fn legacy_alignment(a: u8) -> u8 {
    match a {
        1..=3 => a,
        5..=7 => a + 2,
        9..=11 => a - 5,
        _ => 2,
    }
}

/// What the override blocks of one dialogue line say about its placement.
#[derive(Default)]
struct LineLayout {
    align: Option<u8>,
    pos: Option<(f64, f64)>,
    drawing: bool,
}

/// Renders one ASS dialogue text as `WebVTT` cue text: override blocks are dropped except
/// italic / bold / underline, `\N` / `\n` become line breaks, `\h` a space. Returns the cue
/// text, the visible characters only, and the placement tags found.
fn render_ass_text(raw: &str) -> (String, String, LineLayout) {
    let mut out = String::with_capacity(raw.len());
    let mut visible = String::new();
    let mut layout = LineLayout::default();
    let mut open: Vec<char> = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let mut block = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    block.push(c);
                }
                for tag in block.split('\\').map(str::trim).filter(|t| !t.is_empty()) {
                    apply_override(tag, &mut layout, &mut open, &mut out);
                }
            }
            '\\' if matches!(chars.peek(), Some('N' | 'n')) => {
                chars.next();
                out.push('\n');
                visible.push('\n');
            }
            '\\' if chars.peek() == Some(&'h') => {
                chars.next();
                out.push(' ');
                visible.push(' ');
            }
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
        if !matches!(ch, '{' | '\\') {
            visible.push(ch);
        }
    }
    while let Some(t) = open.pop() {
        let _ = write!(out, "</{t}>");
    }
    (out, visible, layout)
}

fn apply_override(tag: &str, layout: &mut LineLayout, open: &mut Vec<char>, out: &mut String) {
    let args = |rest: &str| -> Vec<f64> {
        rest.trim_start_matches('(')
            .trim_end_matches(')')
            .split(',')
            .filter_map(|v| v.trim().parse().ok())
            .collect()
    };
    if let Some(rest) = tag.strip_prefix("pos") {
        if let [x, y, ..] = args(rest)[..] {
            layout.pos.get_or_insert((x, y));
        }
    } else if let Some(rest) = tag.strip_prefix("move") {
        if let [x, y, ..] = args(rest)[..] {
            layout.pos.get_or_insert((x, y));
        }
    } else if let Some(rest) = tag.strip_prefix("an") {
        if let Ok(a @ 1..=9) = rest.trim().parse::<u8>() {
            layout.align.get_or_insert(a);
        }
    } else if let Some(rest) = tag.strip_prefix('a') {
        if let Ok(a) = rest.trim().parse::<u8>() {
            layout.align.get_or_insert(legacy_alignment(a));
        }
    } else if let Some(rest) = tag.strip_prefix('p') {
        // `\p1`… switch to vector drawing mode: shape commands, not readable text.
        if rest.trim().parse::<u8>().is_ok_and(|n| n > 0) {
            layout.drawing = true;
        }
    } else if let [flag @ ('i' | 'b' | 'u')] = tag.chars().collect::<Vec<_>>()[..] {
        toggle(open, out, flag, false);
    } else if let Some((flag, value)) = tag
        .chars()
        .next()
        .filter(|c| matches!(c, 'i' | 'b' | 'u'))
        .zip(tag.get(1..).and_then(|v| v.trim().parse::<u32>().ok()))
    {
        toggle(open, out, flag, value != 0);
    }
}

/// Opens or closes an `<i>` / `<b>` / `<u>` span.
fn toggle(open: &mut Vec<char>, out: &mut String, flag: char, on: bool) {
    if on {
        if !open.contains(&flag) {
            open.push(flag);
            let _ = write!(out, "<{flag}>");
        }
    } else if let Some(at) = open.iter().position(|&t| t == flag) {
        // Close inner spans too, then reopen them, keeping the markup well nested.
        let inner: Vec<char> = open.drain(at..).collect();
        for t in inner.iter().rev() {
            let _ = write!(out, "</{t}>");
        }
        for &t in &inner[1..] {
            open.push(t);
            let _ = write!(out, "<{t}>");
        }
    }
}

/// `WebVTT` cue settings for a numpad alignment and an optional `\pos` on a
/// `play_x × play_y` canvas. Bottom-centre text without a position needs none.
fn cue_settings(align: u8, pos: Option<(f64, f64)>, play: (f64, f64)) -> String {
    let col = (align - 1) % 3; // 0 left, 1 centre, 2 right
    let row = (align - 1) / 3; // 0 bottom, 1 middle, 2 top
    let text_align = ["left", "center", "right"][usize::from(col)];
    let anchor = ["line-left", "center", "line-right"][usize::from(col)];
    let line_anchor = ["end", "center", "start"][usize::from(row)];
    let pct = |v: f64, max: f64| (v / max * 100.0).clamp(0.0, 100.0);
    if let Some((x, y)) = pos {
        return format!(
            " position:{:.1}%,{anchor} line:{:.1}%,{line_anchor} align:{text_align}",
            pct(x, play.0),
            pct(y, play.1)
        );
    }
    let mut settings = String::new();
    match row {
        2 => settings.push_str(" line:0"),
        1 => settings.push_str(" line:50%,center"),
        _ => {}
    }
    match col {
        0 => settings.push_str(" position:5%,line-left align:left"),
        2 => settings.push_str(" position:95%,line-right align:right"),
        _ => {}
    }
    settings
}

/// Alignment of each named style from `[V4+ Styles]` / `[V4 Styles]`.
struct AssStyles {
    name_idx: usize,
    align_idx: usize,
    by_name: std::collections::HashMap<String, u8>,
}

impl Default for AssStyles {
    fn default() -> Self {
        Self {
            name_idx: 0,
            align_idx: 18,
            by_name: std::collections::HashMap::new(),
        }
    }
}

impl AssStyles {
    fn feed(&mut self, line: &str, legacy: bool) {
        if let Some(format) = line.strip_prefix("Format:") {
            let fields: Vec<String> = format
                .split(',')
                .map(|f| f.trim().to_ascii_lowercase())
                .collect();
            self.name_idx = fields.iter().position(|f| f == "name").unwrap_or(0);
            self.align_idx = fields.iter().position(|f| f == "alignment").unwrap_or(18);
        } else if let Some(body) = line.strip_prefix("Style:") {
            let fields: Vec<&str> = body.split(',').map(str::trim).collect();
            let align = fields
                .get(self.align_idx)
                .and_then(|a| a.parse::<u8>().ok());
            if let (Some(name), Some(a)) = (fields.get(self.name_idx), align) {
                let a = if legacy { legacy_alignment(a) } else { a };
                self.by_name.insert((*name).to_owned(), a.clamp(1, 9));
            }
        }
    }
}

/// Converts ASS / SSA subtitles into `WebVTT`. Keeps italics, bold and underline, places
/// top / middle / positioned lines (`\an`, `\pos`, style alignment) where the author put
/// them, and drops what a text track cannot show: vector drawings, `fx` effect lines,
/// per-character karaoke fragments and layered duplicates of the same line.
#[must_use]
pub fn ass_to_vtt(text: &str) -> String {
    let mut section = String::new();
    let mut play = (384.0_f64, 288.0_f64);
    let mut legacy_styles = false;
    let mut styles = AssStyles::default();
    let (mut start_idx, mut end_idx, mut style_idx, mut effect_idx, mut text_idx) =
        (1_usize, 2_usize, 3_usize, 8_usize, 9_usize);
    let mut cues: Vec<(u64, u64, String, String)> = Vec::new();

    for line in text.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            section = trimmed.to_ascii_lowercase();
            legacy_styles = section == "[v4 styles]";
            continue;
        }
        match section.as_str() {
            "[script info]" => {
                let value = |v: &str| v.trim().parse::<f64>().ok().filter(|n| *n > 0.0);
                if let Some(x) = trimmed.strip_prefix("PlayResX:").and_then(value) {
                    play.0 = x;
                } else if let Some(y) = trimmed.strip_prefix("PlayResY:").and_then(value) {
                    play.1 = y;
                }
            }
            "[v4+ styles]" | "[v4 styles]" => styles.feed(trimmed, legacy_styles),
            "[events]" => {
                if let Some(format) = trimmed.strip_prefix("Format:") {
                    let fields: Vec<String> = format
                        .split(',')
                        .map(|f| f.trim().to_ascii_lowercase())
                        .collect();
                    let at = |name: &str| fields.iter().position(|f| f == name);
                    if let (Some(s), Some(e), Some(t)) = (at("start"), at("end"), at("text")) {
                        start_idx = s;
                        end_idx = e;
                        text_idx = t;
                        style_idx = at("style").unwrap_or(usize::MAX);
                        effect_idx = at("effect").unwrap_or(usize::MAX);
                    }
                    continue;
                }
                let Some(body) = trimmed.strip_prefix("Dialogue:") else {
                    continue;
                };
                let parts: Vec<&str> = body.splitn(text_idx + 1, ',').collect();
                let (Some(start), Some(end), Some(raw_text)) = (
                    parts.get(start_idx).and_then(|s| parse_timestamp_ms(s)),
                    parts.get(end_idx).and_then(|s| parse_timestamp_ms(s)),
                    parts.get(text_idx),
                ) else {
                    continue;
                };
                if parts
                    .get(effect_idx)
                    .is_some_and(|e| e.trim().eq_ignore_ascii_case("fx"))
                {
                    continue;
                }
                let (body, visible, layout) = render_ass_text(raw_text);
                if layout.drawing || end <= start {
                    continue;
                }
                let visible_chars = visible.chars().filter(|c| !c.is_whitespace()).count();
                // Effects split karaoke into one positioned line per character.
                if visible_chars == 0 || (visible_chars == 1 && layout.pos.is_some()) {
                    continue;
                }
                let body = body
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                let style_align = parts
                    .get(style_idx)
                    .and_then(|name| styles.by_name.get(name.trim()))
                    .copied();
                let align = layout.align.or(style_align).unwrap_or(2);
                cues.push((start, end, cue_settings(align, layout.pos, play), body));
            }
            _ => {}
        }
    }

    cues.sort();
    cues.dedup();
    let mut out = String::from("WEBVTT\n\n");
    for (start, end, settings, body) in cues {
        let _ = write!(
            out,
            "{} --> {}{settings}\n{body}\n\n",
            format_timestamp(start, '.'),
            format_timestamp(end, '.')
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_names_never_collide() {
        assert_eq!(
            export_file_names(
                "Movie (2026)",
                [
                    (Some("zh-Hans"), "srt"),
                    (Some("zh-Hans"), "srt"),
                    (Some("zh-Hans"), "ass"),
                    (Some("zh-Hant"), "srt"),
                    (Some("en"), "srt"),
                    (None, "srt"),
                    (None, "srt"),
                ],
            ),
            [
                "Movie (2026).zh-CN.srt",
                "Movie (2026).2.zh-CN.srt",
                "Movie (2026).zh-CN.ass",
                "Movie (2026).zh-TW.srt",
                "Movie (2026).en.srt",
                "Movie (2026).srt",
                "Movie (2026).2.srt",
            ]
        );
    }

    #[test]
    fn decodes_bom_utf16_and_gbk() {
        assert_eq!(decode_subtitle_bytes(b"\xEF\xBB\xBFhi\r\n"), "hi\n");
        let utf16le = [0xFF, 0xFE, b'o', 0, b'k', 0];
        assert_eq!(decode_subtitle_bytes(&utf16le), "ok");
        let (gbk, _, _) = encoding_rs::GBK.encode("你好，世界");
        assert_eq!(decode_subtitle_bytes(&gbk), "你好，世界");
        assert_eq!(decode_subtitle_bytes("中文字幕".as_bytes()), "中文字幕");
    }

    #[test]
    fn detects_language_from_trailing_tags() {
        let chs =
            detect_subtitle_language("挽救计划 (2026) - 2160p.H.265.Dolby Digital-XH.chs.srt");
        assert_eq!(chs.code, Some("zh-Hans"));
        assert_eq!(chs.label, "简体中文");
        assert_eq!(
            detect_subtitle_language("Movie.2024.cht.ass").code,
            Some("zh-Hant")
        );
        assert_eq!(
            detect_subtitle_language("Movie.2024.chs&eng.ass").label,
            "简英双语"
        );
        assert_eq!(
            detect_subtitle_language("Movie.2024.zh-CN.srt").code,
            Some("zh-Hans")
        );
        assert_eq!(
            detect_subtitle_language("Movie.2024.简体.srt").code,
            Some("zh-Hans")
        );
        assert_eq!(
            detect_subtitle_language("Movie.2024.eng.srt").code,
            Some("en")
        );
        assert_eq!(detect_subtitle_language("Movie.2024.srt"), UNKNOWN_LANGUAGE);
        assert!(language_rank(Some("zh-Hans")) < language_rank(Some("en")));
    }

    #[test]
    fn converts_srt_to_vtt() {
        let srt = "1\n00:00:01,000 --> 00:00:02,500\n{\\an8}你好\n\n2\n0:00:03,5 --> 0:00:04,000\n<i>world</i>\n";
        let vtt = srt_to_vtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500\n你好\n"));
        assert!(vtt.contains("00:00:03.500 --> 00:00:04.000\n<i>world</i>"));
    }

    #[test]
    fn converts_ass_dialogue_to_vtt() {
        let ass = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:05.00,0:00:06.50,Default,,0,0,0,,{\\fad(200,0)}第二句\\N<second>\n\
Comment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,ignored\n\
Dialogue: 0,0:00:01.20,0:00:02.00,Default,,0,0,0,,第一句, with comma\n\
Dialogue: 0,0:00:03.00,0:00:04.00,Sign,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}\n";
        let vtt = ass_to_vtt(ass);
        assert_eq!(
            vtt,
            "WEBVTT\n\n00:00:01.200 --> 00:00:02.000\n第一句, with comma\n\n00:00:05.000 --> 00:00:06.500\n第二句\n&lt;second&gt;\n\n"
        );
    }

    #[test]
    fn places_styled_and_positioned_ass_lines() {
        let ass = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n\n\
[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\
Style: Title,Arial,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,10,10,10,1\n\n\
[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Title,,0,0,0,,第一集\n\
Dialogue: 1,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\i1}你好{\\i0}，{\\b1}世界\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\i1}你好{\\i0}，{\\b1}世界\n\
Dialogue: 0,0:00:04.00,0:00:05.00,Default,,0,0,0,,{\\pos(960,540)}屏幕文字\n\
Dialogue: 0,0:00:04.00,0:00:05.00,Default,,0,0,0,fx,{\\pos(100,100)}特效\n\
Dialogue: 0,0:00:04.00,0:00:05.00,Default,,0,0,0,,{\\pos(100,100)\\k20}啊\n";
        let vtt = ass_to_vtt(ass);
        assert_eq!(
            vtt,
            "WEBVTT\n\n\
00:00:01.000 --> 00:00:03.000\n<i>你好</i>，<b>世界</b>\n\n\
00:00:01.000 --> 00:00:03.000 line:0\n第一集\n\n\
00:00:04.000 --> 00:00:05.000 position:50.0%,center line:50.0%,end align:center\n屏幕文字\n\n"
        );
    }

    #[test]
    fn reads_legacy_ssa_alignment() {
        assert_eq!(legacy_alignment(6), 8);
        assert_eq!(legacy_alignment(10), 5);
        let (_, _, layout) = render_ass_text("{\\a6}top");
        assert_eq!(layout.align, Some(8));
    }

    #[test]
    fn plans_order_labels_and_default() {
        let plan = plan_subtitles(
            "挽救计划 (2026) - 2160p.Remux-XH.mkv",
            [
                "挽救计划 (2026) - 1080p.WEB-DL.eng.srt",
                "挽救计划 (2026) - 2160p.H.265.chs.srt",
                "挽救计划 (2026) - 1080p.H.264.chs.srt",
                "挽救计划 (2026) - sup.chs.sup",
            ],
        );
        let labels: Vec<&str> = plan.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["简体中文", "简体中文 2", "English"]);
        assert!(plan[0].is_default && !plan[1].is_default);
        assert_eq!(plan[0].file_name, "挽救计划 (2026) - 1080p.H.264.chs.srt");
        let same_stem = plan_subtitles("Movie.mkv", ["Other.chs.srt", "Movie.eng.srt"]);
        assert_eq!(same_stem[0].file_name, "Movie.eng.srt");
        assert!(!same_stem[0].is_default);
    }

    #[test]
    fn passes_vtt_through_and_adds_header_when_missing() {
        assert_eq!(to_webvtt("vtt", "WEBVTT\n\nx"), "WEBVTT\n\nx");
        assert!(to_webvtt("vtt", "00:00:01.000 --> 00:00:02.000\nx").starts_with("WEBVTT\n\n"));
    }
}
