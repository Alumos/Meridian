//! L5 cross-season episode layout alignment and `beyond_episode_count` guard (`DOC-08` §1.6).

use serde::{Deserialize, Serialize};

/// Authoritative season definition retrieved from metadata source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonLayoutEntry {
    pub season_number: i32,
    pub episode_count: i32,
}

/// Mapped `(season, episode)` placement or overflow diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeasonEpisodeSlot {
    Mapped {
        season: i32,
        episode: i32,
    },
    BeyondEpisodeCount {
        requested_season: i32,
        requested_episode: i32,
        max_episode_count: i32,
    },
}

/// Also considers whether files in the same directory show season-local numbering.
#[must_use]
pub fn align_season_layout_with_context(
    parsed_season: Option<i32>,
    parsed_episode: i32,
    episode_offset: i32,
    offset_season_scope: Option<i32>,
    regular_seasons: &[SeasonLayoutEntry],
    is_returning_series: bool,
    folder_restarts_from_one: bool,
) -> SeasonEpisodeSlot {
    let mut seasons: Vec<&SeasonLayoutEntry> = regular_seasons
        .iter()
        .filter(|s| s.season_number > 0 && s.episode_count > 0)
        .collect();
    seasons.sort_by_key(|s| s.season_number);

    // Special episodes (`Season 00`) never trigger regular overflow mapping.
    if parsed_season == Some(0) {
        return SeasonEpisodeSlot::Mapped {
            season: 0,
            episode: parsed_episode.max(1),
        };
    }

    let effective_season = parsed_season.unwrap_or(1);
    let adjusted_ep = if offset_season_scope.is_none_or(|scope| scope == effective_season) {
        parsed_episode.saturating_add(episode_offset)
    } else {
        parsed_episode
    };

    if adjusted_ep <= 0 {
        return SeasonEpisodeSlot::BeyondEpisodeCount {
            requested_season: effective_season,
            requested_episode: adjusted_ep,
            max_episode_count: 0,
        };
    }

    if seasons.is_empty() {
        return SeasonEpisodeSlot::Mapped {
            season: effective_season,
            episode: adjusted_ep,
        };
    }

    // If explicitly assigned to a specific season > 1, validate directly against that season's count.
    if let Some(explicit_s) = parsed_season
        && explicit_s > 1
    {
        let entry = seasons
            .iter()
            .copied()
            .find(|s| s.season_number == explicit_s);
        if let Some(entry) = entry {
            let max_allowed = if is_returning_series && Some(&entry) == seasons.last() {
                entry.episode_count.saturating_add(4)
            } else {
                entry.episode_count
            };
            if adjusted_ep <= max_allowed {
                return SeasonEpisodeSlot::Mapped {
                    season: explicit_s,
                    episode: adjusted_ep,
                };
            }
        }
        if episode_offset == 0
            && !folder_restarts_from_one
            && let mapped @ SeasonEpisodeSlot::Mapped { season, .. } =
                map_absolute_episode(adjusted_ep, &seasons, is_returning_series)
        {
            let same_season = entry.is_some() && season == explicit_s;
            // A different season split needs a substantially larger number than a small overrun.
            let shifted_split = seasons.len() > 1
                && season >= 2
                && adjusted_ep > seasons[0].episode_count
                && adjusted_ep >= entry.map_or(30, |s| s.episode_count.saturating_add(10));
            let single_long_season =
                seasons.len() == 1 && seasons[0].episode_count >= 50 && adjusted_ep >= 40;
            if same_season || shifted_split || single_long_season {
                return mapped;
            }
        }
        return SeasonEpisodeSlot::BeyondEpisodeCount {
            requested_season: explicit_s,
            requested_episode: adjusted_ep,
            max_episode_count: entry.map_or(0, |s| s.episode_count),
        };
    }

    // For `season == None` or `season == Some(1)`, allow absolute episode numbering across seasons.
    map_absolute_episode(adjusted_ep, &seasons, is_returning_series)
}

/// Converts an absolute episode index (`1..=N`) into `(season_number, episode_number)`.
#[must_use]
pub fn map_absolute_episode(
    abs_ep: i32,
    sorted_seasons: &[&SeasonLayoutEntry],
    is_returning_series: bool,
) -> SeasonEpisodeSlot {
    let mut remaining = abs_ep;
    for (idx, season) in sorted_seasons.iter().enumerate() {
        if remaining <= season.episode_count {
            return SeasonEpisodeSlot::Mapped {
                season: season.season_number,
                episode: remaining,
            };
        }
        let is_last = idx + 1 == sorted_seasons.len();
        if is_last && is_returning_series && remaining <= season.episode_count.saturating_add(4) {
            return SeasonEpisodeSlot::Mapped {
                season: season.season_number,
                episode: remaining,
            };
        }
        remaining = remaining.saturating_sub(season.episode_count);
    }

    let last_count = sorted_seasons.last().map_or(0, |s| s.episode_count);
    SeasonEpisodeSlot::BeyondEpisodeCount {
        requested_season: sorted_seasons.last().map_or(1, |s| s.season_number),
        requested_episode: abs_ep,
        max_episode_count: last_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn align_season_layout(
        parsed_season: Option<i32>,
        parsed_episode: i32,
        episode_offset: i32,
        offset_season_scope: Option<i32>,
        regular_seasons: &[SeasonLayoutEntry],
        is_returning_series: bool,
    ) -> SeasonEpisodeSlot {
        align_season_layout_with_context(
            parsed_season,
            parsed_episode,
            episode_offset,
            offset_season_scope,
            regular_seasons,
            is_returning_series,
            false,
        )
    }

    fn layout(counts: &[i32]) -> Vec<SeasonLayoutEntry> {
        (1..)
            .zip(counts)
            .map(|(season_number, &episode_count)| SeasonLayoutEntry {
                season_number,
                episode_count,
            })
            .collect()
    }

    #[test]
    fn maps_continuous_episode_numbers_with_explicit_season_labels() {
        let layout = layout(&[61, 16, 14, 39]);
        for (source_season, absolute, season, episode) in [
            (3, 78, 3, 1),
            (3, 91, 3, 14),
            (2, 62, 2, 1),
            (3, 70, 2, 9),
            (3, 2, 3, 2),
        ] {
            assert_eq!(
                align_season_layout(Some(source_season), absolute, 0, None, &layout, false),
                SeasonEpisodeSlot::Mapped { season, episode }
            );
        }
    }

    #[test]
    fn preserves_bounds_when_numbering_evidence_is_weak() {
        let long = layout(&[1150]);
        assert_eq!(
            align_season_layout(Some(5), 180, 0, None, &long, false),
            SeasonEpisodeSlot::Mapped {
                season: 1,
                episode: 180
            }
        );
        for (counts, season, ep, offset, restarts) in [
            (&[1150][..], 2, 1, 0, false),
            (&[1150][..], 2, 45, 0, true),
            (&[12, 12, 12][..], 3, 15, 0, false),
            (&[12, 12][..], 2, 13, 0, true),
            (&[61, 16, 14][..], 3, 77, 1, false),
        ] {
            assert!(matches!(
                align_season_layout_with_context(
                    Some(season),
                    ep,
                    offset,
                    None,
                    &layout(counts),
                    false,
                    restarts
                ),
                SeasonEpisodeSlot::BeyondEpisodeCount { .. }
            ));
        }
    }

    #[test]
    fn maps_absolute_episodes_and_blocks_ended_overflow() {
        let layout = vec![
            SeasonLayoutEntry {
                season_number: 1,
                episode_count: 24,
            },
            SeasonLayoutEntry {
                season_number: 2,
                episode_count: 12,
            },
        ];

        assert_eq!(
            align_season_layout(Some(1), 28, 0, None, &layout, false),
            SeasonEpisodeSlot::Mapped {
                season: 2,
                episode: 4,
            }
        );

        assert_eq!(
            align_season_layout(Some(2), 14, 0, None, &layout, false),
            SeasonEpisodeSlot::BeyondEpisodeCount {
                requested_season: 2,
                requested_episode: 14,
                max_episode_count: 12,
            }
        );

        // Ongoing show tolerates slight ahead-of-metadata episode within window
        assert_eq!(
            align_season_layout(Some(2), 13, 0, None, &layout, true),
            SeasonEpisodeSlot::Mapped {
                season: 2,
                episode: 13,
            }
        );
    }
}
