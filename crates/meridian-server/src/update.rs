//! Build version, image update check and one-click update.
//!
//! The check reads the image's tag list straight from its registry (registry v2 API with
//! the anonymous bearer-token challenge, so GHCR and Docker Hub both work) and compares
//! the newest semver tag with the version baked in at build time.
//!
//! Applying an update is delegated to the `updater` service of `compose.yaml` (Watchtower,
//! label-scoped to the Meridian container): Meridian never touches the Docker socket.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, LINK, WWW_AUTHENTICATE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;

const DEFAULT_IMAGE: &str = "alumos0804/meridian:latest";
const NO_UPDATER: &str =
    "没有启用一键更新，请在部署目录执行 docker compose pull && docker compose up -d";
const CHECK_TTL: Duration = Duration::from_mins(30);
const MAX_TAG_PAGES: usize = 10;
/// Written by hand for every release. The release workflow also attaches it to the image index,
/// where the running version reads what a newer one changes.
const BUNDLED_CHANGELOG: &str = include_str!("../changelog.json");
const CHANGELOG_ANNOTATION: &str = "org.meridian.changelog";
const INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
const MAX_SHOWN_RELEASES: usize = 10;

/// Version this binary was built as (`MERIDIAN_VERSION` from CI, else the crate version).
#[must_use]
pub fn current_version() -> &'static str {
    match option_env!("MERIDIAN_VERSION") {
        Some(v) if !v.trim().is_empty() => v.trim().trim_start_matches('v'),
        _ => env!("CARGO_PKG_VERSION"),
    }
}

/// Git commit this binary was built from, when CI provided it.
#[must_use]
pub fn build_commit() -> Option<&'static str> {
    option_env!("MERIDIAN_COMMIT")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// What changed in one release (`changelog.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNotes {
    pub version: String,
    pub date: String,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub improved: Vec<String>,
    #[serde(default)]
    pub fixed: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Changelog {
    releases: Vec<ReleaseNotes>,
}

/// Result of an update check, as shown on the settings page.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub current: String,
    pub commit: Option<String>,
    pub image: String,
    pub latest: Option<String>,
    pub update_available: bool,
    pub can_apply: bool,
    /// Why the update cannot be applied from the web page.
    pub blocked_reason: Option<String>,
    pub checked_at: String,
    pub error: Option<String>,
}

/// `registry/repository:tag` split into what the registry API needs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageRef {
    api_host: String,
    repository: String,
    /// Empty when the reference is pinned by digest.
    tag: String,
}

fn parse_image_ref(raw: &str) -> Option<ImageRef> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (name, digest) = match raw.split_once('@') {
        Some((n, _)) => (n, true),
        None => (raw, false),
    };
    let last_slash = name.rfind('/').map_or(0, |i| i + 1);
    let (path, tag) = match name[last_slash..].rfind(':') {
        Some(i) => (&name[..last_slash + i], &name[last_slash + i + 1..]),
        None => (name, "latest"),
    };
    let (registry, repository) = match path.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            (first.to_ascii_lowercase(), rest.to_owned())
        }
        _ => ("docker.io".to_owned(), path.to_owned()),
    };
    if repository.is_empty() {
        return None;
    }
    let (api_host, repository) = if registry == "docker.io" || registry == "index.docker.io" {
        let repo = if repository.contains('/') {
            repository
        } else {
            format!("library/{repository}")
        };
        ("registry-1.docker.io".to_owned(), repo)
    } else {
        (registry, repository)
    };
    Some(ImageRef {
        api_host,
        repository: repository.to_ascii_lowercase(),
        tag: if digest {
            String::new()
        } else {
            tag.to_owned()
        },
    })
}

/// How the running image's tag follows new releases.
#[derive(Debug, PartialEq, Eq)]
enum Track {
    /// `latest`: every release.
    All,
    /// `MAJOR.MINOR`: releases of that line.
    Line(u64, u64),
    /// An exact version, a digest or a custom tag: never moves.
    Pinned,
}

fn track_of(tag: &str) -> Track {
    if tag == "latest" {
        return Track::All;
    }
    let mut parts = tag.split('.');
    match (
        parts.next().and_then(|p| p.parse().ok()),
        parts.next().and_then(|p| p.parse().ok()),
        parts.next(),
    ) {
        (Some(major), Some(minor), None) => Track::Line(major, minor),
        _ => Track::Pinned,
    }
}

/// Newest semver tag on `track` (pinned images look at every release).
fn newest_tag(tags: &[String], track: &Track) -> Option<semver::Version> {
    tags.iter()
        .filter_map(|t| semver::Version::parse(t.trim_start_matches('v')).ok())
        .filter(|v| match track {
            Track::Line(major, minor) => v.major == *major && v.minor == *minor,
            Track::All | Track::Pinned => true,
        })
        .max()
}

fn image_ref_raw() -> String {
    std::env::var("MERIDIAN_IMAGE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_IMAGE.to_owned())
}

fn updater_config() -> Option<(String, String)> {
    let url = std::env::var("MERIDIAN_UPDATER_URL").ok()?;
    let token = std::env::var("MERIDIAN_UPDATER_TOKEN").ok()?;
    let (url, token) = (url.trim().trim_end_matches('/'), token.trim());
    (!url.is_empty() && !token.is_empty()).then(|| (url.to_owned(), token.to_owned()))
}

fn update_request(
    method: reqwest::Method,
    url: impl reqwest::IntoUrl,
    timeout: Duration,
) -> Result<reqwest::RequestBuilder, String> {
    Ok(meridian_core::outbound::shared_client()
        .map_err(|err| err.to_string())?
        .request(method, url)
        .timeout(timeout)
        .header(
            reqwest::header::USER_AGENT,
            format!("meridian/{} (self-hosted)", current_version()),
        ))
}

/// Parses `Bearer realm="…",service="…",scope="…"`.
fn parse_challenge(header: &str) -> Option<(String, Vec<(String, String)>)> {
    let rest = header.trim().strip_prefix("Bearer ")?;
    let mut realm = None;
    let mut params = Vec::new();
    for part in rest.split(',') {
        let (k, v) = part.split_once('=')?;
        let (k, v) = (k.trim(), v.trim().trim_matches('"'));
        if k == "realm" {
            realm = Some(v.to_owned());
        } else {
            params.push((k.to_owned(), v.to_owned()));
        }
    }
    Some((realm?, params))
}

async fn anonymous_token(challenge: &str) -> Result<String, String> {
    let (realm, params) = parse_challenge(challenge).ok_or("镜像仓库的认证方式不受支持")?;
    let mut url = reqwest::Url::parse(&realm).map_err(|_| "镜像仓库的认证地址无效".to_owned())?;
    url.query_pairs_mut().extend_pairs(&params);
    let body: Value = update_request(reqwest::Method::GET, url, Duration::from_secs(15))?
        .send()
        .await
        .map_err(|_| "获取镜像仓库访问令牌失败".to_owned())?
        .json()
        .await
        .map_err(|_| "镜像仓库令牌格式有误".to_owned())?;
    body.get("token")
        .or_else(|| body.get("access_token"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "镜像仓库拒绝匿名访问，镜像可能未公开".to_owned())
}

/// `<…>; rel="next"` from a `Link` header, resolved against the registry host.
fn next_link(resp: &reqwest::Response, api_host: &str) -> Option<String> {
    let link = resp.headers().get(LINK)?.to_str().ok()?;
    let target = link
        .split(';')
        .next()?
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    if !link.contains("rel=\"next\"") || target.is_empty() {
        return None;
    }
    Some(if target.starts_with("http") {
        target.to_owned()
    } else {
        format!("https://{api_host}{target}")
    })
}

/// Reads `url` from the registry of `image`, with an anonymous token when it asks for one.
async fn registry_get(
    url: &str,
    accept: &str,
    token: &mut Option<String>,
) -> Result<reqwest::Response, String> {
    let send = |token: Option<&str>| -> Result<_, String> {
        let req = update_request(reqwest::Method::GET, url, Duration::from_secs(15))?
            .header(ACCEPT, accept);
        Ok(match token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
        .send())
    };
    let mut resp = send(token.as_deref())?
        .await
        .map_err(|_| "连不上镜像仓库".to_owned())?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && token.is_none() {
        let challenge = resp
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        *token = Some(anonymous_token(&challenge).await?);
        resp = send(token.as_deref())?
            .await
            .map_err(|_| "连不上镜像仓库".to_owned())?;
    }
    if !resp.status().is_success() {
        return Err(format!("镜像仓库返回 {}", resp.status().as_u16()));
    }
    Ok(resp)
}

async fn list_tags(image: &ImageRef) -> Result<Vec<String>, String> {
    let mut url = Some(format!(
        "https://{}/v2/{}/tags/list?n=1000",
        image.api_host, image.repository
    ));
    let mut token: Option<String> = None;
    let mut tags = Vec::new();
    for _ in 0..MAX_TAG_PAGES {
        let Some(page) = url.take() else { break };
        let resp = registry_get(&page, "application/json", &mut token).await?;
        url = next_link(&resp, &image.api_host);
        let body: Value = resp
            .json()
            .await
            .map_err(|_| "镜像仓库返回的内容无法解析".to_owned())?;
        tags.extend(
            body.get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    Ok(tags)
}

/// The changelog attached to the image index of `version`.
async fn published_releases(image: &ImageRef, version: &str) -> Result<Vec<ReleaseNotes>, String> {
    let url = format!(
        "https://{}/v2/{}/manifests/{version}",
        image.api_host, image.repository
    );
    let index: Value = registry_get(&url, INDEX_MEDIA_TYPE, &mut None)
        .await?
        .json()
        .await
        .map_err(|_| "镜像仓库返回的内容无法解析".to_owned())?;
    let text = index["annotations"][CHANGELOG_ANNOTATION]
        .as_str()
        .ok_or("镜像没有附带更新日志")?;
    parse_changelog(text)
}

fn parse_changelog(text: &str) -> Result<Vec<ReleaseNotes>, String> {
    serde_json::from_str::<Changelog>(text)
        .map(|log| log.releases)
        .map_err(|err| format!("更新日志格式有误：{err}"))
}

/// Changes of the versions an update brings, newest first; those of the running version when
/// there is no update. Empty when the new image's changelog cannot be read.
pub async fn notes() -> Vec<ReleaseNotes> {
    // A published version never changes, so its changelog is read only once.
    static PUBLISHED: Mutex<Option<(String, Vec<ReleaseNotes>)>> = Mutex::const_new(None);
    let status = check(false).await;
    let newer = status.latest.filter(|_| status.update_available);
    let (Some(latest), Some(image)) = (&newer, parse_image_ref(&status.image)) else {
        let bundled = parse_changelog(BUNDLED_CHANGELOG).unwrap_or_default();
        return notes_for(bundled, current_version(), None);
    };
    let mut published = PUBLISHED.lock().await;
    if published
        .as_ref()
        .is_none_or(|(version, _)| version != latest)
    {
        match published_releases(&image, latest).await {
            Ok(releases) => *published = Some((latest.clone(), releases)),
            Err(err) => {
                tracing::warn!(error = %err, version = %latest, "failed to read the changelog");
                return Vec::new();
            }
        }
    }
    let releases = published
        .as_ref()
        .map(|(_, r)| r.clone())
        .unwrap_or_default();
    notes_for(releases, current_version(), Some(latest))
}

/// The releases after `current` up to `latest`; without a newer one, the release `current` is
/// (a test build counts as the release it leads to).
fn notes_for(
    mut releases: Vec<ReleaseNotes>,
    current: &str,
    latest: Option<&str>,
) -> Vec<ReleaseNotes> {
    let parse = |v: &str| semver::Version::parse(v.trim_start_matches('v')).ok();
    let Some(current) = parse(current) else {
        return Vec::new();
    };
    let newer = latest.and_then(parse).filter(|latest| *latest > current);
    releases.retain(|r| {
        parse(&r.version).is_some_and(|v| match &newer {
            Some(latest) => v > current && v <= *latest,
            None => (v.major, v.minor, v.patch) == (current.major, current.minor, current.patch),
        })
    });
    releases.sort_by_key(|r| std::cmp::Reverse(parse(&r.version)));
    releases.truncate(MAX_SHOWN_RELEASES);
    releases
}

fn cache() -> &'static Mutex<Option<(Instant, UpdateStatus)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, UpdateStatus)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// Checks the registry for a newer image; results are cached for 30 minutes unless `force`.
pub async fn check(force: bool) -> UpdateStatus {
    let mut guard = cache().lock().await;
    if !force
        && let Some((at, status)) = guard.as_ref()
        && at.elapsed() < CHECK_TTL
    {
        return status.clone();
    }
    let status = run_check().await;
    *guard = Some((Instant::now(), status.clone()));
    status
}

async fn run_check() -> UpdateStatus {
    let raw = image_ref_raw();
    let current = current_version().to_owned();
    let mut status = UpdateStatus {
        current: current.clone(),
        commit: build_commit().map(str::to_owned),
        image: raw.clone(),
        latest: None,
        update_available: false,
        can_apply: false,
        blocked_reason: None,
        checked_at: now_rfc3339(),
        error: None,
    };
    let Some(image) = parse_image_ref(&raw) else {
        status.error = Some("无法识别镜像地址".to_owned());
        return status;
    };
    let track = track_of(&image.tag);

    let tags = list_tags(&image).await;
    match tags {
        Ok(tags) => {
            if let Some(latest) = newest_tag(&tags, &track) {
                status.update_available =
                    semver::Version::parse(&current).is_ok_and(|cur| latest > cur);
                status.latest = Some(latest.to_string());
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "update check failed");
            status.error = Some(e);
        }
    }

    status.blocked_reason = if track == Track::Pinned {
        Some(format!(
            "镜像版本固定为 {}，把 .env 里的 MERIDIAN_IMAGE 改为 latest 标签后才能在这里更新",
            if image.tag.is_empty() {
                "摘要"
            } else {
                &image.tag
            }
        ))
    } else if updater_config().is_none() {
        Some(NO_UPDATER.to_owned())
    } else {
        None
    };
    status.can_apply = status.blocked_reason.is_none();
    status
}

/// Asks the `updater` sidecar to pull the new image and recreate this container.
///
/// Returns once the request is accepted; this process is replaced shortly after.
pub async fn apply() -> Result<(), String> {
    let (url, token) = updater_config().ok_or_else(|| NO_UPDATER.to_owned())?;
    let request = update_request(
        reqwest::Method::POST,
        format!("{url}/v1/update?async=true"),
        Duration::from_secs(10),
    )?;
    *cache().lock().await = None;
    tracing::info!("requesting image update from updater");
    match request.bearer_auth(token).send().await {
        Ok(resp) if resp.status().is_success() => Ok(()),
        Ok(resp) => Err(match resp.status().as_u16() {
            401 | 403 => "更新服务拒绝了令牌，请检查 MERIDIAN_UPDATER_TOKEN".to_owned(),
            429 => "已有一次更新正在进行".to_owned(),
            code => format!("更新服务返回 {code}"),
        }),
        // A synchronous updater keeps the request open until it replaces us.
        Err(err) if err.is_timeout() => Ok(()),
        Err(_) => Err("连不上更新服务，请确认 updater 容器正在运行".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_image_references() {
        assert_eq!(
            parse_image_ref("ghcr.io/Alumos/meridian:latest"),
            Some(ImageRef {
                api_host: "ghcr.io".to_owned(),
                repository: "alumos/meridian".to_owned(),
                tag: "latest".to_owned(),
            })
        );
        let hub = parse_image_ref("someone/meridian").unwrap();
        assert_eq!(hub.api_host, "registry-1.docker.io");
        assert_eq!(hub.repository, "someone/meridian");
        assert_eq!(hub.tag, "latest");
        assert_eq!(
            parse_image_ref("meridian:0.1").unwrap().repository,
            "library/meridian"
        );
        let local = parse_image_ref("localhost:5000/meridian:dev").unwrap();
        assert_eq!(
            (local.api_host.as_str(), local.tag.as_str()),
            ("localhost:5000", "dev")
        );
        assert!(
            parse_image_ref("ghcr.io/a/b@sha256:abc")
                .unwrap()
                .tag
                .is_empty()
        );
    }

    #[test]
    fn picks_newest_tag_on_track() {
        let list = tags(&[
            "latest",
            "0.1",
            "0.1.0-alpha.1",
            "0.1.0-alpha.2",
            "0.2.0",
            "edge",
        ]);
        assert_eq!(newest_tag(&list, &Track::All).unwrap().to_string(), "0.2.0");
        assert_eq!(
            newest_tag(&list, &Track::Line(0, 1)).unwrap().to_string(),
            "0.1.0-alpha.2"
        );
        assert_eq!(track_of("latest"), Track::All);
        assert_eq!(track_of("0.1"), Track::Line(0, 1));
        assert_eq!(track_of("0.1.0-alpha.2"), Track::Pinned);
        assert_eq!(track_of("edge"), Track::Pinned);
    }

    #[test]
    fn shows_the_releases_an_update_brings() {
        let bundled = parse_changelog(BUNDLED_CHANGELOG).unwrap();
        assert!(bundled.iter().all(|r| {
            semver::Version::parse(&r.version).is_ok()
                && !(r.added.is_empty() && r.improved.is_empty() && r.fixed.is_empty())
        }));

        let releases = || {
            ["0.6.1", "0.7.1", "0.7.0", "0.8.0"]
                .map(|version| ReleaseNotes {
                    version: version.to_owned(),
                    date: String::new(),
                    added: vec![],
                    improved: vec![],
                    fixed: vec![],
                })
                .to_vec()
        };
        let versions = |current, latest| {
            notes_for(releases(), current, latest)
                .into_iter()
                .map(|r| r.version)
                .collect::<Vec<_>>()
        };
        assert_eq!(versions("0.6.1", Some("0.7.1")), ["0.7.1", "0.7.0"]);
        assert_eq!(versions("0.7.0", Some("0.7.0")), ["0.7.0"]);
        assert_eq!(versions("0.7.0-edge", Some("0.6.1")), ["0.7.0"]);
        assert_eq!(versions("0.7.0", None), ["0.7.0"]);
        assert!(versions("0.9.0", None).is_empty());
    }

    #[test]
    fn parses_registry_challenge() {
        let (realm, params) = parse_challenge(
            r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:alumos/meridian:pull""#,
        )
        .unwrap();
        assert_eq!(realm, "https://ghcr.io/token");
        assert!(params.contains(&(
            "scope".to_owned(),
            "repository:alumos/meridian:pull".to_owned()
        )));
    }

    /// Hits the real registry: `cargo test -p meridian-server live_registry -- --ignored`.
    #[tokio::test]
    #[ignore = "needs network"]
    async fn live_registry_check() {
        let status = run_check().await;
        assert!(status.error.is_none(), "{:?}", status.error);
        assert!(status.latest.is_some());
        println!("{status:?}");
    }

    /// `MERIDIAN_TEST_VERSION=edge cargo test -p meridian-server live_changelog -- --ignored`.
    #[tokio::test]
    #[ignore = "needs network"]
    async fn live_changelog() {
        let tag = std::env::var("MERIDIAN_TEST_VERSION").unwrap_or_else(|_| "latest".to_owned());
        let image = parse_image_ref(DEFAULT_IMAGE).unwrap();
        let releases = published_releases(&image, &tag).await.unwrap();
        assert!(!releases.is_empty());
        println!("{releases:?}");
    }

    /// Needs a running updater: set `MERIDIAN_UPDATER_URL` / `MERIDIAN_UPDATER_TOKEN`.
    #[tokio::test]
    #[ignore = "needs a running updater"]
    async fn live_updater_apply() {
        println!("{:?}", apply().await);
    }
}
