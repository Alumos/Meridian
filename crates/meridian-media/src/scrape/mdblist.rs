//! `MDBList` (`api.mdblist.com`) client: Rotten Tomatoes critic scores by `TMDb` id, with the
//! admin's own API key.
//!
//! The key travels in the query string, the only place `MDBList` accepts it, so URLs are
//! stripped from every error.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use thiserror::Error;

const DEFAULT_BASE_URL: &str = "https://api.mdblist.com";
const TIMEOUT: Duration = Duration::from_secs(10);
const BATCH_TIMEOUT: Duration = Duration::from_mins(1);
/// Most works one batch request may name.
pub const MDBLIST_BATCH: usize = 200;
/// Wait after a failure that names no time itself.
const DEFAULT_RETRY: Duration = Duration::from_mins(5);
const MAX_RETRY: Duration = Duration::from_hours(24);

#[derive(Debug, Error)]
pub enum MdblistError {
    #[error("MDBList 密钥无效")]
    KeyRejected,
    #[error("MDBList 请求次数已用完")]
    RateLimited { retry_after: Duration },
    #[error("MDBList 请求失败：{0}")]
    Request(String),
}

impl MdblistError {
    /// How long to leave `MDBList` alone.
    #[must_use]
    pub fn retry_after(&self) -> Duration {
        match self {
            Self::KeyRejected => MAX_RETRY,
            Self::RateLimited { retry_after } => *retry_after,
            Self::Request(_) => DEFAULT_RETRY,
        }
    }
}

impl From<reqwest::Error> for MdblistError {
    fn from(err: reqwest::Error) -> Self {
        Self::Request(err.without_url().to_string())
    }
}

#[derive(Debug, Default, Deserialize)]
struct TitleIds {
    #[serde(default)]
    tmdb: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Title {
    #[serde(default)]
    ids: TitleIds,
    #[serde(default)]
    ratings: Vec<SourceRating>,
}

#[derive(Debug, Deserialize)]
struct SourceRating {
    #[serde(default)]
    source: String,
    /// `MDBList`'s 0–100 scale.
    #[serde(default)]
    score: Option<f64>,
    /// The site's own scale, also 0–100 for Rotten Tomatoes.
    #[serde(default)]
    value: Option<f64>,
}

impl Title {
    /// The critic score in percent. 0 stands for "no reviews" at `MDBList`.
    fn critics(&self) -> Option<i16> {
        let rating = self.ratings.iter().find(|r| r.source == "tomatoes")?;
        let percent = rating.score.or(rating.value)?.round();
        #[allow(clippy::cast_possible_truncation)]
        (1.0..=100.0).contains(&percent).then_some(percent as i16)
    }
}

pub struct MdblistClient {
    base_url: String,
    api_key: String,
}

impl MdblistClient {
    #[must_use]
    pub fn new(api_key: String) -> Self {
        Self::with_base_url(DEFAULT_BASE_URL, api_key)
    }

    /// Builds a client against another base URL (tests).
    #[must_use]
    pub fn with_base_url(base_url: &str, api_key: String) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            api_key,
        }
    }

    fn url(&self, path: &str) -> Result<Url, MdblistError> {
        Url::parse_with_params(
            &format!("{}{path}", self.base_url),
            [("apikey", &self.api_key)],
        )
        .map_err(|err| MdblistError::Request(err.to_string()))
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response, MdblistError> {
        let request = meridian_core::outbound::shared_client()?
            .get(self.url(path)?)
            .timeout(TIMEOUT);
        Self::send(request).await
    }

    async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, MdblistError> {
        let resp = request.send().await?;
        match resp.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(MdblistError::KeyRejected),
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()?.trim().parse().ok())
                    .map_or(DEFAULT_RETRY, Duration::from_secs)
                    .min(MAX_RETRY);
                Err(MdblistError::RateLimited { retry_after })
            }
            _ => Ok(resp),
        }
    }

    /// Asks `MDBList` whether the key is valid.
    pub async fn check_key(&self) -> Result<(), MdblistError> {
        self.get("/user").await?.error_for_status()?;
        Ok(())
    }

    /// The Rotten Tomatoes critic score of a work; `None` when it has none.
    pub async fn tomatoes_critics(
        &self,
        is_movie: bool,
        tmdb_id: i64,
    ) -> Result<Option<i16>, MdblistError> {
        let kind = if is_movie { "movie" } else { "show" };
        let resp = self.get(&format!("/tmdb/{kind}/{tmdb_id}/")).await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(resp.error_for_status()?.json::<Title>().await?.critics())
    }

    /// Critic scores of up to [`MDBLIST_BATCH`] works with one request. Every id asked for is in
    /// the result; works `MDBList` does not know have no score.
    pub async fn tomatoes_critics_batch(
        &self,
        is_movie: bool,
        tmdb_ids: &[i64],
    ) -> Result<Vec<(i64, Option<i16>)>, MdblistError> {
        let kind = if is_movie { "movie" } else { "show" };
        let request = meridian_core::outbound::shared_client()?
            .post(self.url(&format!("/tmdb/{kind}/"))?)
            .timeout(BATCH_TIMEOUT)
            .json(&json!({ "ids": tmdb_ids }));
        let titles: Vec<Title> = Self::send(request)
            .await?
            .error_for_status()?
            .json()
            .await?;
        let found: HashMap<i64, Option<i16>> = titles
            .iter()
            .filter_map(|t| Some((t.ids.tmdb?, t.critics())))
            .collect();
        Ok(tmdb_ids
            .iter()
            .map(|id| (*id, found.get(id).copied().flatten()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn server(route: &str, response: ResponseTemplate) -> (MockServer, MdblistClient) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(route))
            .and(query_param("apikey", "k3y"))
            .respond_with(response)
            .mount(&server)
            .await;
        let client = MdblistClient::with_base_url(&server.uri(), "k3y".to_owned());
        (server, client)
    }

    #[tokio::test]
    async fn reads_the_critic_score_of_movies_and_shows() {
        let body = r#"{"title":"x","ratings":[
            {"source":"imdb","value":8.7,"score":87},
            {"source":"popcorn","value":85,"score":85},
            {"source":"tomatoes","value":83,"score":83,"votes":200}]}"#;
        let ok = || ResponseTemplate::new(200).set_body_raw(body, "application/json");
        let (_movie, client) = server("/tmdb/movie/603/", ok()).await;
        assert_eq!(client.tomatoes_critics(true, 603).await.unwrap(), Some(83));
        let (_show, client) = server("/tmdb/show/1396/", ok()).await;
        assert_eq!(
            client.tomatoes_critics(false, 1396).await.unwrap(),
            Some(83)
        );
    }

    #[tokio::test]
    async fn a_batch_answers_for_every_id_asked() {
        let server = MockServer::start().await;
        let body = r#"[
            {"ids":{"tmdb":37854},"ratings":[{"source":"tomatoes","value":null,"score":null}]},
            {"ids":{"tmdb":1396,"mal":null},"ratings":[{"source":"tomatoes","score":96}]}]"#;
        Mock::given(method("POST"))
            .and(path("/tmdb/show/"))
            .and(query_param("apikey", "k3y"))
            .and(body_json(json!({ "ids": [1396, 37854, 5] })))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
            .mount(&server)
            .await;
        let client = MdblistClient::with_base_url(&server.uri(), "k3y".to_owned());
        assert_eq!(
            client
                .tomatoes_critics_batch(false, &[1396, 37854, 5])
                .await
                .unwrap(),
            [(1396, Some(96)), (37854, None), (5, None)]
        );
    }

    #[test]
    fn missing_or_empty_scores_are_none() {
        for body in [
            r"{}",
            r#"{"ratings":[]}"#,
            r#"{"ratings":[{"source":"tomatoes","value":null,"score":null}]}"#,
            r#"{"ratings":[{"source":"tomatoes","value":0,"score":0}]}"#,
            r#"{"ratings":[{"source":"popcorn","value":85,"score":85}]}"#,
        ] {
            let title: Title = serde_json::from_str(body).unwrap();
            assert_eq!(title.critics(), None, "{body}");
        }
    }

    #[tokio::test]
    async fn failures_say_how_long_to_wait_and_never_show_the_key() {
        let route = "/tmdb/movie/1/";
        let (_a, client) = server(route, ResponseTemplate::new(404)).await;
        assert_eq!(client.tomatoes_critics(true, 1).await.unwrap(), None);

        let limited = ResponseTemplate::new(429).insert_header("Retry-After", "90");
        let (_b, client) = server(route, limited).await;
        let err = client.tomatoes_critics(true, 1).await.unwrap_err();
        assert_eq!(err.retry_after(), Duration::from_secs(90));

        let (_c, client) = server(route, ResponseTemplate::new(401)).await;
        let err = client.tomatoes_critics(true, 1).await.unwrap_err();
        assert!(matches!(err, MdblistError::KeyRejected));

        let (_d, client) = server(route, ResponseTemplate::new(500)).await;
        let err = client.tomatoes_critics(true, 1).await.unwrap_err();
        assert!(!format!("{err} {err:?}").contains("k3y"));
    }
}
