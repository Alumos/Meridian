//! Title and episode matching, shared by every source.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::comment::unescape;

/// What the viewer watches, as the sources compare it.
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub title: String,
    pub year: Option<u16>,
    /// 0 for movies.
    pub season: u32,
    /// 0 for movies.
    pub episode: u32,
    pub movie: bool,
    pub anime: bool,
}

impl Identity {
    /// The catalogue search text.
    pub fn keyword(&self) -> String {
        if self.season > 1 {
            format!("{} 第{}季", self.title, self.season)
        } else {
            self.title.clone()
        }
    }

    /// Whether a catalogue year fits; catalogues and TMDb often differ by a year
    /// (festival premiere against theatrical release).
    pub fn year_close(&self, year: i64) -> bool {
        self.year.is_none_or(|y| (i64::from(y) - year).abs() <= 1)
    }

    fn year_text(&self) -> Option<String> {
        self.year.map(|y| y.to_string())
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"第([0-9]+)季|season([0-9]+)|([0-9]+)(?:st|nd|rd|th)season"));
static TRAILING_KIND: LazyLock<Regex> = LazyLock::new(|| re(r"(?:tv|剧场版|电影)$"));
const CHINESE_NUMBERS: [&str; 9] = ["一", "二", "三", "四", "五", "六", "七", "八", "九"];

/// Folds a title for comparison: no markup, case or width, Chinese season
/// numbers as digits, letters and digits only.
pub fn normalized(s: &str) -> String {
    let lowered = unescape(&TAG.replace_all(s, "")).to_lowercase();
    let mut s: String = lowered.nfkc().collect();
    for (i, d) in CHINESE_NUMBERS.iter().enumerate() {
        let n = format!("第{}季", i + 1);
        s = s
            .replace(&format!("第{d}季"), &n)
            .replace(&format!("第{d}部"), &n);
    }
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Compares a catalogue title with the identity, season included.
pub fn title_matches(candidate: &str, id: &Identity) -> bool {
    let title = normalized(&id.title);
    if title.is_empty() {
        return false;
    }
    let c = normalized(candidate);
    let mut found = 0;
    for caps in SEASON.captures_iter(&c) {
        found += 1;
        let n = caps
            .iter()
            .skip(1)
            .flatten()
            .next()
            .map_or(0, |m| m.as_str().parse::<u32>().unwrap_or(0));
        if n != id.season {
            return false;
        }
    }
    if id.season > 1 && found == 0 {
        return false;
    }
    let stripped = SEASON.replace_all(&c, "");
    TRAILING_KIND.replace(&stripped, "") == SEASON.replace_all(&title, "")
}

static CUSTOM_COUNTS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:\s*\((?:库内|搜索):\s*\d+(?:\s*[-,]\s*\d+)*\))+\s*$"));
static CUSTOM_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\s*\((?:并行\s+)?来源:\s*[\p{L}\p{N}_.-]+(?:\s+年份:\s*((?:19|20)\d{2}))?\)\s*$")
});
static CUSTOM_FROM: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*(?-u:\b)from\s+[\p{L}\p{N}_.-]+\s*$"));
static CUSTOM_LABELS: LazyLock<Regex> = LazyLock::new(|| re(r"(?:\s*【[^】]*】)+\s*$"));
static CUSTOM_YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\s*\(((?:19|20)\d{2})\)\s*$"));
static KIND_MOVIE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)电影|剧场版|(?-u:\b)(?:movie|film)(?-u:\b)"));
static KIND_SERIES: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)电视剧|连续剧|番剧|(?-u:\b)(?:tv|tvseries|series)(?-u:\b)"));
static EPISODE_EXTRA: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:预告(?:片)?|花絮|片花|精彩片段)(?:[：:\s]|$)|(?-u:\b)(?:trailer|teaser|clip)(?-u:\b)",
    )
});
static EPISODE_LABELS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:【[^】]*】\s*)+"));
static EPISODE_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:第\s*(\d+)\s*[集话期]|(?:EP?|Episode)\s*(\d+)(?-u:\b)|(\d+)(?:\s|[.、:：-]|$))")
});

/// Reads the decorated titles of dandanplay-style aggregators
/// (`名称 (2024)【电影】 from xxx (来源: yyy)`).
pub fn custom_title_matches(title: &str, kind: &str, year: &str, id: &Identity) -> bool {
    let mut c: String = unescape(title).nfkc().collect();
    c = CUSTOM_COUNTS.replace(&c, "").into_owned();
    let mut year = year.trim().to_owned();
    if let Some(caps) = CUSTOM_SOURCE.captures(&c) {
        if year.is_empty()
            && let Some(y) = caps.get(1)
        {
            year = y.as_str().to_owned();
        }
        let start = caps.get(0).map_or(c.len(), |m| m.start());
        c.truncate(start);
    }
    let wanted_year = id.year_text();
    if id.movie
        && let Some(want) = &wanted_year
        && !year.is_empty()
        && &year != want
    {
        return false;
    }
    c = CUSTOM_FROM.replace(&c, "").into_owned();
    let mut kind = kind.to_owned();
    let labels = CUSTOM_LABELS.find(&c).map(|m| m.start());
    if let Some(start) = labels {
        kind.push_str(&c[start..]);
    }
    let (movie, series) = (KIND_MOVIE.is_match(&kind), KIND_SERIES.is_match(&kind));
    if movie && !id.movie || series && id.movie {
        return false;
    }
    if let Some(start) = labels {
        c = c[..start].trim().to_owned();
    }
    if title_matches(&c, id) {
        return true;
    }
    if let Some(caps) = CUSTOM_YEAR.captures(&c) {
        // A later TV season may have another year than the premiere.
        if id.movie
            && let Some(want) = &wanted_year
            && &caps[1] != want
        {
            return false;
        }
        let start = caps.get(0).map_or(c.len(), |m| m.start());
        c.truncate(start);
    }
    title_matches(&c, id)
}

/// Picks the episode on a custom API, skipping trailers and extras.
pub fn custom_episode_matches(title: &str, number: &str, id: &Identity) -> bool {
    let title = EPISODE_LABELS.replace(title, "");
    let title = title.trim();
    if EPISODE_EXTRA.is_match(title) {
        return false;
    }
    if id.movie {
        return true;
    }
    let number = number.trim();
    if !number.is_empty() {
        return number.parse::<u32>().is_ok_and(|n| n == id.episode);
    }
    EPISODE_NUMBER
        .captures(title)
        .and_then(|caps| {
            caps.iter()
                .skip(1)
                .flatten()
                .next()
                .map(|m| m.as_str().to_owned())
        })
        .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n == id.episode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv(title: &str, season: u32, episode: u32) -> Identity {
        Identity {
            title: title.to_owned(),
            season,
            episode,
            ..Identity::default()
        }
    }

    fn movie(title: &str, year: u16) -> Identity {
        Identity {
            title: title.to_owned(),
            year: Some(year),
            movie: true,
            ..Identity::default()
        }
    }

    #[test]
    fn normalizes_titles() {
        assert_eq!(normalized("<em>庆余年</em> 第二季"), "庆余年第2季");
        assert_eq!(normalized("ＳＰＹ×ＦＡＭＩＬＹ"), "spyfamily");
        assert_eq!(normalized("进击的巨人 第三部"), "进击的巨人第3季");
    }

    #[test]
    fn matches_titles_by_season() {
        assert!(title_matches("庆余年第二季", &tv("庆余年", 2, 1)));
        assert!(!title_matches("庆余年", &tv("庆余年", 2, 1)));
        assert!(title_matches("庆余年", &tv("庆余年", 1, 1)));
        assert!(!title_matches("庆余年第二季", &tv("庆余年", 1, 1)));
        assert!(title_matches("流浪地球 电影", &movie("流浪地球", 2019)));
        assert!(!title_matches("流浪地球2", &movie("流浪地球", 2019)));
        assert!(title_matches(
            "SPY×FAMILY Season 2",
            &tv("SPY×FAMILY", 2, 3)
        ));
    }

    #[test]
    fn reads_custom_titles() {
        let m = movie("流浪地球", 2019);
        assert!(custom_title_matches(
            "流浪地球 (2019)【电影】 from tencent (来源: renren)",
            "",
            "",
            &m
        ));
        assert!(!custom_title_matches(
            "流浪地球 (2019)【电视剧】",
            "",
            "",
            &m
        ));
        assert!(!custom_title_matches(
            "流浪地球 (来源: 360 年份: 2023)",
            "",
            "",
            &m
        ));
        let s = tv("葬送的芙莉莲", 1, 5);
        assert!(custom_title_matches(
            "葬送的芙莉莲 (库内: 1-28)",
            "tvseries",
            "2023",
            &s
        ));
        assert!(!custom_title_matches("葬送的芙莉莲", "movie", "", &s));
    }

    #[test]
    fn picks_custom_episodes() {
        let s = tv("x", 1, 5);
        assert!(custom_episode_matches("第5集", "", &s));
        assert!(custom_episode_matches("【独家】EP5 标题", "", &s));
        assert!(custom_episode_matches("05. 标题", "", &s));
        assert!(!custom_episode_matches("第6话", "", &s));
        assert!(!custom_episode_matches("预告：第5集", "", &s));
        assert!(custom_episode_matches("任意", "5", &s));
        assert!(custom_episode_matches("正片", "", &movie("x", 2020)));
        assert!(!custom_episode_matches("Trailer", "", &movie("x", 2020)));
    }

    #[test]
    fn tolerates_a_year_apart() {
        let m = movie("流浪地球", 2019);
        assert!(m.year_close(2020) && m.year_close(2018) && m.year_close(2019));
        assert!(!m.year_close(2023));
        assert!(tv("x", 1, 1).year_close(1990));
    }

    #[test]
    fn builds_keywords() {
        assert_eq!(tv("庆余年", 2, 1).keyword(), "庆余年 第2季");
        assert_eq!(tv("庆余年", 1, 1).keyword(), "庆余年");
    }
}
