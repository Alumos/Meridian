//! L4 multi-candidate disambiguation scoring (`DOC-08` §1.5).

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::recognize::l3_lexer::loose_title;
use crate::recognize::types::{CandidateMatch, MediaKindHint, ParsedMedia, RecognitionDecision};

const AUTO_ACCEPT_MIN_SCORE: f32 = 0.85;
const AUTO_ACCEPT_MIN_MARGIN: f32 = 0.12;

/// Component breakdown of a candidate's match score (`0.0..=1.0`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchBreakdown {
    pub title_similarity: f32,
    pub year_proximity: f32,
    pub kind_match: f32,
    pub freshness_tie_breaker: f32,
    pub total: f32,
}

/// Evaluates `candidates` against `parsed` using `DOC-08` §1.5 scoring weights.
#[must_use]
pub fn evaluate_candidates(
    parsed: &ParsedMedia,
    candidates: &[CandidateMatch],
) -> RecognitionDecision {
    if candidates.is_empty() {
        return RecognitionDecision::NeedsManualFix {
            reason: format!("未找到匹配片名「{}」的 TMDb 候选结果", parsed.title),
            top_candidates: Vec::new(),
        };
    }

    let mut scored: Vec<(CandidateMatch, f32)> = candidates
        .iter()
        .map(|cand| (cand.clone(), score_candidate(parsed, cand).total))
        .collect();

    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));

    let best = scored[0].0.clone();
    let best_score = scored[0].1;
    let second_score = scored.get(1).map_or(0.0_f32, |(_, s)| *s);
    let margin = best_score - second_score;

    if best_score >= AUTO_ACCEPT_MIN_SCORE
        && (scored.len() == 1 || margin >= AUTO_ACCEPT_MIN_MARGIN)
    {
        RecognitionDecision::Matched {
            candidate: Box::new(best),
            score: best_score,
            reason: format!("L4 确定性消歧高分命中（得分 {best_score:.2}，领先次选 {margin:.2}）"),
        }
    } else {
        let reason = if scored.len() == 1 {
            format!("唯一候选的匹配度不足（得分 {best_score:.2}）")
        } else {
            format!("候选匹配度不足或存在歧义（最高 {best_score:.2}，领先次选 {margin:.2}）")
        };
        RecognitionDecision::NeedsManualFix {
            reason,
            top_candidates: scored.into_iter().take(5).collect(),
        }
    }
}

/// Scores title, kind, year (when available), and a bounded freshness tie-breaker.
#[must_use]
pub fn score_candidate(parsed: &ParsedMedia, candidate: &CandidateMatch) -> MatchBreakdown {
    let effective_year = parsed.year.filter(|_| !parsed.year_is_title_part);
    let query_titles = std::iter::once((parsed.title.as_str(), 1.0))
        .chain(parsed.alternate_title.as_deref().map(|title| (title, 1.0)))
        .chain(
            parsed
                .title_aliases
                .iter()
                .map(|title| (title.as_str(), 0.98)),
        );

    let mut cand_titles = vec![candidate.title.as_str()];
    if let Some(ref orig) = candidate.original_title {
        cand_titles.push(orig.as_str());
    }
    for alt in &candidate.alternate_titles {
        cand_titles.push(alt.as_str());
    }

    let mut best_sim = 0.0_f32;
    for (q, weight) in query_titles {
        let lq = loose_title(q);
        if lq.is_empty() {
            continue;
        }
        for c in &cand_titles {
            let lc = loose_title(c);
            if lc.is_empty() {
                continue;
            }
            best_sim = best_sim.max(weight * normalized_similarity(&lq, &lc));
        }
    }

    let year_proximity = match (effective_year, candidate.release_year) {
        (Some(py), Some(cy)) => {
            let diff = py.abs_diff(cy);
            if diff == 0 {
                1.0
            } else if parsed.kind_hint == MediaKindHint::Series
                && parsed.season.is_some_and(|season| season > 1)
                && py > cy
                && diff <= 25
            {
                // The file may be dated by its season, not by the show's premiere.
                0.75
            } else if diff == 1 {
                0.6
            } else if diff >= 3 {
                -0.4
            } else {
                0.0
            }
        }
        (None, _) => 0.4,
        (Some(_), None) => 0.1,
    };

    let kind_match = match (parsed.kind_hint, candidate.media_kind.as_str()) {
        (MediaKindHint::Series, "tv" | "anime") | (MediaKindHint::Movie, "movie") => 1.0,
        (MediaKindHint::Unknown, _) => 0.5,
        _ => 0.0,
    };

    let freshness_tie_breaker = if effective_year.is_none() {
        let recency = candidate
            .release_year
            .map_or(0.0, |y| if y >= 2020 { 0.5 } else { 0.2 });
        let pop = (candidate.popularity / 100.0).clamp(0.0, 0.5);
        (recency + pop).clamp(0.0, 1.0)
    } else {
        (candidate.popularity / 150.0).clamp(0.0, 1.0)
    };

    let raw = if effective_year.is_none() {
        0.74 * best_sim + 0.18 * kind_match + 0.08 * freshness_tie_breaker
    } else {
        0.55 * best_sim + 0.25 * year_proximity + 0.12 * kind_match + 0.08 * freshness_tie_breaker
    };
    let total = raw.clamp(0.0, 1.0);

    MatchBreakdown {
        title_similarity: best_sim,
        year_proximity,
        kind_match,
        freshness_tie_breaker,
        total,
    }
}

fn normalized_similarity(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let max_len = a_chars.len().max(b_chars.len());
    if max_len == 0 {
        return 0.0;
    }
    let dist = levenshtein(&a_chars, &b_chars);
    #[allow(clippy::cast_precision_loss)]
    let ratio = 1.0 - (dist as f32 / max_len as f32);
    if a.contains(b) || b.contains(a) {
        ratio.max(0.78)
    } else {
        ratio.max(0.0)
    }
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (curr[j] + 1).min(prev[j + 1] + 1).min(prev[j] + cost);
        }
        prev.copy_from_slice(&curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_parsed(title: &str, year: Option<u16>, hint: MediaKindHint) -> ParsedMedia {
        ParsedMedia {
            original_name: title.to_owned(),
            cleaned_name: title.to_owned(),
            title: title.to_owned(),
            alternate_title: None,
            title_aliases: Vec::new(),
            year,
            year_is_title_part: false,
            season: if hint == MediaKindHint::Series {
                Some(1)
            } else {
                None
            },
            episodes: if hint == MediaKindHint::Series {
                vec![1]
            } else {
                vec![]
            },
            is_special: false,
            date_episode: None,
            kind_hint: hint,
            spec_tags: crate::recognize::types::MediaSpecTags::default(),
            anchors: Vec::new(),
            applied_rules: Vec::new(),
        }
    }

    fn candidate(id: &str, title: &str, kind: &str, year: u16, popularity: f32) -> CandidateMatch {
        CandidateMatch {
            media_source: "tmdb".into(),
            media_external_id: id.into(),
            media_kind: kind.into(),
            title: title.into(),
            original_title: None,
            alternate_titles: vec![],
            release_year: Some(year),
            popularity,
            overview: None,
            poster_path: None,
            vote_average: None,
            genre_ids: vec![],
            origin_countries: vec![],
        }
    }

    #[test]
    fn yearless_matches_require_strong_title_and_kind() {
        use crate::recognize::l3_lexer::parse_media_filename;
        let show = candidate("1", "航海王", "anime", 1999, 0.0);
        let exact = mk_parsed("航海王", None, MediaKindHint::Series);
        assert!(
            matches!(evaluate_candidates(&exact, std::slice::from_ref(&show)), RecognitionDecision::Matched { score, .. } if score >= 0.92)
        );
        let mixed = parse_media_filename("航海王.One.Piece.S01E01.mkv", None, None);
        assert!(matches!(
            evaluate_candidates(&mixed, &[show]),
            RecognitionDecision::Matched { .. }
        ));
        for wrong in [
            candidate("2", "航海王外传", "anime", 2021, 500.0),
            candidate("3", "航海王", "movie", 2021, 500.0),
        ] {
            assert!(matches!(
                evaluate_candidates(&exact, &[wrong]),
                RecognitionDecision::NeedsManualFix { .. }
            ));
        }
        let dune = mk_parsed("Dune", None, MediaKindHint::Movie);
        let remakes = [
            candidate("4", "Dune", "movie", 1984, 0.0),
            candidate("5", "Dune", "movie", 2021, 500.0),
        ];
        assert!(matches!(
            evaluate_candidates(&dune, &remakes),
            RecognitionDecision::NeedsManualFix { .. }
        ));
        let numbered = parse_media_filename("1917.1080p.mkv", None, None);
        assert!(numbered.year_is_title_part);
        assert!(matches!(
            evaluate_candidates(&numbered, &[candidate("6", "1917", "movie", 2019, 0.0)]),
            RecognitionDecision::Matched { .. }
        ));
    }

    #[test]
    fn later_season_year_only_helps_matching_series() {
        let mut parsed = mk_parsed("Severance", Some(2025), MediaKindHint::Series);
        parsed.season = Some(2);
        for (year, expected) in [(2022, 0.75), (2028, -0.4)] {
            let found = candidate("7", "Severance", "tv", year, 0.0);
            assert!(
                (score_candidate(&parsed, &found).year_proximity - expected).abs() < f32::EPSILON
            );
        }
    }

    #[test]
    fn disambiguates_by_title_year_and_kind_and_flags_ambiguity() {
        let parsed = mk_parsed("Dune", Some(2021), MediaKindHint::Movie);
        let dune_1984 = CandidateMatch {
            media_source: "tmdb".into(),
            media_external_id: "841".into(),
            media_kind: "movie".into(),
            title: "Dune".into(),
            original_title: None,
            alternate_titles: vec![],
            release_year: Some(1984),
            popularity: 25.0,
            overview: None,
            poster_path: None,
            vote_average: Some(6.2),
            genre_ids: vec![878],
            origin_countries: vec!["US".into()],
        };
        let dune_2021 = CandidateMatch {
            media_source: "tmdb".into(),
            media_external_id: "438631".into(),
            media_kind: "movie".into(),
            title: "Dune".into(),
            original_title: Some("Dune".into()),
            alternate_titles: vec!["沙丘".into()],
            release_year: Some(2021),
            popularity: 95.0,
            overview: None,
            poster_path: None,
            vote_average: Some(7.8),
            genre_ids: vec![878],
            origin_countries: vec!["US".into()],
        };

        match evaluate_candidates(&parsed, &[dune_1984, dune_2021]) {
            RecognitionDecision::Matched {
                candidate, score, ..
            } => {
                assert_eq!(candidate.media_external_id, "438631");
                assert!(score >= 0.85);
            }
            other @ RecognitionDecision::NeedsManualFix { .. } => {
                panic!("expected clear match, got {other:?}")
            }
        }
    }

    #[test]
    fn english_filename_matches_chinese_work_via_folder_or_title_variants() {
        let mortal = CandidateMatch {
            media_source: "tmdb".into(),
            media_external_id: "106449".into(),
            media_kind: "anime".into(),
            title: "凡人修仙传".into(),
            original_title: Some("凡人修仙传".into()),
            alternate_titles: vec![],
            release_year: Some(2020),
            popularity: 20.0,
            overview: None,
            poster_path: None,
            vote_average: Some(8.6),
            genre_ids: vec![16],
            origin_countries: vec!["CN".into()],
        };
        let mut parsed = mk_parsed(
            "A Record of a Mortal's Journey to Immortality",
            Some(2020),
            MediaKindHint::Series,
        );
        assert!(matches!(
            evaluate_candidates(&parsed, std::slice::from_ref(&mortal)),
            RecognitionDecision::NeedsManualFix { .. }
        ));

        let with_variants = CandidateMatch {
            alternate_titles: vec!["A Record of a Mortal's Journey to Immortality".into()],
            ..mortal.clone()
        };
        assert!(matches!(
            evaluate_candidates(&parsed, &[with_variants]),
            RecognitionDecision::Matched { .. }
        ));

        parsed.alternate_title = Some("凡人修仙传".into());
        assert!(matches!(
            evaluate_candidates(&parsed, &[mortal]),
            RecognitionDecision::Matched { .. }
        ));
    }
}
