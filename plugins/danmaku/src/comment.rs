//! Comment validation and the small amount of XML the feeds use.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::meridian::plugin::types::DanmakuItem;

const MAX_TEXT: usize = 200;
/// A week in ms; anything later is garbage.
const MAX_POSITION: f64 = 604_800_000.0;

/// Makes a comment from feed values, or `None` for unusable input.
/// `at_ms` is the position in ms; modes below 4 scroll.
pub fn cue(at_ms: f64, text: &str, color: i64, mode: i64) -> Option<DanmakuItem> {
    if !at_ms.is_finite() || !(0.0..=MAX_POSITION).contains(&at_ms) || !(1..=6).contains(&mode) {
        return None;
    }
    let text = clip(text.replace('\0', "").replace(['\n', '\r'], " ").trim());
    if text.is_empty() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(DanmakuItem {
        time_ms: at_ms as u64,
        mode: if mode < 4 { 1 } else { mode as u8 },
        color_rgb: (color & 0x00FF_FFFF) as u32,
        text,
    })
}

/// Cuts a text to `MAX_TEXT` characters without splitting a joined emoji or a flag.
pub fn clip(text: &str) -> String {
    let r: Vec<char> = text.chars().collect();
    if r.len() <= MAX_TEXT {
        return text.to_owned();
    }
    let regional = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    let mut end = MAX_TEXT;
    while end > 0 {
        let (point, previous) = (r[end], r[end - 1]);
        if point == '\u{200D}'
            || previous == '\u{200D}'
            || unicode_normalization::char::is_combining_mark(point)
            || ('\u{1F3FB}'..='\u{1F3FF}').contains(&point)
            || ('\u{E0020}'..='\u{E007F}').contains(&point)
        {
            end -= 1;
            continue;
        }
        if regional(point) && regional(previous) {
            let mut start = end;
            while start > 0 && regional(r[start - 1]) {
                start -= 1;
            }
            end -= (end - start) % 2;
        }
        break;
    }
    r[..end].iter().collect()
}

/// A JSON value that may be a string or a number, as text.
pub fn flex(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// A color given as a number, a decimal string or a hex string.
pub fn color_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let s = s.trim().trim_start_matches('#');
            s.parse().ok().or_else(|| i64::from_str_radix(s, 16).ok())
        }
        _ => None,
    }
}

/// Contents of every `open`…`close` span, in order (no nesting; enough for flat feeds).
pub fn blocks<'a>(
    xml: &'a str,
    open: &'a str,
    close: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(open)? + open.len();
        let len = rest[start..].find(close)?;
        let inner = &rest[start..start + len];
        rest = &rest[start + len + close.len()..];
        Some(inner)
    })
}

/// Text of the first `<name>…</name>` child.
pub fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = xml.find(&open)? + open.len();
    let len = xml[start..].find(&close)?;
    Some(&xml[start..start + len])
}

static CDATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<!\[CDATA\[(.*?)\]\]>").expect("cdata"));
static ENTITY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z]+);").expect("entity"));

/// Resolves XML/HTML entities and CDATA sections.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') && !s.contains("<![") {
        return s.to_owned();
    }
    let s = CDATA.replace_all(s, "$1");
    ENTITY
        .replace_all(&s, |caps: &regex::Captures<'_>| {
            let name = &caps[1];
            let resolved = match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            };
            resolved.map_or_else(|| caps[0].to_owned(), String::from)
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_validates_and_normalizes() {
        let c = cue(1500.7, " 你好\n世界 ", 0x1FF_FFFF, 2).expect("cue");
        assert_eq!(
            (c.time_ms, c.mode, c.color_rgb, c.text.as_str()),
            (1500, 1, 0xFF_FFFF, "你好 世界")
        );
        assert_eq!(cue(10.0, "top", 0, 5).expect("top").mode, 5);
        assert!(cue(-1.0, "x", 0, 1).is_none());
        assert!(cue(f64::NAN, "x", 0, 1).is_none());
        assert!(cue(1.0, "   ", 0, 1).is_none());
        assert!(cue(1.0, "x", 0, 7).is_none());
    }

    #[test]
    fn clip_keeps_emoji_sequences_whole() {
        let long = format!("{}👨‍👩‍👧", "a".repeat(198));
        let clipped = clip(&long);
        assert!(clipped.chars().count() <= MAX_TEXT);
        assert!(!clipped.ends_with('\u{200D}'));
        let flags = format!("{}🇨🇳🇯🇵", "a".repeat(199));
        assert_eq!(clip(&flags), "a".repeat(199));
    }

    #[test]
    fn unescapes_entities_and_cdata() {
        assert_eq!(unescape("a&lt;b&gt; &amp; &#21704;&#x54c8;"), "a<b> & 哈哈");
        assert_eq!(unescape("<![CDATA[x<y]]>"), "x<y");
        assert_eq!(unescape("&unknown;"), "&unknown;");
    }

    #[test]
    fn reads_colors() {
        assert_eq!(color_of(&Value::from(16_777_215)), Some(0xFF_FFFF));
        assert_eq!(color_of(&Value::from("16711680")), Some(0xFF_0000));
        assert_eq!(color_of(&Value::from("#ff0000")), Some(0xFF_0000));
        assert_eq!(color_of(&Value::Null), None);
    }
}
