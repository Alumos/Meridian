//! Finds the `TMDb` work behind a title on another site's chart, which gives a name and a year only.

use crate::MediaError;
use crate::recognize::CandidateMatch;

use super::bangumi::norm;
use super::tmdb::TmdbClient;

/// Version and season marks sites append to a name.
const SUFFIXES: [&str; 18] = [
    "普通话",
    "国语版",
    "中文版",
    "粤语版",
    "粤语",
    "原声版",
    "年番",
    "特别篇",
    "普通话版",
    "国语",
    "中文",
    "中文配音",
    "中文配音版",
    "中配",
    "中配版",
    "TV版",
    "合集",
    "4K版",
];
/// How far the best known of several works of one name has to be ahead to be the one on a chart.
const POPULARITY_LEAD: f32 = 2.0;
/// Candidates whose other names are looked up when none carries the title itself.
const ALIAS_LOOKUPS: usize = 2;

/// The `TMDb` work called `title`, or `None` rather than a guess. `year` is the year of the film,
/// or of the season on the chart, if the site gives one; `kind` is `movie`, `tv` or `anime`.
pub async fn find_tmdb_by_title(
    tmdb: &TmdbClient,
    kind: &str,
    title: &str,
    year: Option<u16>,
) -> Result<Option<CandidateMatch>, MediaError> {
    let bare = without_marks(title, false);
    let names = [Some(title), (bare != title.trim()).then_some(bare.as_str())];
    if kind != "movie" {
        for name in names.into_iter().flatten() {
            let found = tmdb.search_tv(name, None).await?;
            if let Some(hit) = pick(&found, kind, name, year) {
                return Ok(Some(hit.clone()));
            }
            if let Some(hit) = by_alias(tmdb, &found, name, year).await? {
                return Ok(Some(hit));
            }
        }
        let series = without_marks(title, true);
        if series != bare {
            let found = tmdb.search_tv(&series, None).await?;
            if let Some(hit) = pick(&found, kind, &series, year)
                .or_else(|| started_by(&found, kind, &series, year))
            {
                return Ok(Some(hit.clone()));
            }
        }
        // Charts of animation and documentaries list films too. Without a year, a film that
        // shares the name of a series would be taken for it.
        if kind == "tv" && year.is_none() {
            return Ok(None);
        }
    }
    for name in names.into_iter().flatten() {
        let found = tmdb.search_movie(name, None).await?;
        if let Some(hit) = pick(&found, kind, name, year) {
            return Ok(Some(hit.clone()));
        }
        if let Some(hit) = by_alias(tmdb, &found, name, year).await? {
            return Ok(Some(hit));
        }
    }
    Ok(None)
}

/// The candidates with this very name. Dramas and the animation of the same story share one, so
/// those of the right kind go first.
fn named<'a>(found: &'a [CandidateMatch], kind: &str, title: &str) -> Vec<&'a CandidateMatch> {
    let name = norm(title);
    let mut same: Vec<_> = found
        .iter()
        .filter(|c| {
            std::iter::once(&c.title)
                .chain(c.original_title.as_ref())
                .any(|t| norm(t) == name)
        })
        .collect();
    if same.iter().any(|c| c.media_kind == kind) {
        same.retain(|c| c.media_kind == kind);
    }
    same
}

fn close(c: &CandidateMatch, year: u16) -> bool {
    c.release_year.is_some_and(|y| y.abs_diff(year) <= 1)
}

/// The candidate with this very name from that year. The same name from another year is a remake.
/// Without a year, the only one of that name, or the one far better known than the others.
fn pick<'a>(
    found: &'a [CandidateMatch],
    kind: &str,
    title: &str,
    year: Option<u16>,
) -> Option<&'a CandidateMatch> {
    let mut same = named(found, kind, title);
    if let Some(year) = year {
        return same.into_iter().find(|c| close(c, year));
    }
    same.sort_by(|a, b| b.popularity.total_cmp(&a.popularity));
    match same[..] {
        [only] => Some(only),
        [first, second, ..] => {
            (first.popularity >= second.popularity * POPULARITY_LEAD).then_some(first)
        }
        [] => None,
    }
}

/// The latest series of this name that had started by the year of the season.
fn started_by<'a>(
    found: &'a [CandidateMatch],
    kind: &str,
    title: &str,
    year: Option<u16>,
) -> Option<&'a CandidateMatch> {
    named(found, kind, title)
        .into_iter()
        .filter(|c| {
            c.release_year
                .is_some_and(|y| year.is_none_or(|season| y <= season))
        })
        .max_by_key(|c| c.release_year)
}

/// `TMDb` also finds works by their other names, without saying which one matched.
async fn by_alias(
    tmdb: &TmdbClient,
    found: &[CandidateMatch],
    title: &str,
    year: Option<u16>,
) -> Result<Option<CandidateMatch>, MediaError> {
    let name = norm(title);
    for c in found
        .iter()
        .filter(|c| year.is_none_or(|year| close(c, year)))
        .take(ALIAS_LOOKUPS)
    {
        let names = tmdb
            .title_variants(&c.media_kind, &c.media_external_id)
            .await?;
        if names.iter().any(|n| norm(n) == name) {
            return Ok(Some(c.clone()));
        }
    }
    Ok(None)
}

/// `名侦探柯南（中配）` → `名侦探柯南`; with `seasons` also `种地吧第4季` → `种地吧` and
/// `大王别慌张2` → `大王别慌张`.
fn without_marks(title: &str, seasons: bool) -> String {
    let mut name = title.trim();
    loop {
        let before = name;
        let inner = name.trim_end_matches([')', '）', ']', '】']);
        for suffix in SUFFIXES {
            if let Some(rest) = inner.strip_suffix(suffix) {
                name = rest.trim_end_matches(['(', '（', '[', '【', ' ']);
            }
        }
        if seasons
            && let Some(rest) = name.strip_suffix(['季', '部'])
            && let Some(rest) = rest
                .trim_end_matches(|c: char| {
                    c.is_ascii_digit() || c == ' ' || "一二三四五六七八九十".contains(c)
                })
                .strip_suffix('第')
        {
            name = rest.trim_end();
        }
        if name == before {
            break;
        }
    }
    if seasons {
        let bare = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if (1..=2).contains(&(name.len() - bare.len())) {
            name = bare.trim_end();
        }
    }
    // `年番` or `中文` alone is a name.
    if name.chars().count() < 2 {
        name = title.trim();
    }
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(id: u32, title: &str, year: u16) -> CandidateMatch {
        CandidateMatch {
            media_source: "tmdb".to_owned(),
            media_external_id: id.to_string(),
            media_kind: "tv".to_owned(),
            title: title.to_owned(),
            original_title: None,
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

    fn id(hit: Option<&CandidateMatch>) -> Option<&str> {
        hit.map(|c| c.media_external_id.as_str())
    }

    #[test]
    fn season_and_version_marks_are_dropped() {
        for (title, bare, series) in [
            ("种地吧第4季", "种地吧第4季", "种地吧"),
            ("奇妙风味 第二季", "奇妙风味 第二季", "奇妙风味"),
            ("蜡笔小新 第7季 普通话", "蜡笔小新 第7季", "蜡笔小新"),
            ("海绵宝宝 第15季[普通话版]", "海绵宝宝 第15季", "海绵宝宝"),
            (
                "海绵宝宝 普通话 第15季",
                "海绵宝宝 普通话 第15季",
                "海绵宝宝",
            ),
            ("名侦探柯南（中配）", "名侦探柯南", "名侦探柯南"),
            ("甄嬛记 TV版", "甄嬛记", "甄嬛记"),
            ("大主宰年番", "大主宰", "大主宰"),
            ("大王别慌张2", "大王别慌张2", "大王别慌张"),
            ("心诉", "心诉", "心诉"),
            ("1921", "1921", "1921"),
            ("24", "24", "24"),
            ("四季", "四季", "四季"),
            ("年番", "年番", "年番"),
        ] {
            assert_eq!(without_marks(title, false), bare, "{title}");
            assert_eq!(without_marks(title, true), series, "{title}");
        }
    }

    #[test]
    fn a_remake_of_the_same_name_is_not_taken() {
        let found = [work(1, "山河旧梦", 2009), work(2, "山河旧梦 前传", 2026)];
        let by_year = |year| id(pick(&found, "tv", "山河旧梦", Some(year)));
        assert_eq!(by_year(2026), None);
        assert_eq!(by_year(2010), Some("1"));
        assert_eq!(id(pick(&found, "tv", "山河·旧梦", None)), Some("1"));
    }

    #[test]
    fn without_a_year_only_a_far_better_known_work_is_taken() {
        let known = |n, popularity| CandidateMatch {
            popularity,
            ..work(n, "取经记", 2000)
        };
        let found = [known(1, 3.0), known(2, 20.0)];
        assert_eq!(id(pick(&found, "tv", "取经记", None)), Some("2"));
        let found = [known(1, 15.0), known(2, 20.0)];
        assert_eq!(id(pick(&found, "tv", "取经记", None)), None);
    }

    #[test]
    fn a_drama_and_its_animation_are_told_apart() {
        let animation = CandidateMatch {
            media_kind: "anime".to_owned(),
            popularity: 50.0,
            ..work(2, "雪刀行", 2025)
        };
        let found = [work(1, "雪刀行", 2021), animation];
        assert_eq!(id(pick(&found, "tv", "雪刀行", None)), Some("1"));
        assert_eq!(id(pick(&found, "anime", "雪刀行", None)), Some("2"));
        assert_eq!(id(pick(&found[..1], "anime", "雪刀行", None)), Some("1"));
    }

    #[test]
    fn a_later_season_belongs_to_the_latest_series_before_it() {
        let found = [
            work(1, "田野来信", 1979),
            work(2, "田野来信", 2005),
            work(3, "田野来信", 2028),
        ];
        let by_year = |year| id(started_by(&found, "tv", "田野来信", Some(year)));
        assert_eq!(by_year(2026), Some("2"));
        assert_eq!(by_year(1970), None);
    }
}
