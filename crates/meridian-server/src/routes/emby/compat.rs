//! Emby / Jellyfin wire-compatibility helpers:
//! - Case-insensitive pre-routing URI normalization (`/emby/*`, `/jellyfin/*`, and root Emby paths)
//! - Case-insensitive, empty-value-tolerant query parameter extractor
//! - Lenient `X-Emby-Authorization` / `Authorization` header parser
//! - Reverse-proxy-aware origin builder (`X-Forwarded-Proto` / `X-Forwarded-Host`)

use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Instant;

use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Request, Uri, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::diag_logs::{NewEmbyTrace, PlaybackTrace, record_emby_trace};

/// Top-level Emby/Jellyfin path roots that never collide with Meridian SPA or API routes.
const UNAMBIGUOUS_EMBY_ROOTS: &[&str] = &[
    "system",
    "userviews",
    "userplayeditems",
    "userfavoriteitems",
    "items",
    "shows",
    "movies",
    "videos",
    "sessions",
    "library",
    "genres",
    "tags",
    "years",
    "officialratings",
    "search",
    "displaypreferences",
    "branding",
    "localization",
    "playback",
    "persons",
    "studios",
    "artists",
    "collections",
    "audio",
    "devices",
    "scheduledtasks",
    "packages",
    "clientlog",
    "environment",
];

/// Pre-routing middleware that:
/// 1. Normalizes Emby/Jellyfin paths (`/emby/*`, `/Emby/*`, `/jellyfin/*`, and root Emby paths of
///    any casing, duplicate/trailing slashes) into canonical lowercase `/emby/...` before Axum
///    route matching;
/// 2. Records a sanitized trace of every Emby HTTP request/response (status, latency, client,
///    redacted query params, and error preview on 4xx/5xx) in the bounded diagnostics ring buffer.
///
/// Non-Emby requests (SPA assets, `/api/v1/*`, `/play/*`, etc.) pay only a fast prefix check and
/// pass through untouched.
pub(crate) async fn emby_normalize_and_trace(mut req: Request<Body>, next: Next) -> Response {
    let raw_path = req.uri().path().to_owned();
    let normalized = canonical_emby_path(&raw_path, req.headers(), req.uri().query());
    let Some(new_path) = normalized else {
        return next.run(req).await;
    };

    let method = req.method().as_str().to_owned();
    let raw_query = req.uri().query().map(str::to_owned);
    let request_id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let client_meta = extract_client_meta(req.headers());
    let user_agent = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if let Some(new_uri) = replace_uri_path(req.uri(), &new_path) {
        *req.uri_mut() = new_uri;
    }

    let started = Instant::now();
    let resp = next.run(req).await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let playback = resp
        .extensions()
        .get::<PlaybackTrace>()
        .map(|trace| trace.0.clone());

    // Only inspect small error bodies (4xx/5xx) so 2xx/3xx streaming responses remain zero-copy.
    let (resp, error_preview) = if status >= 400
        && content_type.as_deref().is_none_or(|ct| {
            ct.starts_with("application/json")
                || ct.starts_with("application/problem+json")
                || ct.starts_with("text/")
        }) {
        let (parts, body) = resp.into_parts();
        match axum::body::to_bytes(body, 16 * 1024).await {
            Ok(bytes) => {
                let preview = String::from_utf8_lossy(&bytes).trim().to_owned();
                let preview = (!preview.is_empty()).then_some(preview);
                (Response::from_parts(parts, Body::from(bytes)), preview)
            }
            Err(_) => (Response::from_parts(parts, Body::empty()), None),
        }
    } else {
        (resp, None)
    };

    record_emby_trace(NewEmbyTrace {
        request_id,
        method,
        raw_path,
        normalized_path: Some(new_path),
        raw_query,
        client: client_meta.client,
        device: client_meta.device,
        user_agent,
        range,
        status,
        latency_ms,
        content_type,
        error_preview,
        playback,
    });

    resp
}

/// Returns `Some("/emby/...")` if the request path targets an Emby/Jellyfin endpoint; `None` for
/// Meridian SPA/API/static routes.
#[must_use]
pub(crate) fn canonical_emby_path(
    raw_path: &str,
    headers: &HeaderMap,
    raw_query: Option<&str>,
) -> Option<String> {
    let segments: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();
    let (&first, rest) = segments.split_first()?;
    let first_lower = first.to_ascii_lowercase();

    // Explicit `/emby/...` or `/jellyfin/...` prefix (any casing).
    if first_lower == "emby" || first_lower == "jellyfin" {
        if rest.is_empty() {
            return Some("/emby".to_owned());
        }
        return Some(build_canonical_emby_path(rest));
    }

    // `/api/danmu/...` (emby-plugin-danmu compatible endpoint mounted inside emby_router).
    if first_lower == "api"
        && rest
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("danmu"))
    {
        return Some(build_canonical_emby_path(&segments));
    }

    // `/users/...` and `/plugins/...` belong to Emby when there is a subpath, non-lowercase
    // root segment, or Emby auth hint; bare browser `GET /users` or `/plugins` serves the SPA.
    if first_lower == "users" || first_lower == "plugins" {
        if !rest.is_empty() || first != first_lower || has_emby_request_hint(headers, raw_query) {
            return Some(build_canonical_emby_path(&segments));
        }
        return None;
    }

    if UNAMBIGUOUS_EMBY_ROOTS.contains(&first_lower.as_str()) {
        return Some(build_canonical_emby_path(&segments));
    }

    None
}

fn build_canonical_emby_path(segments: &[&str]) -> String {
    let mut out = String::from("/emby");
    for seg in segments {
        out.push('/');
        out.push_str(&seg.to_ascii_lowercase());
    }
    out
}

fn has_emby_request_hint(headers: &HeaderMap, raw_query: Option<&str>) -> bool {
    if headers.contains_key("x-emby-token")
        || headers.contains_key("x-mediabrowser-token")
        || headers.contains_key("x-emby-authorization")
    {
        return true;
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let lower = auth.trim_start().to_ascii_lowercase();
        if lower.starts_with("mediabrowser") || lower.starts_with("emby") {
            return true;
        }
    }
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            let k = pair.split_once('=').map_or(pair, |(k, _)| k);
            if k.eq_ignore_ascii_case("api_key")
                || k.eq_ignore_ascii_case("apikey")
                || k.eq_ignore_ascii_case("x-emby-token")
                || k.eq_ignore_ascii_case("x-mediabrowser-token")
            {
                return true;
            }
        }
    }
    false
}

fn replace_uri_path(uri: &Uri, new_path: &str) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    let pq = match uri.query() {
        Some(q) => format!("{new_path}?{q}"),
        None => new_path.to_owned(),
    };
    parts.path_and_query = pq.parse().ok();
    Uri::from_parts(parts).ok()
}

/// Case-insensitive, empty-value-tolerant query string map for Emby endpoints.
///
/// Unlike `axum::extract::Query<T>`, this never rejects requests with `400 Bad Request` when a
/// client sends differing key casing (`seasonId` vs `SeasonId`), empty numeric parameters
/// (`Limit=`, `Season=`), or floating-point dimensions (`maxWidth=400.0`).
#[derive(Debug, Clone, Default)]
pub(crate) struct EmbyQueryMap {
    values: HashMap<String, String>,
}

impl EmbyQueryMap {
    #[must_use]
    pub(crate) fn from_raw(raw_query: Option<&str>) -> Self {
        let mut values = HashMap::new();
        let Some(raw) = raw_query else {
            return Self { values };
        };
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode_query_val(k.trim()).to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            let val = percent_decode_query_val(v);
            // Keep non-empty values when a client repeats a key with an empty duplicate.
            if !val.trim().is_empty() || !values.contains_key(&key) {
                values.insert(key, val);
            }
        }
        Self { values }
    }

    #[must_use]
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(&key.to_ascii_lowercase())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    }

    #[must_use]
    pub(crate) fn get_i64(&self, key: &str) -> Option<i64> {
        let raw = self.get(key)?;
        if let Ok(v) = raw.parse::<i64>() {
            return Some(v);
        }
        #[allow(clippy::cast_possible_truncation)]
        raw.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v as i64)
    }

    #[must_use]
    pub(crate) fn get_i32(&self, key: &str) -> Option<i32> {
        self.get_i64(key).and_then(|v| i32::try_from(v).ok())
    }

    #[must_use]
    pub(crate) fn get_u32(&self, key: &str) -> Option<u32> {
        self.get_i64(key)
            .filter(|&v| v > 0)
            .and_then(|v| u32::try_from(v).ok())
    }

    #[must_use]
    pub(crate) fn get_bool(&self, key: &str) -> Option<bool> {
        parse_emby_bool(self.get(key)?)
    }

    #[must_use]
    pub(crate) fn has_field(&self, field: &str) -> bool {
        self.get("fields").is_some_and(|raw| {
            raw.split([',', '|'])
                .map(str::trim)
                .any(|f| f.eq_ignore_ascii_case(field))
        })
    }
}

impl<S: Send + Sync> FromRequestParts<S> for EmbyQueryMap {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_raw(parts.uri.query()))
    }
}

#[must_use]
pub(crate) fn parse_emby_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

#[must_use]
pub(crate) fn percent_decode_query_val(input: &str) -> String {
    percent_encoding::percent_decode_str(&input.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

/// Client metadata parsed from `X-Emby-Authorization` / `Authorization` headers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct EmbyClientMeta {
    pub client: Option<String>,
    pub device: Option<String>,
    pub device_id: Option<String>,
    pub version: Option<String>,
    pub token: Option<String>,
}

/// Parses `MediaBrowser ...` / `Emby ...` / `Bearer ...` authorization headers, handling both
/// comma-separated and whitespace-separated `Key="Value"` or `Key=Value` pairs.
#[must_use]
pub(crate) fn parse_emby_auth_header(raw: &str) -> EmbyClientMeta {
    let mut meta = EmbyClientMeta::default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return meta;
    }

    if let Some(bearer) = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta.token = Some(bearer.to_owned());
        return meta;
    }

    // Skip optional scheme word (`MediaBrowser`, `Emby`, `Jellyfin`) before parameters.
    let mut rest = trimmed;
    if let Some((first, after)) = rest.split_once(char::is_whitespace)
        && !first.contains('=')
    {
        rest = after;
    }

    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',' | b';') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b',' | b';' | b' ' | b'\t') {
            i += 1;
        }
        let key = &rest[key_start..i];
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && !matches!(bytes[i], b',' | b';' | b' ' | b'\t') {
                i += 1;
            }
            continue;
        }
        i += 1; // skip '='
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let val = if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let sliced = &rest[val_start..i];
            if i < bytes.len() && bytes[i] == quote {
                i += 1;
            }
            sliced
        } else {
            let val_start = i;
            while i < bytes.len() && !matches!(bytes[i], b',' | b';' | b' ' | b'\t') {
                i += 1;
            }
            &rest[val_start..i]
        };
        let val = val.trim();
        if val.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "token" => meta.token = Some(val.to_owned()),
            "client" => meta.client = Some(val.to_owned()),
            "device" => meta.device = Some(val.to_owned()),
            "deviceid" => meta.device_id = Some(val.to_owned()),
            "version" => meta.version = Some(val.to_owned()),
            _ => {}
        }
    }
    meta
}

/// Extracts client metadata from `X-Emby-Authorization`, `Authorization`, or `User-Agent`.
#[must_use]
pub(crate) fn extract_client_meta(headers: &HeaderMap) -> EmbyClientMeta {
    let mut merged = EmbyClientMeta::default();
    for header_name in ["x-emby-authorization", "authorization"] {
        if let Some(raw) = headers.get(header_name).and_then(|v| v.to_str().ok()) {
            let parsed = parse_emby_auth_header(raw);
            if merged.client.is_none() {
                merged.client = parsed.client;
            }
            if merged.device.is_none() {
                merged.device = parsed.device;
            }
            if merged.device_id.is_none() {
                merged.device_id = parsed.device_id;
            }
            if merged.version.is_none() {
                merged.version = parsed.version;
            }
            if merged.token.is_none() {
                merged.token = parsed.token;
            }
        }
    }
    if merged.client.is_none() {
        merged.client = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|ua| ua.chars().take(64).collect());
    }
    merged
}

/// Builds the externally visible origin (`http://...` or `https://...`) respecting reverse-proxy
/// `X-Forwarded-Proto`, `Forwarded`, and `X-Forwarded-Host` headers.
#[must_use]
pub(crate) fn request_origin(headers: &HeaderMap, fallback_port: u16) -> String {
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http"))
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            headers
                .get(header::FORWARDED)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    v.split([';', ',']).find_map(|part| {
                        let (k, val) = part.trim().split_once('=')?;
                        k.eq_ignore_ascii_case("proto")
                            .then(|| val.trim().trim_matches('"').to_ascii_lowercase())
                            .filter(|s| s == "https" || s == "http")
                    })
                })
        })
        .unwrap_or_else(|| "http".to_owned());

    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    host.map_or_else(
        || format!("{scheme}://127.0.0.1:{fallback_port}"),
        |h| format!("{scheme}://{h}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn canonicalizes_emby_paths_without_breaking_spa_or_api() {
        let empty = HeaderMap::new();
        assert_eq!(
            canonical_emby_path("/emby/System/Info/Public", &empty, None).as_deref(),
            Some("/emby/system/info/public")
        );
        assert_eq!(
            canonical_emby_path("/Emby//Users/AuthenticateByName/", &empty, None).as_deref(),
            Some("/emby/users/authenticatebyname")
        );
        assert_eq!(
            canonical_emby_path("/jellyfin/Items/Counts", &empty, None).as_deref(),
            Some("/emby/items/counts")
        );
        assert_eq!(
            canonical_emby_path("/system/info/public", &empty, None).as_deref(),
            Some("/emby/system/info/public")
        );
        assert_eq!(
            canonical_emby_path("/users/authenticatebyname", &empty, None).as_deref(),
            Some("/emby/users/authenticatebyname")
        );
        assert_eq!(
            canonical_emby_path("/shows/abc123/seasons/", &empty, None).as_deref(),
            Some("/emby/shows/abc123/seasons")
        );
        assert_eq!(
            canonical_emby_path("/Users", &empty, None).as_deref(),
            Some("/emby/users")
        );
        assert_eq!(
            canonical_emby_path("/api/danmu/123/raw", &empty, None).as_deref(),
            Some("/emby/api/danmu/123/raw")
        );

        // SPA and Meridian API routes must never be rewritten.
        assert_eq!(canonical_emby_path("/", &empty, None), None);
        assert_eq!(canonical_emby_path("/users", &empty, None), None);
        assert_eq!(canonical_emby_path("/plugins", &empty, None), None);
        assert_eq!(canonical_emby_path("/cinema", &empty, None), None);
        assert_eq!(canonical_emby_path("/libraries", &empty, None), None);
        assert_eq!(
            canonical_emby_path("/api/v1/system/health", &empty, None),
            None
        );
        assert_eq!(canonical_emby_path("/api/v2/match", &empty, None), None);

        // Bare `/users` WITH an Emby token header routes to Emby.
        let mut with_token = HeaderMap::new();
        with_token.insert("x-emby-token", HeaderValue::from_static("tok"));
        assert_eq!(
            canonical_emby_path("/users", &with_token, None).as_deref(),
            Some("/emby/users")
        );
    }

    #[test]
    fn canonicalizes_facet_and_thumbnail_set_paths() {
        let empty = HeaderMap::new();
        for (raw, want) in [
            ("/emby/Tags", "/emby/tags"),
            ("/Tags", "/emby/tags"),
            ("/EMBY/years/", "/emby/years"),
            ("/Years", "/emby/years"),
            ("/emby/OfficialRatings", "/emby/officialratings"),
            ("/officialRatings", "/emby/officialratings"),
            (
                "/emby/Items/0a1b/ThumbnailSet",
                "/emby/items/0a1b/thumbnailset",
            ),
            ("/Items/0a1b/thumbnailset", "/emby/items/0a1b/thumbnailset"),
        ] {
            assert_eq!(
                canonical_emby_path(raw, &empty, None).as_deref(),
                Some(want),
                "{raw}"
            );
        }
    }

    #[test]
    fn query_map_handles_case_empty_and_float_numbers() {
        let q = EmbyQueryMap::from_raw(Some(
            "ParentId=abc&seasonId=s1&Season=&Limit=50&maxWidth=400.0&Fields=Overview%2CMediaSources&Recursive=TRUE",
        ));
        assert_eq!(q.get("parentid"), Some("abc"));
        assert_eq!(q.get("seasonId"), Some("s1"));
        assert_eq!(q.get_i32("season"), None);
        assert_eq!(q.get_i64("limit"), Some(50));
        assert_eq!(q.get_u32("maxwidth"), Some(400));
        assert_eq!(q.get_bool("recursive"), Some(true));
        assert!(q.has_field("MediaSources"));
        assert!(q.has_field("overview"));
        assert!(!q.has_field("People"));
    }

    #[test]
    fn parses_comma_and_space_separated_auth_headers() {
        let m1 = parse_emby_auth_header(
            r#"MediaBrowser Client="AfuseKt" Device="Pixel" DeviceId="dev-1" Version="2.0" Token="tok-space""#,
        );
        assert_eq!(m1.client.as_deref(), Some("AfuseKt"));
        assert_eq!(m1.device.as_deref(), Some("Pixel"));
        assert_eq!(m1.device_id.as_deref(), Some("dev-1"));
        assert_eq!(m1.version.as_deref(), Some("2.0"));
        assert_eq!(m1.token.as_deref(), Some("tok-space"));

        let m2 = parse_emby_auth_header(
            r#"Emby Token="tok-comma", Client="Filmly", Device="iPhone", DeviceId="d2""#,
        );
        assert_eq!(m2.token.as_deref(), Some("tok-comma"));
        assert_eq!(m2.client.as_deref(), Some("Filmly"));

        let m3 = parse_emby_auth_header("Bearer tok-bearer");
        assert_eq!(m3.token.as_deref(), Some("tok-bearer"));
    }

    #[test]
    fn request_origin_respects_forwarded_proto_and_host() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("internal:8080"));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        h.insert(
            "x-forwarded-host",
            HeaderValue::from_static("media.example.com"),
        );
        assert_eq!(request_origin(&h, 8080), "https://media.example.com");
    }

    #[tokio::test]
    async fn pre_routing_normalizer_routes_case_insensitive_emby_and_preserves_spa() {
        use axum::Router;
        use axum::routing::get;
        use tower::ServiceExt;

        let inner = Router::new()
            .route("/emby/system/ping", get(|| async { "Emby Server" }))
            .route("/emby/users/public", get(|| async { "[]" }))
            .route("/emby/users", get(|| async { "emby-users" }))
            .fallback(|| async { "spa-fallback" });

        let app = Router::new().fallback_service(
            tower::ServiceBuilder::new()
                .layer(axum::middleware::from_fn(emby_normalize_and_trace))
                .service(inner),
        );

        for (uri, expected) in [
            ("/emby/System/Ping", "Emby Server"),
            ("/Emby//system/ping/", "Emby Server"),
            ("/jellyfin/System/Ping", "Emby Server"),
            ("/System/Ping", "Emby Server"),
            ("/system/ping", "Emby Server"),
            ("/users/public", "[]"),
            ("/Users/Public/", "[]"),
            ("/Users", "emby-users"),
            ("/users", "spa-fallback"),
            ("/cinema", "spa-fallback"),
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
            assert_eq!(body, expected, "unexpected response for {uri}");
        }

        // Verify sanitized Emby trace recording (including 404 error preview & api_key redaction).
        let err_resp = app
            .oneshot(
                Request::builder()
                    .uri("/emby/Shows/diag-test-id/UnknownSub?SeasonId=s1&api_key=super_secret_key")
                    .header(
                        "x-emby-authorization",
                        r#"MediaBrowser Client="FilmlyTV", Device="AppleTV""#,
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let _ = axum::body::to_bytes(err_resp.into_body(), 1024)
            .await
            .unwrap();

        let (traces, _) = crate::diag_logs::query_emby_traces(&crate::diag_logs::DiagLogFilter {
            limit: 50,
            path: Some("diag-test-id".to_owned()),
            ..Default::default()
        });
        let trace = traces.last().expect("recorded emby trace");
        assert_eq!(trace.raw_path, "/emby/Shows/diag-test-id/UnknownSub");
        assert_eq!(
            trace.normalized_path.as_deref(),
            Some("/emby/shows/diag-test-id/unknownsub")
        );
        assert!(trace.query.contains("SeasonId=s1"));
        assert!(trace.query.contains("api_key=[REDACTED]"));
        assert!(!trace.query.contains("super_secret_key"));
        assert_eq!(trace.client.as_deref(), Some("FilmlyTV"));
        assert_eq!(trace.device.as_deref(), Some("AppleTV"));
    }

    #[tokio::test]
    async fn problem_json_error_preview_is_recorded_in_emby_trace() {
        use axum::Router;
        use axum::routing::get;
        use tower::ServiceExt;

        let inner = Router::new().route(
            "/emby/items/problem-404/images/primary",
            get(|| async {
                (
                    axum::http::StatusCode::NOT_FOUND,
                    [(header::CONTENT_TYPE, "application/problem+json")],
                    r#"{"code":"NOT_FOUND","detail":"未找到缓存图片资源"}"#,
                )
            }),
        );
        let app = Router::new().fallback_service(
            tower::ServiceBuilder::new()
                .layer(axum::middleware::from_fn(emby_normalize_and_trace))
                .service(inner),
        );

        let problem_resp = app
            .oneshot(
                Request::builder()
                    .uri("/emby/Items/problem-404/Images/Primary")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let _ = axum::body::to_bytes(problem_resp.into_body(), 1024)
            .await
            .unwrap();
        let (problem_traces, _) =
            crate::diag_logs::query_emby_traces(&crate::diag_logs::DiagLogFilter {
                limit: 10,
                path: Some("problem-404".to_owned()),
                ..Default::default()
            });
        let problem_trace = problem_traces.last().expect("recorded problem+json trace");
        assert_eq!(problem_trace.status, 404);
        assert!(
            problem_trace
                .error_preview
                .as_deref()
                .is_some_and(|p| p.contains("未找到缓存图片资源"))
        );
    }

    #[tokio::test]
    async fn playback_summary_and_range_are_recorded_in_emby_trace() {
        use axum::Router;
        use axum::routing::get;
        use tower::ServiceExt;

        let inner = Router::new().route(
            "/emby/videos/trace-seek/stream.mkv",
            get(|| async {
                (
                    axum::http::StatusCode::NO_CONTENT,
                    axum::Extension(PlaybackTrace("pos=00:01:00 event=TimeUpdate".to_owned())),
                )
            }),
        );
        let app = Router::new().fallback_service(
            tower::ServiceBuilder::new()
                .layer(axum::middleware::from_fn(emby_normalize_and_trace))
                .service(inner),
        );
        let _ = app
            .oneshot(
                Request::builder()
                    .uri("/emby/Videos/trace-seek/stream.mkv")
                    .header(header::RANGE, "bytes=1048576-")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let (traces, _) = crate::diag_logs::query_emby_traces(&crate::diag_logs::DiagLogFilter {
            limit: 10,
            path: Some("trace-seek".to_owned()),
            ..Default::default()
        });
        let trace = traces.last().expect("recorded trace");
        assert_eq!(trace.range.as_deref(), Some("bytes=1048576-"));
        assert_eq!(
            trace.playback.as_deref(),
            Some("pos=00:01:00 event=TimeUpdate")
        );
    }
}
