//! Metadata the library already holds for a slot. A new version of a film or episode takes it
//! over as it is instead of being scraped like a new work.

use meridian_db::{MediaEpisodeRecord, MediaItemDetail, MediaItemRecord};
use serde_json::Value;

use crate::quality::ItemMatch;
use crate::recognize::{ExternalAnchor, ParsedMedia};
use crate::scrape::{ScrapedCastMember, ScrapedEpisode, ScrapedMediaDetails, ScrapedSeason};

/// A film, or one episode of a series, that already has a file and complete metadata.
#[derive(Clone)]
pub(crate) struct StoredSlot {
    pub item: MediaItemRecord,
    pub episode: Option<MediaEpisodeRecord>,
    seasons: Vec<ScrapedSeason>,
}

fn filled(text: Option<&str>) -> bool {
    text.is_some_and(|t| !t.trim().is_empty())
}

impl StoredSlot {
    /// The slot `(season, episode)` of `work`, none for a film. `None` when nothing is held there
    /// or its metadata has gaps a scrape might fill. So is a work with a name of its own: folders
    /// follow the scraped title, which it no longer has.
    pub(crate) fn of(work: &MediaItemDetail, slot: Option<(i32, i32)>) -> Option<Self> {
        let item = &work.item;
        let complete = item.media_source == "tmdb"
            && filled(item.poster_path.as_deref())
            && filled(item.overview.as_deref())
            && !item.locked_fields.iter().any(|f| f == "title")
            && (item.media_kind == "movie") == slot.is_none();
        if !complete {
            return None;
        }
        let episode = match slot {
            None => None,
            Some((season, number)) => Some(
                work.episodes
                    .iter()
                    .find(|e| e.season_number == season && e.episode_number == number)
                    .filter(|e| filled(e.title.as_deref()))
                    .filter(|e| filled(e.overview.as_deref()) || filled(e.still_path.as_deref()))?,
            ),
        };
        let episode_id = episode.map(|e| e.id);
        work.files
            .iter()
            .any(|f| f.is_current && f.episode_id == episode_id)
            .then(|| Self {
                item: item.clone(),
                episode: episode.cloned(),
                seasons: work
                    .seasons
                    .iter()
                    .map(|s| ScrapedSeason {
                        season_number: s.season_number,
                        name: s.title.clone(),
                        episode_count: s.episode_count,
                        overview: s.overview.clone(),
                        poster_path: None,
                        poster_url: None,
                    })
                    .collect(),
            })
    }

    /// The slot a file is for when it is a version of one of `works`, which upgrades were just
    /// fetched for. Only files that say plainly which episode they are.
    pub(crate) fn expected(
        parsed: &ParsedMedia,
        episode_offset: i32,
        works: &[MediaItemDetail],
    ) -> Option<Self> {
        if works.is_empty() || episode_offset != 0 {
            return None;
        }
        let identities: Vec<_> = works.iter().map(|w| (&w.item).into()).collect();
        let ItemMatch::One(hit) = crate::quality::match_library_item(parsed, &identities) else {
            return None;
        };
        let other_work = parsed.anchors.iter().any(|a| match a {
            ExternalAnchor::Tmdb(id) => hit.media_external_id != id.to_string(),
            ExternalAnchor::Imdb(id) => hit.imdb_id.as_ref().is_some_and(|own| own != id),
            _ => false,
        });
        if other_work {
            return None;
        }
        let slot = if hit.media_kind == "movie" {
            None
        } else {
            Some((parsed.season?, *parsed.episodes.first()?))
        };
        Self::of(works.iter().find(|w| w.item.id == hit.id)?, slot)
    }

    pub(crate) fn slot(&self) -> (Option<i32>, Option<i32>) {
        let episode = self.episode.as_ref();
        (
            episode.map(|e| e.season_number),
            episode.map(|e| e.episode_number),
        )
    }

    /// The stored metadata in the form a scrape returns it.
    pub(crate) fn details(&self) -> ScrapedMediaDetails {
        let item = &self.item;
        let meta = &item.metadata_json;
        let status = meta.get("status").and_then(Value::as_str);
        ScrapedMediaDetails {
            media_source: item.media_source.clone(),
            media_external_id: item.media_external_id.clone(),
            tmdb_id: item.media_external_id.parse().unwrap_or(0),
            media_kind: item.media_kind.clone(),
            title: item.title.clone(),
            original_title: item.original_title.clone(),
            release_year: item.release_year.and_then(|y| u16::try_from(y).ok()),
            content_rating: item.content_rating.clone(),
            overview: item.overview.clone(),
            poster_path: None,
            poster_url: None,
            backdrop_path: None,
            backdrop_url: None,
            logo_path: None,
            logo_url: None,
            origin_countries: item.origin_countries.clone(),
            genre_ids: item.genre_ids.clone(),
            rating_tmdb: item.rating_tmdb,
            imdb_id: item.imdb_id.clone(),
            status: status.map(str::to_owned),
            is_returning: status == Some("Returning Series"),
            seasons: self.seasons.clone(),
            cast: stored_cast(meta),
            metadata_json: meta.clone(),
        }
    }

    pub(crate) fn episode_meta(&self) -> Option<ScrapedEpisode> {
        self.episode.as_ref().map(|e| ScrapedEpisode {
            season_number: e.season_number,
            episode_number: e.episode_number,
            name: e.title.clone(),
            overview: e.overview.clone(),
            air_date: e.air_date.map(|d| d.to_string()),
            runtime_sec: e.runtime_sec,
            still_path: None,
            still_url: None,
        })
    }
}

fn stored_cast(meta: &Value) -> Vec<ScrapedCastMember> {
    let text = |m: &Value, key: &str| m.get(key).and_then(Value::as_str).map(str::to_owned);
    meta.get("cast")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .zip(0..)
        .filter_map(|(m, order)| {
            Some(ScrapedCastMember {
                id: m.get("id").and_then(Value::as_u64).unwrap_or(0),
                name: text(m, "name")?,
                character: text(m, "character"),
                profile_path: text(m, "profile_path"),
                profile_url: None,
                order,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use meridian_db::MediaFileRecord;
    use serde_json::json;
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;
    use crate::recognize::parse_media_filename;

    fn work(kind: &str) -> MediaItemDetail {
        let id = Uuid::from_u128(1);
        let epoch = OffsetDateTime::UNIX_EPOCH;
        let series = kind != "movie";
        let episode = |number: i32, overview: Option<&str>| MediaEpisodeRecord {
            id: Uuid::from_u128(100 + u128::try_from(number).unwrap()),
            media_item_id: id,
            season_id: id,
            season_number: 1,
            episode_number: number,
            title: Some("T".to_owned()),
            air_date: None,
            runtime_sec: None,
            overview: overview.map(str::to_owned),
            still_path: None,
        };
        let episodes = if series {
            vec![
                episode(1, Some("o")),
                episode(2, None),
                episode(3, Some("o")),
            ]
        } else {
            Vec::new()
        };
        let file = |episode_id| MediaFileRecord {
            id: Uuid::now_v7(),
            media_item_id: id,
            episode_id,
            storage_node_id: None,
            local_or_strm_path: String::new(),
            size_bytes: 0,
            washing_score: 0,
            manual_locked: false,
            is_duplicate_candidate: false,
            spec_tags: json!({}),
            sha1: None,
            duration_ms: None,
            probe_status: String::new(),
            is_current: true,
            version_slot: "default".to_owned(),
            companion_files: json!([]),
            created_at: epoch,
            updated_at: epoch,
        };
        let files = if series {
            episodes[..2].iter().map(|e| file(Some(e.id))).collect()
        } else {
            vec![file(None)]
        };
        MediaItemDetail {
            item: MediaItemRecord {
                id,
                library_id: id,
                media_kind: kind.to_owned(),
                media_source: "tmdb".to_owned(),
                media_external_id: "603".to_owned(),
                title: "沙丘".to_owned(),
                original_title: Some("Dune".to_owned()),
                release_year: Some(2021),
                content_rating: None,
                overview: Some("o".to_owned()),
                poster_path: Some("sha".to_owned()),
                backdrop_path: None,
                origin_countries: Vec::new(),
                genre_ids: Vec::new(),
                pinyin_initials: String::new(),
                pinyin_full: String::new(),
                rating_douban: None,
                rating_tmdb: None,
                imdb_id: None,
                douban_id: None,
                bangumi_id: None,
                rating_imdb: None,
                rating_community: None,
                locked_fields: Vec::new(),
                manual_image_types: Vec::new(),
                metadata_json: json!({ "cast": [{ "id": 1, "name": "A", "character": "B" }] }),
                created_at: epoch,
                updated_at: epoch,
            },
            seasons: Vec::new(),
            episodes,
            files,
            streams_by_file: HashMap::new(),
        }
    }

    fn expects(name: &str, works: &[MediaItemDetail]) -> Option<(Option<i32>, Option<i32>)> {
        StoredSlot::expected(&parse_media_filename(name, None, None), 0, works).map(|s| s.slot())
    }

    #[test]
    fn only_held_and_complete_slots_are_taken_over() {
        let show = [work("tv")];
        assert_eq!(
            expects("Dune.S01E01.2160p.mkv", &show),
            Some((Some(1), Some(1)))
        );
        assert_eq!(expects("Dune.S01E02.2160p.mkv", &show), None, "no overview");
        assert_eq!(
            expects("Dune.S01E03.2160p.mkv", &show),
            None,
            "a new episode"
        );
        assert_eq!(expects("Dune.2160p.mkv", &show), None, "which episode?");
        assert_eq!(expects("Other.S01E01.2160p.mkv", &show), None);

        let mut film = work("movie");
        assert_eq!(
            expects("Dune.2021.2160p.mkv", std::slice::from_ref(&film)),
            Some((None, None))
        );
        assert_eq!(
            expects("Dune.1984.2160p.mkv", std::slice::from_ref(&film)),
            None
        );
        let slot = StoredSlot::of(&film, None).unwrap();
        assert_eq!(slot.details().cast[0].name, "A");
        assert_eq!(slot.details().tmdb_id, 603);

        film.item.locked_fields = vec!["title".to_owned()];
        assert!(StoredSlot::of(&film, None).is_none(), "renamed by hand");
    }
}
