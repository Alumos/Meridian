//! FR-05 skip intro / credits: merges per-episode markers, season and whole-work rules, and probed
//! chapter titles into one set of markers. Pure, so it is unit-tested without a database.

use serde::Serialize;
use serde_json::Value;

/// A manual rule: intro window plus credits length counted back from the end (0 = unset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkipRule {
    pub intro_start_ms: i64,
    pub intro_end_ms: i64,
    pub credits_ms: i64,
}

/// Resolved markers for one media file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct SkipMarkers {
    pub intro_start_ms: Option<i64>,
    pub intro_end_ms: Option<i64>,
    /// Absolute credits start, when the duration is known.
    pub credits_start_ms: Option<i64>,
    /// Credits length counted back from the end, so players can place it with their own duration.
    pub credits_from_end_ms: Option<i64>,
}

/// Inputs in priority order: exact episode markers, season rule, whole-work rule, then chapters.
#[derive(Debug, Clone, Default)]
pub struct SkipSources<'a> {
    pub duration_ms: Option<i64>,
    pub episode_intro: Option<(i64, i64)>,
    pub episode_credits_start_ms: Option<i64>,
    pub season_rule: Option<SkipRule>,
    pub item_rule: Option<SkipRule>,
    pub chapters: &'a [Value],
}

const INTRO_TITLES: &[&str] = &[
    "op",
    "opening",
    "intro",
    "introduction",
    "片头",
    "オープニング",
];
const CREDITS_TITLES: &[&str] = &[
    "ed",
    "ending",
    "credits",
    "end credits",
    "片尾",
    "エンディング",
];

fn chapter_title(ch: &Value) -> String {
    ch.pointer("/tags/title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase()
}

fn chapter_seconds(ch: &Value, key: &str) -> Option<i64> {
    let raw = ch.get(key)?;
    let secs = raw
        .as_f64()
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    #[allow(clippy::cast_possible_truncation)]
    Some((secs * 1000.0).round() as i64)
}

fn title_matches(title: &str, names: &[&str]) -> bool {
    // Accept exact names and numbered variants such as "OP1" / "Opening 2" / "ED:".
    names.iter().any(|name| {
        title == *name
            || title.strip_prefix(name).is_some_and(|rest| {
                rest.trim_start_matches([' ', ':', '-', '.'])
                    .chars()
                    .all(|c| c.is_ascii_digit())
            })
    })
}

/// Finds an intro window and credits start from ffprobe chapter titles (common on anime discs).
#[must_use]
pub fn markers_from_chapters(chapters: &[Value]) -> (Option<(i64, i64)>, Option<i64>) {
    let intro = chapters.iter().find_map(|ch| {
        let title = chapter_title(ch);
        if !title_matches(&title, INTRO_TITLES) {
            return None;
        }
        let start = chapter_seconds(ch, "start_time")?;
        let end = chapter_seconds(ch, "end_time")?;
        (end > start).then_some((start, end))
    });
    let credits = chapters.iter().find_map(|ch| {
        if !title_matches(&chapter_title(ch), CREDITS_TITLES) {
            return None;
        }
        let start = chapter_seconds(ch, "start_time")?;
        intro
            .is_none_or(|(_, intro_end)| start >= intro_end)
            .then_some(start)
    });
    (intro, credits)
}

fn rule_intro(rule: Option<SkipRule>) -> Option<(i64, i64)> {
    rule.filter(|r| r.intro_end_ms > r.intro_start_ms)
        .map(|r| (r.intro_start_ms, r.intro_end_ms))
}

fn rule_credits(rule: Option<SkipRule>) -> Option<i64> {
    rule.map(|r| r.credits_ms).filter(|&ms| ms > 0)
}

/// Merges all sources field by field; returns `None` when nothing applies.
#[must_use]
pub fn resolve_skip_markers(sources: &SkipSources<'_>) -> Option<SkipMarkers> {
    let (chapter_intro, chapter_credits) = markers_from_chapters(sources.chapters);
    let duration = sources.duration_ms.filter(|&d| d > 0);

    let intro = sources
        .episode_intro
        .filter(|(s, e)| e > s)
        .or_else(|| rule_intro(sources.season_rule))
        .or_else(|| rule_intro(sources.item_rule))
        .or(chapter_intro);

    // Absolute credits sources first (episode / chapter), else a rule's length from the end.
    let from_end = rule_credits(sources.season_rule).or_else(|| rule_credits(sources.item_rule));
    let (credits_start, credits_from_end) = if let Some(start) = sources.episode_credits_start_ms {
        (Some(start), duration.map(|d| d - start))
    } else if let Some(len) = from_end {
        (duration.map(|d| d - len), Some(len))
    } else if let Some(start) = chapter_credits {
        (Some(start), duration.map(|d| d - start))
    } else {
        (None, None)
    };
    let credits_start = credits_start.filter(|&s| s > intro.map_or(0, |(_, e)| e));

    let markers = SkipMarkers {
        intro_start_ms: intro.map(|(s, _)| s),
        intro_end_ms: intro.map(|(_, e)| e),
        credits_start_ms: credits_start,
        credits_from_end_ms: credits_from_end.filter(|&ms| ms > 0),
    };
    (markers != SkipMarkers::default()).then_some(markers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn season_rule_overrides_whole_work_rule_field_by_field() {
        let sources = SkipSources {
            duration_ms: Some(1_440_000),
            season_rule: Some(SkipRule {
                credits_ms: 90_000,
                ..SkipRule::default()
            }),
            item_rule: Some(SkipRule {
                intro_start_ms: 60_000,
                intro_end_ms: 150_000,
                credits_ms: 120_000,
            }),
            ..SkipSources::default()
        };
        let m = resolve_skip_markers(&sources).expect("markers");
        assert_eq!(
            (m.intro_start_ms, m.intro_end_ms),
            (Some(60_000), Some(150_000))
        );
        assert_eq!(m.credits_start_ms, Some(1_350_000));
        assert_eq!(m.credits_from_end_ms, Some(90_000));
    }

    #[test]
    fn unknown_duration_keeps_credits_relative_to_end() {
        let sources = SkipSources {
            item_rule: Some(SkipRule {
                credits_ms: 120_000,
                ..SkipRule::default()
            }),
            ..SkipSources::default()
        };
        let m = resolve_skip_markers(&sources).expect("markers");
        assert_eq!(m.credits_start_ms, None);
        assert_eq!(m.credits_from_end_ms, Some(120_000));
        assert_eq!(m.intro_start_ms, None);
    }

    #[test]
    fn detects_op_ed_chapters_and_episode_markers_win() {
        let chapters = vec![
            json!({"start_time": "0.000", "end_time": "95.5", "tags": {"title": "Prologue"}}),
            json!({"start_time": "95.500", "end_time": "185.5", "tags": {"title": "OP1"}}),
            json!({"start_time": "185.5", "end_time": "1290", "tags": {"title": "Part A"}}),
            json!({"start_time": "1290.0", "end_time": "1380", "tags": {"title": "ED"}}),
        ];
        assert_eq!(
            markers_from_chapters(&chapters),
            (Some((95_500, 185_500)), Some(1_290_000))
        );
        let m = resolve_skip_markers(&SkipSources {
            duration_ms: Some(1_420_000),
            chapters: &chapters,
            ..SkipSources::default()
        })
        .expect("markers");
        assert_eq!(m.credits_from_end_ms, Some(130_000));

        let m = resolve_skip_markers(&SkipSources {
            episode_intro: Some((10_000, 70_000)),
            chapters: &chapters,
            ..SkipSources::default()
        })
        .expect("markers");
        assert_eq!(m.intro_end_ms, Some(70_000));
        assert!(!title_matches("opera", INTRO_TITLES));
    }

    #[test]
    fn nothing_configured_yields_none() {
        assert_eq!(resolve_skip_markers(&SkipSources::default()), None);
    }
}
