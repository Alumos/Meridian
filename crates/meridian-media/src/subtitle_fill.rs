//! Simplified Chinese subtitle fill: decides what a video needs and what to make it from,
//! splits the source subtitle (a sidecar, or an embedded track read in full) into the cue
//! texts a `subtitle-translate` plugin turns into Chinese, and puts the
//! results back without touching timing or ASS styling.
//!
//! Pure so it can be unit-tested without storage, plugins or network access.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Range;

use crate::subtitle::strip_override_blocks;

/// Display label of a subtitle converted from Traditional Chinese.
pub const LABEL_CONVERTED: &str = "简体中文（繁转简）";
/// Display label of a subtitle translated by a language model.
pub const LABEL_TRANSLATED: &str = "简体中文（AI）";

/// What a subtitle's text is written in, judged from the text itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniffed {
    /// Chinese in simplified characters (bilingual files included).
    Hans,
    /// Chinese in traditional characters.
    Hant,
    /// Chinese, script undecided.
    Chinese,
    Japanese,
    Korean,
    /// Anything else, usually Latin script.
    Other,
}

// Common characters whose simplified and traditional forms differ, paired by position.
const SIMPLIFIED: &str = "们这说为来时会对过还么从学点样开见话语让个后国东车长门问间觉听写书谁难欢应该现实发头边医经给没吗";
const TRADITIONAL: &str = "們這說為來時會對過還麼從學點樣開見話語讓個後國東車長門問間覺聽寫書誰難歡應該現實發頭邊醫經給沒嗎";

const fn is_han(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}')
}

const fn is_kana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}')
}

const fn is_hangul(c: char) -> bool {
    matches!(c, '\u{ac00}'..='\u{d7af}' | '\u{1100}'..='\u{11ff}')
}

/// Judges the language of cue texts by the share of cues using each script; a cue counts
/// once, so bilingual files (one Chinese line per cue) still read as Chinese.
#[must_use]
pub fn sniff_texts<'a>(texts: impl IntoIterator<Item = &'a str>) -> Sniffed {
    let (mut cues, mut han, mut kana, mut hangul) = (0_usize, 0_usize, 0_usize, 0_usize);
    let (mut simp, mut trad) = (0_usize, 0_usize);
    for text in texts {
        cues += 1;
        han += usize::from(text.chars().any(is_han));
        kana += usize::from(text.chars().any(is_kana));
        hangul += usize::from(text.chars().any(is_hangul));
        for c in text.chars().filter(|c| is_han(*c)) {
            simp += usize::from(SIMPLIFIED.contains(c));
            trad += usize::from(TRADITIONAL.contains(c));
        }
    }
    if cues == 0 {
        return Sniffed::Other;
    }
    // Shares in percent of cues.
    let share = |n: usize| n * 100 / cues;
    if share(kana) >= 20 {
        Sniffed::Japanese
    } else if share(hangul) >= 30 {
        Sniffed::Korean
    } else if share(han) >= 30 {
        if simp > trad.saturating_mul(2) {
            Sniffed::Hans
        } else if trad > simp.saturating_mul(2) {
            Sniffed::Hant
        } else {
            Sniffed::Chinese
        }
    } else {
        Sniffed::Other
    }
}

/// How an embedded (in-container) subtitle stream counts towards Chinese coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbeddedChinese {
    /// Simplified, or Chinese without a script hint (most such tracks are simplified).
    Likely,
    /// Marked as traditional.
    Traditional,
}

/// Reads an embedded subtitle stream's language tag and title.
#[must_use]
fn embedded_chinese(language: Option<&str>, title: Option<&str>) -> Option<EmbeddedChinese> {
    let lang = language.unwrap_or_default().trim().to_ascii_lowercase();
    let title = title.unwrap_or_default().to_lowercase();
    let chinese_lang = matches!(lang.as_str(), "chi" | "zho" | "zh" | "chs" | "cht")
        || lang.starts_with("zh-")
        || lang.starts_with("zh_");
    let chinese_title = ["中", "简", "繁", "chs", "cht", "chinese", "mandarin"]
        .iter()
        .any(|k| title.contains(k));
    if !chinese_lang && !chinese_title {
        return None;
    }
    let traditional = ["繁", "cht", "big5", "traditional", "hant", "zh-tw", "zh-hk"]
        .iter()
        .any(|k| title.contains(k) || lang.contains(k))
        && !["简", "chs", "simplified", "hans"]
            .iter()
            .any(|k| title.contains(k));
    Some(if traditional {
        EmbeddedChinese::Traditional
    } else {
        EmbeddedChinese::Likely
    })
}

/// Whether `name` (a storage file name or path) is a Matroska video, the only container
/// whose embedded text tracks Meridian reads.
#[must_use]
pub fn is_matroska(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".mkv")
}

/// An embedded subtitle stream, as the planner sees it.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedView<'a> {
    pub language: Option<&'a str>,
    pub title: Option<&'a str>,
    /// A track Meridian can read and translate: `SubRip` or ASS/SSA inside Matroska.
    pub text: bool,
    pub forced: bool,
}

impl<'a> EmbeddedView<'a> {
    /// A probed stream, with `codec` as ffprobe names it.
    #[must_use]
    pub fn from_stream(
        codec: &str,
        language: Option<&'a str>,
        title: Option<&'a str>,
        forced: bool,
        matroska: bool,
    ) -> Self {
        let codec = codec.to_ascii_lowercase();
        Self {
            language,
            title,
            text: matroska && matches!(codec.as_str(), "subrip" | "srt" | "text" | "ass" | "ssa"),
            forced,
        }
    }
}

/// Decides from what the database knows, without downloading anything, whether a video
/// needs a Simplified Chinese subtitle and has something to make it from: `Some(reason)`
/// to skip it. `sidecar_languages` are the tags of its readable sidecars, generated ones
/// included. This also decides whether a player is offered the AI track.
#[must_use]
pub fn precheck(
    sidecar_languages: &[Option<&str>],
    embedded: &[EmbeddedView<'_>],
) -> Option<&'static str> {
    if sidecar_languages
        .iter()
        .flatten()
        .any(|l| l.starts_with("zh") && *l != "zh-Hant")
    {
        return Some("已有简体中文字幕");
    }
    if embedded
        .iter()
        .any(|t| embedded_chinese(t.language, t.title) == Some(EmbeddedChinese::Likely))
    {
        return Some("内封字幕已有中文");
    }
    if sidecar_languages.is_empty() && pick_embedded(embedded).is_none() {
        return Some("没有可翻译的字幕");
    }
    None
}

/// What a subtitle needs to become Simplified Chinese.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// Chinese already; nothing to do.
    Chinese,
    /// Traditional Chinese, converted locally.
    Traditional,
    /// Another language to translate, with the code the plugin is given (`en`, `und`, …).
    Foreign(String),
}

impl SourceKind {
    /// Judges a subtitle by its text first and its language tag second.
    #[must_use]
    pub fn classify(sniffed: Sniffed, tag: Option<&str>) -> Self {
        match sniffed {
            Sniffed::Hans | Sniffed::Chinese => Self::Chinese,
            Sniffed::Hant => Self::Traditional,
            Sniffed::Japanese => Self::Foreign("ja".to_owned()),
            Sniffed::Korean => Self::Foreign("ko".to_owned()),
            Sniffed::Other => Self::Foreign(source_language(tag.filter(|t| !t.starts_with("zh")))),
        }
    }
}

/// Preference among sources: Traditional Chinese (no model needed), then English, Japanese
/// or Korean, then other languages, untagged last.
fn source_rank(language: &str) -> u8 {
    match language {
        "zh-Hant" => 0,
        "en" => 1,
        "ja" | "ko" => 2,
        "und" => 4,
        _ => 3,
    }
}

/// One sidecar subtitle of a video, after its text was read.
#[derive(Debug, Clone, Copy)]
pub struct SidecarView<'a> {
    /// Language code from the file name (`en`, `ja`, `zh-Hant`, …), if any.
    pub language: Option<&'a str>,
    pub sniffed: Sniffed,
}

/// The sidecar to fill from and what it needs; a Chinese one comes first (nothing to do).
/// `None` when there are none.
#[must_use]
pub fn choose_sidecar(sidecars: &[SidecarView<'_>]) -> Option<(usize, SourceKind)> {
    sidecars
        .iter()
        .map(|s| SourceKind::classify(s.sniffed, s.language))
        .enumerate()
        .min_by_key(|(idx, kind)| {
            let rank = match kind {
                SourceKind::Chinese => 0,
                SourceKind::Traditional => 1,
                SourceKind::Foreign(lang) => 1 + source_rank(lang),
            };
            (rank, *idx)
        })
}

/// Language code a `subtitle-translate` plugin expects (`en`, `ja`, …) for an ISO 639-2
/// or BCP 47 tag; `und` when untagged.
#[must_use]
fn source_language(tag: Option<&str>) -> String {
    let tag = tag.unwrap_or_default().trim().to_ascii_lowercase();
    let primary = tag.split(['-', '_']).next().unwrap_or_default();
    let code = match primary {
        "" | "und" => "und",
        "eng" => "en",
        "jpn" => "ja",
        "kor" => "ko",
        "fre" | "fra" => "fr",
        "ger" | "deu" => "de",
        "spa" => "es",
        "ita" => "it",
        "rus" => "ru",
        "por" => "pt",
        "tha" => "th",
        "vie" => "vi",
        "ind" => "id",
        "ara" => "ar",
        other => other,
    };
    code.to_owned()
}

/// The embedded text track to read and its tagged language, or `None` when a track is
/// already Chinese or none can be read. Ranked like sidecars; forced tracks only carry a
/// few signs and are left out.
#[must_use]
pub fn pick_embedded(tracks: &[EmbeddedView<'_>]) -> Option<(usize, String)> {
    let mut best: Option<(u8, usize, String)> = None;
    for (idx, t) in tracks.iter().enumerate() {
        let chinese = embedded_chinese(t.language, t.title);
        if chinese == Some(EmbeddedChinese::Likely) {
            return None;
        }
        if !t.text || t.forced {
            continue;
        }
        let lang = if chinese.is_some() {
            "zh-Hant".to_owned()
        } else {
            source_language(t.language)
        };
        let rank = source_rank(&lang);
        if best.as_ref().is_none_or(|(r, _, _)| rank < *r) {
            best = Some((rank, idx, lang));
        }
    }
    best.map(|(_, idx, lang)| (idx, lang))
}

/// A translatable cue: leading override tags kept verbatim, then the plain text.
#[derive(Debug, Clone)]
struct Cue {
    /// The cue as written, used when it is left untranslated.
    raw: String,
    prefix: String,
    text: String,
}

#[derive(Debug, Clone)]
enum Line {
    Keep(String),
    /// An ASS/SSA `Dialogue:` line: the fields before the text, and the cue.
    Dialogue(String, Cue),
}

#[derive(Debug, Clone)]
enum Body {
    /// SRT or `WebVTT`, written back as SRT.
    Timed(Vec<(u64, u64, Cue)>),
    /// ASS or SSA, written back line by line in the same format.
    Ass(Vec<Line>, &'static str),
}

/// A parsed sidecar subtitle.
#[derive(Debug, Clone)]
pub struct ParsedSubtitle {
    body: Body,
}

/// Splits leading `{...}` override blocks off a cue and turns the rest into plain text
/// (`\N` becomes a line break, inline tags are dropped).
fn split_cue(raw: &str) -> Cue {
    let mut rest = raw.trim_start();
    let mut prefix = String::new();
    while rest.starts_with('{') {
        let Some(end) = rest.find('}') else { break };
        prefix.push_str(&rest[..=end]);
        rest = rest[end + 1..].trim_start();
    }
    let text = strip_override_blocks(rest)
        .replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", " ");
    let text = strip_html_tags(&text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Cue {
        raw: raw.to_owned(),
        prefix,
        text,
    }
}

fn strip_html_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let tag = c == '<'
            && text[i + 1..]
                .chars()
                .next()
                .is_some_and(|n| n.is_ascii_alphabetic() || n == '/');
        if tag && let Some(end) = text[i..].find('>') {
            while chars.peek().is_some_and(|(j, _)| *j <= i + end) {
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Drawing commands (`{\p1}`) are vector shapes, not words.
fn is_drawing(prefix: &str) -> bool {
    prefix.match_indices("\\p").any(|(i, _)| {
        prefix[i + 2..]
            .chars()
            .next()
            .is_some_and(|c| ('1'..='9').contains(&c))
    })
}

impl Cue {
    fn translatable(&self) -> Option<&str> {
        (!is_drawing(&self.prefix) && self.text.chars().any(char::is_alphanumeric))
            .then_some(self.text.as_str())
    }
}

impl ParsedSubtitle {
    /// Parses decoded subtitle text of `format` (`srt`, `vtt`, `ass` or `ssa`); `None` when
    /// nothing in it can be translated.
    #[must_use]
    pub fn parse(format: &str, text: &str) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}');
        let body = match format {
            "ass" => Body::Ass(parse_ass(text), "ass"),
            "ssa" => Body::Ass(parse_ass(text), "ssa"),
            _ => Body::Timed(parse_timed(text)),
        };
        let parsed = Self { body };
        (!parsed.units().is_empty()).then_some(parsed)
    }

    fn cues(&self) -> Box<dyn Iterator<Item = &Cue> + '_> {
        match &self.body {
            Body::Timed(cues) => Box::new(cues.iter().map(|(_, _, c)| c)),
            Body::Ass(lines, _) => Box::new(lines.iter().filter_map(|l| match l {
                Line::Dialogue(_, c) => Some(c),
                Line::Keep(_) => None,
            })),
        }
    }

    /// Every translatable cue text, in order (with repeats).
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.cues().filter_map(Cue::translatable)
    }

    /// The distinct cue texts to translate, in first-seen order.
    #[must_use]
    pub fn units(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.texts()
            .filter(|t| seen.insert(*t))
            .map(str::to_owned)
            .collect()
    }

    /// Format of the rendered output: `srt`, `ass` or `ssa`.
    #[must_use]
    pub const fn output_format(&self) -> &'static str {
        match &self.body {
            Body::Timed(_) => "srt",
            Body::Ass(_, format) => format,
        }
    }

    /// Writes the subtitle back with each cue text replaced by its translation; texts
    /// missing from `translations` (or translated to nothing) stay as they were.
    #[must_use]
    pub fn render(&self, translations: &HashMap<String, String>) -> String {
        let swap = |cue: &Cue, line_break: &str| -> String {
            cue.translatable()
                .and_then(|t| translations.get(t))
                .filter(|t| !t.trim().is_empty())
                .map_or_else(
                    || cue.raw.clone(),
                    |t| format!("{}{}", cue.prefix, t.trim().replace('\n', line_break)),
                )
        };
        let mut out = String::new();
        match &self.body {
            Body::Timed(cues) => {
                for (n, (start, end, cue)) in cues.iter().enumerate() {
                    let _ = write!(
                        out,
                        "{}\n{} --> {}\n{}\n\n",
                        n + 1,
                        srt_timestamp(*start),
                        srt_timestamp(*end),
                        swap(cue, "\n")
                    );
                }
            }
            Body::Ass(lines, _) => {
                for line in lines {
                    match line {
                        Line::Keep(raw) => out.push_str(raw),
                        Line::Dialogue(head, cue) => {
                            out.push_str(head);
                            out.push_str(&swap(cue, "\\N"));
                        }
                    }
                    out.push('\n');
                }
            }
        }
        out
    }
}

fn srt_timestamp(ms: u64) -> String {
    crate::subtitle::format_timestamp(ms, ',')
}

fn parse_timed(text: &str) -> Vec<(u64, u64, Cue)> {
    let mut cues = Vec::new();
    for block in text.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| !l.contains("-->"));
        let Some(timing) = lines.next() else { continue };
        let Some((start, end)) = crate::subtitle::parse_cue_timing(timing) else {
            continue;
        };
        let raw = lines.collect::<Vec<_>>().join("\n");
        cues.push((start, end, split_cue(&raw)));
    }
    cues
}

fn parse_ass(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut in_events = false;
    let mut text_idx = 9_usize;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') {
            in_events = trimmed.eq_ignore_ascii_case("[events]");
        } else if in_events && let Some(format) = trimmed.strip_prefix("Format:") {
            text_idx = format
                .split(',')
                .position(|f| f.trim().eq_ignore_ascii_case("text"))
                .unwrap_or(9);
        } else if in_events && let Some(fields) = raw.strip_prefix("Dialogue:") {
            // The text is the last field and may itself contain commas.
            let mut split = 0;
            let mut commas = 0;
            for (i, c) in fields.char_indices() {
                if c == ',' {
                    commas += 1;
                    if commas == text_idx {
                        split = i + 1;
                        break;
                    }
                }
            }
            if commas == text_idx {
                let head = format!("Dialogue:{}", &fields[..split]);
                lines.push(Line::Dialogue(head, split_cue(&fields[split..])));
                continue;
            }
        }
        lines.push(Line::Keep(raw.to_owned()));
    }
    lines
}

/// Splits `units` into consecutive batches of at most `max_lines` lines and roughly
/// `max_chars` characters (a single long line still gets its own batch).
#[must_use]
pub fn batches(units: &[String], max_lines: usize, max_chars: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut chars) = (0, 0);
    for (i, unit) in units.iter().enumerate() {
        let len = unit.chars().count();
        if i > start && (i - start >= max_lines || chars + len > max_chars) {
            out.push(start..i);
            start = i;
            chars = 0;
        }
        chars += len;
    }
    if start < units.len() {
        out.push(start..units.len());
    }
    out
}

/// File name of the generated subtitle of `video_name` (`Show.S01E01.zh-Hans.meridian.srt`).
#[must_use]
pub fn generated_file_name(video_name: &str, format: &str) -> String {
    let base = video_name.rsplit(['/', '\\']).next().unwrap_or(video_name);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    format!("{stem}.zh-Hans.meridian.{format}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT: &str = "1\n00:00:01,000 --> 00:00:02,500\n<i>Hello there.</i>\n\n2\n00:00:03,000 --> 00:00:04,000\n{\\an8}Where are you\ngoing?\n\n3\n00:00:05,000 --> 00:00:06,000\nHello there.\n";

    #[test]
    fn srt_round_trip_keeps_timing_and_position() {
        let parsed = ParsedSubtitle::parse("srt", SRT).expect("parsed");
        assert_eq!(
            parsed.units(),
            vec![
                "Hello there.".to_owned(),
                "Where are you\ngoing?".to_owned()
            ]
        );
        let map = HashMap::from([
            ("Hello there.".to_owned(), "你好。".to_owned()),
            ("Where are you\ngoing?".to_owned(), "你要去哪？".to_owned()),
        ]);
        let out = parsed.render(&map);
        assert!(out.starts_with("1\n00:00:01,000 --> 00:00:02,500\n你好。\n\n"));
        assert!(out.contains("2\n00:00:03,000 --> 00:00:04,000\n{\\an8}你要去哪？\n"));
        assert!(out.contains("3\n00:00:05,000 --> 00:00:06,000\n你好。\n"));
        assert_eq!(parsed.output_format(), "srt");
    }

    #[test]
    fn vtt_is_written_back_as_srt() {
        let vtt = "WEBVTT\n\nNOTE x\n\n00:01.000 --> 00:02.000 align:start\nHi\n";
        let parsed = ParsedSubtitle::parse("vtt", vtt).expect("parsed");
        let out = parsed.render(&HashMap::from([("Hi".to_owned(), "嗨".to_owned())]));
        assert_eq!(out, "1\n00:00:01,000 --> 00:00:02,000\n嗨\n\n");
    }

    #[test]
    fn precheck_reads_only_what_can_be_used() {
        let mkv =
            |codec, language, title| EmbeddedView::from_stream(codec, language, title, false, true);
        let eng_srt = mkv("subrip", Some("eng"), None);
        let pgs_zh = mkv("hdmv_pgs_subtitle", Some("chi"), None);
        assert_eq!(precheck(&[Some("en")], &[]), None);
        assert_eq!(precheck(&[None], &[]), None);
        assert_eq!(
            precheck(&[Some("zh-Hans"), Some("en")], &[]),
            Some("已有简体中文字幕")
        );
        assert_eq!(precheck(&[Some("zh-Hant")], &[]), None);
        assert_eq!(precheck(&[], &[eng_srt]), None);
        assert_eq!(precheck(&[], &[eng_srt, pgs_zh]), Some("内封字幕已有中文"));
        assert_eq!(precheck(&[], &[]), Some("没有可翻译的字幕"));
        // Text tracks outside Matroska (MP4 `mov_text`) and bitmaps cannot be read.
        let mp4 = EmbeddedView::from_stream("subrip", Some("eng"), None, false, false);
        let pgs = mkv("hdmv_pgs_subtitle", Some("eng"), None);
        assert_eq!(precheck(&[], &[mp4, pgs]), Some("没有可翻译的字幕"));
        assert!(is_matroska("Movie.MKV") && !is_matroska("Movie.strm"));
    }

    #[test]
    fn embedded_tracks_rank_like_sidecars() {
        let track = |language, title, forced| {
            EmbeddedView::from_stream("subrip", language, title, forced, true)
        };
        let forced_eng = track(Some("eng"), None, true);
        let jpn = track(Some("jpn"), None, false);
        let eng = track(Some("eng"), None, false);
        assert_eq!(
            pick_embedded(&[forced_eng, jpn, eng]),
            Some((2, "en".to_owned()))
        );
        assert_eq!(
            pick_embedded(&[forced_eng, jpn]),
            Some((1, "ja".to_owned()))
        );
        let cht = track(Some("chi"), Some("繁體中文"), false);
        assert_eq!(pick_embedded(&[eng, cht]), Some((1, "zh-Hant".to_owned())));
        assert_eq!(source_language(Some("en-US")), "en");
        assert_eq!(source_language(None), "und");
    }

    const ASS: &str = "[Script Info]\nTitle: x\n\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an8\\fs20}Wait, what?\\NNo{\\i1}way{\\i0}.\nDialogue: 0,0:00:03.00,0:00:04.00,Sign,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}\nComment: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,Note\n";

    #[test]
    fn ass_keeps_styles_and_skips_drawings() {
        let parsed = ParsedSubtitle::parse("ass", ASS).expect("parsed");
        assert_eq!(parsed.units(), vec!["Wait, what?\nNoway.".to_owned()]);
        let out = parsed.render(&HashMap::from([(
            "Wait, what?\nNoway.".to_owned(),
            "等等，什么？\n不可能。".to_owned(),
        )]));
        assert!(out.contains(
            "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an8\\fs20}等等，什么？\\N不可能。\n"
        ));
        assert!(out.contains(
            "Dialogue: 0,0:00:03.00,0:00:04.00,Sign,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}\n"
        ));
        assert!(out.contains("Comment: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,Note\n"));
        assert!(out.contains("[V4+ Styles]\nFormat: Name, Fontname\n"));
        assert_eq!(parsed.output_format(), "ass");
    }

    #[test]
    fn empty_subtitles_do_not_parse() {
        assert!(ParsedSubtitle::parse("srt", "garbage").is_none());
        assert!(ParsedSubtitle::parse("ass", "[Events]\n").is_none());
    }

    #[test]
    fn sniffs_scripts_and_languages() {
        assert_eq!(sniff_texts(["我们这里说的话", "这个人"]), Sniffed::Hans);
        assert_eq!(sniff_texts(["我們這裡說的話", "這個人"]), Sniffed::Hant);
        assert_eq!(sniff_texts(["你好", "Hello"]), Sniffed::Chinese);
        assert_eq!(sniff_texts(["こんにちは", "元気ですか"]), Sniffed::Japanese);
        assert_eq!(sniff_texts(["안녕하세요"]), Sniffed::Korean);
        assert_eq!(sniff_texts(["Hello", "World"]), Sniffed::Other);
        assert_eq!(
            sniff_texts(["这是我们的家\nThis is our home", "你说什么\nWhat?"]),
            Sniffed::Hans
        );
    }

    #[test]
    fn embedded_tags() {
        assert_eq!(
            embedded_chinese(Some("chi"), None),
            Some(EmbeddedChinese::Likely)
        );
        assert_eq!(
            embedded_chinese(Some("chi"), Some("繁體中文")),
            Some(EmbeddedChinese::Traditional)
        );
        assert_eq!(
            embedded_chinese(Some("zho"), Some("简繁双语")),
            Some(EmbeddedChinese::Likely)
        );
        assert_eq!(embedded_chinese(Some("eng"), Some("English")), None);
        assert_eq!(
            embedded_chinese(Some("und"), Some("CHS")),
            Some(EmbeddedChinese::Likely)
        );
    }

    fn view(language: Option<&str>, sniffed: Sniffed) -> SidecarView<'_> {
        SidecarView { language, sniffed }
    }

    #[test]
    fn sidecars_follow_priority() {
        let en = view(Some("en"), Sniffed::Other);
        let ja = view(Some("ja"), Sniffed::Japanese);
        let hant = view(Some("zh-Hant"), Sniffed::Hant);
        let simplified = view(None, Sniffed::Hans);
        let und = view(None, Sniffed::Other);
        let foreign = |lang: &str| SourceKind::Foreign(lang.to_owned());
        assert_eq!(
            choose_sidecar(&[en, simplified]),
            Some((1, SourceKind::Chinese))
        );
        assert_eq!(
            choose_sidecar(&[en, hant]),
            Some((1, SourceKind::Traditional))
        );
        assert_eq!(choose_sidecar(&[und, ja, en]), Some((2, foreign("en"))));
        assert_eq!(choose_sidecar(&[und]), Some((0, foreign("und"))));
        assert_eq!(choose_sidecar(&[]), None);
        // The text wins over a wrong tag.
        assert_eq!(
            SourceKind::classify(Sniffed::Hans, Some("en")),
            SourceKind::Chinese
        );
        assert_eq!(
            SourceKind::classify(Sniffed::Other, Some("zh-Hant")),
            foreign("und")
        );
    }

    #[test]
    fn batches_respect_line_and_char_limits() {
        let units: Vec<String> = (0..7)
            .map(|i| "x".repeat(if i == 3 { 50 } else { 5 }))
            .collect();
        assert_eq!(batches(&units, 3, 40), vec![0..3, 3..4, 4..7]);
        assert!(batches(&[], 3, 40).is_empty());
    }

    #[test]
    fn generated_names() {
        assert_eq!(
            generated_file_name("/strm/Show/S01/Show.S01E01.mkv", "srt"),
            "Show.S01E01.zh-Hans.meridian.srt"
        );
    }
}
