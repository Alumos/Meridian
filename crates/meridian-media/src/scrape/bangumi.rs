//! Bangumi (`api.bgm.tv`, v0) client for the anime identity link of `FR-03`: resolve a
//! `{bgm-…}` anchor to its `TMDb` work, and link anime works found on `TMDb` to their Bangumi
//! subject. Public subjects need no token.

use std::sync::Arc;
use std::time::Duration;

use moka::future::Cache;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;

use crate::error::MediaError;
use crate::recognize::types::CandidateMatch;
use crate::scrape::tmdb::TmdbClient;

const DEFAULT_BANGUMI_BASE_URL: &str = "https://api.bgm.tv";
/// Generic product UA: Bangumi asks for an app name and refuses library defaults.
const USER_AGENT: &str = concat!(
    "meridian-media/",
    env!("CARGO_PKG_VERSION"),
    " (self-hosted)"
);
const MAX_CONCURRENT_REQUESTS: usize = 2;
const CACHE_CAPACITY: u64 = 512;
const CACHE_TTL: Duration = Duration::from_hours(1);
/// Bangumi subject type for anime.
const SUBJECT_TYPE_ANIME: u8 = 2;
/// `TMDb` genre id for animation.
const TMDB_GENRE_ANIMATION: i32 = 16;

/// The identifying part of a Bangumi subject.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BangumiSubject {
    pub id: u64,
    #[serde(rename = "type")]
    pub subject_type: u8,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub name_cn: String,
    /// Air date, `YYYY-MM-DD`.
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub platform: String,
}

impl BangumiSubject {
    /// Year of the air date.
    #[must_use]
    pub fn year(&self) -> Option<u16> {
        self.date.as_deref()?.get(..4)?.parse().ok()
    }

    /// Theatrical releases map to `TMDb` movies, everything else to TV.
    #[must_use]
    pub fn is_movie(&self) -> bool {
        let p = self.platform.to_ascii_lowercase();
        p.contains("剧场版") || p.contains("劇場版") || p.contains("movie") || p.contains("电影")
    }

    /// Original name first, then the Chinese one; empty names skipped.
    #[must_use]
    pub fn titles(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for t in [self.name.trim(), self.name_cn.trim()] {
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }
}

#[derive(Debug, Deserialize)]
struct PagedSubjects {
    #[serde(default)]
    data: Vec<BangumiSubject>,
}

/// Cover image URLs of a subject.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BangumiImages {
    #[serde(default)]
    pub large: String,
    #[serde(default)]
    pub common: String,
}

/// Site-wide rank (0 when unranked) and average score.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BangumiRating {
    #[serde(default)]
    pub rank: u32,
    #[serde(default)]
    pub score: f32,
}

/// A subject from the ranked browse list, with its cover and rating.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BangumiRankedSubject {
    #[serde(flatten)]
    pub subject: BangumiSubject,
    #[serde(default)]
    pub images: Option<BangumiImages>,
    #[serde(default)]
    pub rating: BangumiRating,
}

impl BangumiRankedSubject {
    /// Best cover URL: the 400px rendition, else the original.
    #[must_use]
    pub fn cover_url(&self) -> Option<String> {
        let images = self.images.as_ref()?;
        [images.common.trim(), images.large.trim()]
            .into_iter()
            .find(|u| !u.is_empty())
            .map(str::to_owned)
    }
}

#[derive(Debug, Deserialize)]
struct PagedRankedSubjects {
    #[serde(default)]
    data: Vec<BangumiRankedSubject>,
}

/// Rate-limited, cached Bangumi v0 client.
#[derive(Clone)]
pub struct BangumiClient {
    base_url: String,
    gate: Arc<Semaphore>,
    subjects: Cache<u64, Option<BangumiSubject>>,
    searches: Cache<String, Vec<BangumiSubject>>,
}

impl Default for BangumiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl BangumiClient {
    /// Builds a client against `api.bgm.tv`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_base_url(DEFAULT_BANGUMI_BASE_URL)
    }

    /// Builds a client against another base URL (tests, mirrors).
    #[must_use]
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            gate: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            subjects: Cache::builder()
                .max_capacity(CACHE_CAPACITY)
                .time_to_live(CACHE_TTL)
                .build(),
            searches: Cache::builder()
                .max_capacity(CACHE_CAPACITY)
                .time_to_live(CACHE_TTL)
                .build(),
        }
    }

    /// Fetches one subject; `None` when Bangumi does not know it (or hides it without a token).
    pub async fn subject(&self, id: u64) -> Result<Option<BangumiSubject>, MediaError> {
        self.subjects
            .try_get_with(id, async {
                let _permit = self.gate.acquire().await.map_err(request_err)?;
                let resp = meridian_core::outbound::shared_client()
                    .map_err(request_err)?
                    .get(format!("{}/v0/subjects/{id}", self.base_url))
                    .timeout(Duration::from_secs(15))
                    .header(reqwest::header::USER_AGENT, USER_AGENT)
                    .send()
                    .await
                    .map_err(request_err)?;
                let subject = if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    None
                } else {
                    Some(
                        resp.error_for_status()
                            .map_err(request_err)?
                            .json::<BangumiSubject>()
                            .await
                            .map_err(request_err)?,
                    )
                };
                Ok::<_, MediaError>(subject)
            })
            .await
            .map_err(|err| cached_error(&err))
    }

    /// Searches anime subjects by keyword, limited to `year` when known (experimental v0 API).
    pub async fn search_anime(
        &self,
        keyword: &str,
        year: Option<u16>,
    ) -> Result<Vec<BangumiSubject>, MediaError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Ok(Vec::new());
        }
        let key = format!("{keyword}\u{1f}{year:?}");
        self.searches
            .try_get_with(key, async {
                let mut filter = json!({ "type": [SUBJECT_TYPE_ANIME], "nsfw": false });
                if let Some(y) = year {
                    filter["air_date"] =
                        json!([format!(">={y}-01-01"), format!("<{}-01-01", y + 1)]);
                }
                let _permit = self.gate.acquire().await.map_err(request_err)?;
                let page: PagedSubjects = meridian_core::outbound::shared_client()
                    .map_err(request_err)?
                    .post(format!("{}/v0/search/subjects?limit=10", self.base_url))
                    .timeout(Duration::from_secs(15))
                    .header(reqwest::header::USER_AGENT, USER_AGENT)
                    .json(&json!({ "keyword": keyword, "filter": filter }))
                    .send()
                    .await
                    .map_err(request_err)?
                    .error_for_status()
                    .map_err(request_err)?
                    .json()
                    .await
                    .map_err(request_err)?;
                Ok::<_, MediaError>(page.data)
            })
            .await
            .map_err(|err| cached_error(&err))
    }

    /// One page of anime subjects by site rank, limited to an air year when given.
    pub async fn ranked_anime(
        &self,
        offset: u32,
        limit: u32,
        year: Option<u16>,
    ) -> Result<Vec<BangumiRankedSubject>, MediaError> {
        let year = year.map(|y| format!("&year={y}")).unwrap_or_default();
        let url = format!(
            "{}/v0/subjects?type={SUBJECT_TYPE_ANIME}&sort=rank&limit={}&offset={offset}{year}",
            self.base_url,
            limit.clamp(1, 50)
        );
        let _permit = self.gate.acquire().await.map_err(request_err)?;
        let page: PagedRankedSubjects = meridian_core::outbound::shared_client()
            .map_err(request_err)?
            .get(url)
            .timeout(Duration::from_secs(15))
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await
            .map_err(request_err)?
            .error_for_status()
            .map_err(request_err)?
            .json()
            .await
            .map_err(request_err)?;
        Ok(page.data)
    }
}

/// Looks a Bangumi subject up on `TMDb` by each of its names (movie or TV by platform) and
/// keeps only a strict match from [`pick_tmdb_for_bangumi`].
pub async fn find_tmdb_for_bangumi(
    tmdb: &TmdbClient,
    subject: &BangumiSubject,
) -> Result<Option<CandidateMatch>, MediaError> {
    let movie = subject.is_movie();
    for name in subject.titles() {
        let found = if movie {
            tmdb.search_movie(name, None).await?
        } else {
            tmdb.search_tv(name, None).await?
        };
        if let Some(hit) = pick_tmdb_for_bangumi(subject, &found) {
            return Ok(Some(hit.clone()));
        }
    }
    Ok(None)
}

fn cached_error(err: &Arc<MediaError>) -> MediaError {
    match err.as_ref() {
        MediaError::MetadataRequest(message) => MediaError::MetadataRequest(message.clone()),
        other => MediaError::MetadataRequest(other.to_string()),
    }
}

fn request_err(err: impl std::fmt::Display) -> MediaError {
    MediaError::MetadataRequest(format!("Bangumi 接口调用失败: {err}"))
}

/// Lowercase without whitespace and common punctuation, for title equality.
pub(super) fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn years_close(a: Option<u16>, b: Option<u16>) -> bool {
    matches!((a, b), (Some(x), Some(y)) if x.abs_diff(y) <= 1)
}

/// Picks the `TMDb` search result that is the Bangumi subject: a title match within a year of
/// the air date wins; a lone title match or a lone close year is accepted only when it is the
/// sole such candidate. Never just the first result.
#[must_use]
pub fn pick_tmdb_for_bangumi<'a>(
    subject: &BangumiSubject,
    candidates: &'a [CandidateMatch],
) -> Option<&'a CandidateMatch> {
    let names: Vec<String> = subject.titles().into_iter().map(norm).collect();
    let title_hit = |c: &CandidateMatch| {
        std::iter::once(c.title.as_str())
            .chain(c.original_title.as_deref())
            .chain(c.alternate_titles.iter().map(String::as_str))
            .any(|t| names.contains(&norm(t)))
    };
    let year = subject.year();
    if let Some(best) = candidates
        .iter()
        .find(|c| title_hit(c) && years_close(c.release_year, year))
    {
        return Some(best);
    }
    let sole = |hits: Vec<&'a CandidateMatch>| (hits.len() == 1).then(|| hits[0]);
    sole(candidates.iter().filter(|c| title_hit(c)).collect()).or_else(|| {
        sole(
            candidates
                .iter()
                .filter(|c| years_close(c.release_year, year))
                .collect(),
        )
    })
}

/// Picks the Bangumi subject for a `TMDb` anime work: same name (original or Chinese) and,
/// when both are known, the same air year; movies only match theatrical subjects.
#[must_use]
pub fn pick_bangumi_for_work<'a>(
    title: &str,
    original_title: Option<&str>,
    year: Option<u16>,
    is_movie: bool,
    subjects: &'a [BangumiSubject],
) -> Option<&'a BangumiSubject> {
    let wanted: Vec<String> = std::iter::once(title)
        .chain(original_title)
        .map(norm)
        .filter(|s| !s.is_empty())
        .collect();
    subjects.iter().find(|s| {
        s.subject_type == SUBJECT_TYPE_ANIME
            && s.is_movie() == is_movie
            && s.titles().into_iter().any(|t| wanted.contains(&norm(t)))
            && match (year, s.year()) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    })
}

/// Whether a work is anime worth linking to Bangumi (`DOC-08` §2.1): the anime kind, or an
/// animation from Japan or China.
#[must_use]
pub fn is_anime_work(media_kind: &str, genre_ids: &[i32], origin_countries: &[String]) -> bool {
    media_kind == "anime"
        || (genre_ids.contains(&TMDB_GENRE_ANIMATION)
            && origin_countries.iter().any(|c| c == "JP" || c == "CN"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranked_subject_reads_cover_and_rank() {
        let raw = r#"{"id":326,"type":2,"name":"攻殻機動隊","name_cn":"攻壳机动队","date":"2004-01-01",
            "platform":"TV","images":{"large":"https://l/326.jpg","common":"https://c/326.jpg"},
            "rating":{"rank":1,"total":10,"score":9.2},"eps":26}"#;
        let s: BangumiRankedSubject = serde_json::from_str(raw).expect("parse");
        assert_eq!(s.subject.id, 326);
        assert_eq!(s.rating.rank, 1);
        assert_eq!(s.cover_url().as_deref(), Some("https://c/326.jpg"));
        let bare: BangumiRankedSubject =
            serde_json::from_str(r#"{"id":1,"type":2,"images":null}"#).expect("parse");
        assert_eq!(bare.rating.rank, 0);
        assert_eq!(bare.cover_url(), None);
    }

    fn subject(name: &str, name_cn: &str, date: &str, platform: &str) -> BangumiSubject {
        BangumiSubject {
            id: 1,
            subject_type: SUBJECT_TYPE_ANIME,
            name: name.to_owned(),
            name_cn: name_cn.to_owned(),
            date: Some(date.to_owned()),
            platform: platform.to_owned(),
        }
    }

    fn cand(id: &str, title: &str, original: &str, year: u16) -> CandidateMatch {
        CandidateMatch {
            media_source: "tmdb".to_owned(),
            media_external_id: id.to_owned(),
            media_kind: "tv".to_owned(),
            title: title.to_owned(),
            original_title: Some(original.to_owned()),
            alternate_titles: Vec::new(),
            release_year: Some(year),
            popularity: 0.0,
            overview: None,
            poster_path: None,
            vote_average: None,
            genre_ids: Vec::new(),
            origin_countries: Vec::new(),
        }
    }

    #[test]
    fn subject_fields_parse_from_v0_json() {
        let s: BangumiSubject = serde_json::from_str(
            r#"{"id":253,"type":2,"name":"カウボーイビバップ","name_cn":"星际牛仔",
                "date":"1998-10-23","platform":"TV","eps":26,"rating":{"score":9.1}}"#,
        )
        .expect("parse");
        assert_eq!(s.year(), Some(1998));
        assert!(!s.is_movie());
        assert_eq!(s.titles(), vec!["カウボーイビバップ", "星际牛仔"]);
        assert!(subject("x", "", "2001-09-01", "剧场版").is_movie());
    }

    #[test]
    fn tmdb_pick_requires_title_or_year_evidence() {
        let s = subject("カウボーイビバップ", "星际牛仔", "1998-10-23", "TV");
        let remake = cand("2", "Cowboy Bebop", "Cowboy Bebop", 2021);
        let anime = cand("30991", "星际牛仔", "カウボーイビバップ", 1998);
        let pool = [remake.clone(), anime];
        assert_eq!(
            pick_tmdb_for_bangumi(&s, &pool).map(|c| c.media_external_id.as_str()),
            Some("30991")
        );
        // Unrelated results with other years are refused, not taken as the first hit.
        assert!(pick_tmdb_for_bangumi(&s, &[remake]).is_none());
        // A sole same-title result is accepted even when TMDb dates it differently.
        let late = cand("9", "星际牛仔", "x", 2005);
        assert_eq!(
            pick_tmdb_for_bangumi(&s, std::slice::from_ref(&late))
                .map(|c| c.media_external_id.as_str()),
            Some("9")
        );
    }

    #[test]
    fn bangumi_pick_needs_same_name_year_and_format() {
        let tv = subject("進撃の巨人", "进击的巨人", "2013-04-07", "TV");
        let movie = BangumiSubject {
            id: 2,
            ..subject("進撃の巨人", "进击的巨人", "2013-04-07", "剧场版")
        };
        let other_year = BangumiSubject {
            id: 3,
            ..subject("進撃の巨人", "进击的巨人", "2020-12-07", "TV")
        };
        let pool = [other_year, movie, tv];
        let hit = pick_bangumi_for_work("进击的巨人", Some("進撃の巨人"), Some(2013), false, &pool);
        assert_eq!(hit.map(|s| s.id), Some(1));
        assert_eq!(
            pick_bangumi_for_work("进击的巨人", None, Some(2013), true, &pool).map(|s| s.id),
            Some(2)
        );
        assert!(pick_bangumi_for_work("鬼灭之刃", None, Some(2019), false, &pool).is_none());
    }

    #[test]
    fn anime_detection_follows_kind_or_origin() {
        let jp = ["JP".to_owned()];
        let us = ["US".to_owned()];
        assert!(is_anime_work("anime", &[], &[]));
        assert!(is_anime_work("tv", &[16], &jp));
        assert!(!is_anime_work("tv", &[16], &us));
        assert!(!is_anime_work("movie", &[18], &jp));
    }
}
