//! Finds the `TMDb` work behind a title on another site's chart, which gives a name and a year only.

use crate::MediaError;
use crate::recognize::CandidateMatch;

use super::bangumi::norm;
use super::tmdb::TmdbClient;

/// Version and season marks sites append to the name of a series.
const SUFFIXES: [&str; 8] = [
    "普通话",
    "国语版",
    "中文版",
    "粤语版",
    "粤语",
    "原声版",
    "年番",
    "特别篇",
];
/// Candidates whose other names are looked up when none carries the title itself.
const ALIAS_LOOKUPS: usize = 2;

/// The `TMDb` work called `title`, or `None` rather than a guess. `year` is the year of the film,
/// or of the season on the chart; `kind` is `movie`, `tv` or `anime`.
pub async fn find_tmdb_by_title(
    tmdb: &TmdbClient,
    kind: &str,
    title: &str,
    year: Option<u16>,
) -> Result<Option<CandidateMatch>, MediaError> {
    if kind != "movie" {
        let found = tmdb.search_tv(title, None).await?;
        if let Some(hit) = pick(&found, title, year) {
            return Ok(Some(hit.clone()));
        }
        if let Some(hit) = by_alias(tmdb, &found, title, year).await? {
            return Ok(Some(hit));
        }
        if let Some(series) = series_title(title) {
            let found = tmdb.search_tv(&series, None).await?;
            if let Some(hit) =
                pick(&found, &series, year).or_else(|| started_by(&found, &series, year))
            {
                return Ok(Some(hit.clone()));
            }
        }
    }
    // Charts of animation and documentaries list films too.
    let found = tmdb.search_movie(title, None).await?;
    if let Some(hit) = pick(&found, title, year) {
        return Ok(Some(hit.clone()));
    }
    by_alias(tmdb, &found, title, year).await
}

fn named(c: &CandidateMatch, name: &str) -> bool {
    std::iter::once(&c.title)
        .chain(c.original_title.as_ref())
        .any(|t| norm(t) == name)
}

fn close(c: &CandidateMatch, year: u16) -> bool {
    c.release_year.is_some_and(|y| y.abs_diff(year) <= 1)
}

fn sole<'a>(mut hits: impl Iterator<Item = &'a CandidateMatch>) -> Option<&'a CandidateMatch> {
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// The candidate with this very name from that year; without a year, the only one of that name.
/// The same name from another year is a remake.
fn pick<'a>(
    found: &'a [CandidateMatch],
    title: &str,
    year: Option<u16>,
) -> Option<&'a CandidateMatch> {
    let name = norm(title);
    let mut same = found.iter().filter(|c| named(c, &name));
    match year {
        Some(year) => same.find(|c| close(c, year)),
        None => sole(same),
    }
}

/// The latest series of this name that had started by the year of the season.
fn started_by<'a>(
    found: &'a [CandidateMatch],
    title: &str,
    year: Option<u16>,
) -> Option<&'a CandidateMatch> {
    let name = norm(title);
    found
        .iter()
        .filter(|c| named(c, &name))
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
    let Some(year) = year else { return Ok(None) };
    let name = norm(title);
    for c in found.iter().filter(|c| close(c, year)).take(ALIAS_LOOKUPS) {
        let names = tmdb
            .title_variants(&c.media_kind, &c.media_external_id)
            .await?;
        if names.iter().any(|n| norm(n) == name) {
            return Ok(Some(c.clone()));
        }
    }
    Ok(None)
}

/// `种地吧第4季` → `种地吧`, `蜡笔小新 第7季 普通话` → `蜡笔小新`; `None` when nothing was appended.
fn series_title(title: &str) -> Option<String> {
    let mut name = title.trim();
    loop {
        let before = name;
        for suffix in SUFFIXES {
            name = name.strip_suffix(suffix).unwrap_or(name).trim_end();
        }
        if let Some(rest) = name.strip_suffix(['季', '部'])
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
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if (1..=2).contains(&(name.len() - bare.len())) {
        name = bare.trim_end();
    }
    (name != title.trim() && name.chars().count() >= 2).then(|| name.to_owned())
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
        for (title, series) in [
            ("种地吧第4季", Some("种地吧")),
            ("奇妙风味 第二季", Some("奇妙风味")),
            ("蜡笔小新 第7季 普通话", Some("蜡笔小新")),
            ("海绵宝宝 普通话 第15季", Some("海绵宝宝")),
            ("大主宰年番", Some("大主宰")),
            ("大王别慌张2", Some("大王别慌张")),
            ("此生要去的100个地方2", Some("此生要去的100个地方")),
            ("心诉", None),
            ("1921", None),
            ("24", None),
            ("四季", None),
        ] {
            assert_eq!(series_title(title).as_deref(), series, "{title}");
        }
    }

    #[test]
    fn a_remake_of_the_same_name_is_not_taken() {
        let found = [work(1, "山河旧梦", 2009), work(2, "山河旧梦 前传", 2026)];
        assert_eq!(id(pick(&found, "山河旧梦", Some(2026))), None);
        assert_eq!(id(pick(&found, "山河旧梦", Some(2010))), Some("1"));
        assert_eq!(id(pick(&found, "山河·旧梦", None)), Some("1"));
    }

    #[test]
    fn a_later_season_belongs_to_the_latest_series_before_it() {
        let found = [
            work(1, "田野来信", 1979),
            work(2, "田野来信", 2005),
            work(3, "田野来信", 2028),
        ];
        assert_eq!(id(started_by(&found, "田野来信", Some(2026))), Some("2"));
        assert_eq!(id(started_by(&found, "田野来信", Some(1970))), None);
    }
}
