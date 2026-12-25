//! Conditionally embedded static React SPA fallback (`rust-embed`).

use axum::body::Body;
#[cfg(meridian_embed_ui)]
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
#[cfg(meridian_embed_ui)]
use std::borrow::Cow;

#[cfg(meridian_embed_ui)]
#[derive(rust_embed::RustEmbed)]
#[folder = "../../frontend/dist"]
struct FrontendAssets;

/// Serves prebuilt frontend assets when embedded at compile time, falling back to `index.html`
/// for client-side `TanStack` Router paths.
pub async fn serve_spa(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") || path == "api" {
        return (StatusCode::NOT_FOUND, "Unknown API endpoint").into_response();
    }
    // Emby-protocol paths (`/emby/...` or PascalCase roots like `/Items/...`) must never get the SPA
    // shell: clients would try to parse HTML as JSON. SPA routes are always lowercase.
    if path.starts_with("emby/")
        || path == "emby"
        || path.starts_with(|c: char| c.is_ascii_uppercase())
    {
        let query_keys: Vec<&str> = uri
            .query()
            .map(|q| {
                q.split('&')
                    .filter_map(|p| {
                        p.split_once('=')
                            .map(|(k, _)| k)
                            .or((!p.is_empty()).then_some(p))
                    })
                    .collect()
            })
            .unwrap_or_default();
        tracing::warn!(%method, path = uri.path(), ?query_keys, "unmatched Emby endpoint");
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"Unknown Emby endpoint"}"#,
        )
            .into_response();
    }

    serve_asset_or_index(path, &headers)
}

#[cfg(meridian_embed_ui)]
fn serve_asset_or_index(path: &str, headers: &HeaderMap) -> Response {
    let candidate = if path.is_empty() { "index.html" } else { path };
    // Never expose precompressed sidecar files directly; clients must negotiate via Accept-Encoding.
    if std::path::Path::new(candidate)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("br") || ext.eq_ignore_ascii_case("gz"))
    {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    if let Some(asset) = FrontendAssets::get(candidate) {
        return serve_negotiated_asset(candidate, asset, guess_mime_type(candidate), headers);
    }

    // Only fall back to index.html for SPA navigation routes without file extensions.
    if !candidate.contains('.')
        && let Some(index) = FrontendAssets::get("index.html")
    {
        return serve_negotiated_asset("index.html", index, "text/html; charset=utf-8", headers);
    }

    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

#[cfg(meridian_embed_ui)]
fn serve_negotiated_asset(
    path: &str,
    raw_asset: rust_embed::EmbeddedFile,
    mime: &str,
    headers: &HeaderMap,
) -> Response {
    let br_asset = FrontendAssets::get(&format!("{path}.br"));
    let gz_asset = FrontendAssets::get(&format!("{path}.gz"));
    let has_precompressed = br_asset.is_some() || gz_asset.is_some();

    let (asset, encoding) = if accepts_encoding(headers, "br")
        && let Some(br) = br_asset
    {
        (br, Some("br"))
    } else if accepts_encoding(headers, "gzip")
        && let Some(gz) = gz_asset
    {
        (gz, Some("gzip"))
    } else {
        (raw_asset, None)
    };

    build_asset_response(path, asset, mime, encoding, has_precompressed, headers)
}

#[cfg(any(meridian_embed_ui, test))]
fn accepts_encoding(headers: &HeaderMap, target: &str) -> bool {
    let mut matched: Option<f32> = None;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';');
            let Some(coding) = parts.next().map(str::trim) else {
                continue;
            };
            if !coding.eq_ignore_ascii_case(target) {
                continue;
            }
            let mut quality = 1.0_f32;
            for param in parts {
                let Some((key, val)) = param.split_once('=') else {
                    continue;
                };
                if key.trim().eq_ignore_ascii_case("q") {
                    quality = val.trim().parse::<f32>().ok().unwrap_or(0.0);
                }
            }
            matched = Some(quality);
        }
    }
    matched.is_some_and(|q| q > 0.0)
}

#[cfg(meridian_embed_ui)]
fn guess_mime_type(path: &str) -> &'static str {
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        _ => "application/octet-stream",
    }
}

#[cfg(meridian_embed_ui)]
fn build_asset_response(
    path: &str,
    asset: rust_embed::EmbeddedFile,
    mime: &str,
    encoding: Option<&'static str>,
    has_precompressed: bool,
    headers: &HeaderMap,
) -> Response {
    let cache_control = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    let etag = format!("\"{}\"", hex::encode(asset.metadata.sha256_hash()));
    let mut builder = Response::builder()
        .header(header::ETAG, &etag)
        .header(header::CACHE_CONTROL, cache_control);
    if has_precompressed {
        builder = builder.header(header::VARY, "Accept-Encoding");
    }
    let response = if matches_if_none_match(headers, &etag) {
        builder.status(StatusCode::NOT_MODIFIED).body(Body::empty())
    } else {
        if let Some(enc) = encoding {
            builder = builder.header(header::CONTENT_ENCODING, enc);
        }
        let bytes = match asset.data {
            Cow::Borrowed(bytes) => Bytes::from_static(bytes),
            Cow::Owned(bytes) => Bytes::from(bytes),
        };
        builder
            .header(header::CONTENT_TYPE, mime)
            .body(Body::from(bytes))
    };
    response.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(not(meridian_embed_ui))]
fn serve_asset_or_index(_path: &str, _headers: &HeaderMap) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(
            "Meridian backend is running (:8080). Run `pnpm build` in frontend/ or use Vite dev server (:5173).",
        ))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Weak comparison for GET/HEAD. Call only after selecting an existing representation.
pub(crate) fn matches_if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let expected = etag.strip_prefix("W/").unwrap_or(etag).as_bytes();
    headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        let mut quoted = false;
        value.to_str().is_ok_and(|value| {
            value
                .split(|ch| {
                    if ch == '"' {
                        quoted = !quoted;
                    }
                    ch == ',' && !quoted
                })
                .any(|part| {
                    let part = part.trim();
                    part == "*" || part.strip_prefix("W/").unwrap_or(part).as_bytes() == expected
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_validators_and_quoted_comma() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_NONE_MATCH,
            r#""not,*,same", W/"abc""#.parse().unwrap(),
        );
        assert!(matches_if_none_match(&headers, r#""abc""#));
        assert!(!matches_if_none_match(&headers, r#""missing""#));
        headers.insert(header::IF_NONE_MATCH, "*".parse().unwrap());
        assert!(matches_if_none_match(&headers, r#""abc""#));
    }

    #[test]
    fn parses_accept_encoding_with_quality_values() {
        let mut headers = HeaderMap::new();
        assert!(!accepts_encoding(&headers, "br"));
        assert!(!accepts_encoding(&headers, "gzip"));

        headers.insert(
            header::ACCEPT_ENCODING,
            "gzip, deflate, br".parse().unwrap(),
        );
        assert!(accepts_encoding(&headers, "br"));
        assert!(accepts_encoding(&headers, "gzip"));

        headers.insert(
            header::ACCEPT_ENCODING,
            "BR;q=0, GZip;Q=0.8".parse().unwrap(),
        );
        assert!(!accepts_encoding(&headers, "br"));
        assert!(accepts_encoding(&headers, "gzip"));

        headers.insert(header::ACCEPT_ENCODING, "gzip;q=0.0".parse().unwrap());
        assert!(!accepts_encoding(&headers, "gzip"));
    }

    #[cfg(meridian_embed_ui)]
    #[tokio::test]
    async fn negotiates_precompressed_assets_and_blocks_direct_sidecars() {
        let js_asset = FrontendAssets::iter()
            .find(|name| name.starts_with("assets/") && name.ends_with(".js"))
            .map(Cow::into_owned)
            .expect("embedded JS asset");
        let uri: Uri = format!("/{js_asset}").parse().unwrap();

        // Direct sidecar requests are rejected with 404.
        for ext in [".br", ".gz"] {
            let sidecar_uri: Uri = format!("/{js_asset}{ext}").parse().unwrap();
            assert_eq!(
                serve_spa(Method::GET, sidecar_uri, HeaderMap::new())
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }

        let raw_resp = serve_spa(Method::GET, uri.clone(), HeaderMap::new()).await;
        assert_eq!(raw_resp.status(), StatusCode::OK);
        assert!(raw_resp.headers().get(header::CONTENT_ENCODING).is_none());
        let raw_etag = raw_resp.headers()[header::ETAG].clone();
        let raw_len = axum::body::to_bytes(raw_resp.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap()
            .len();

        let mut br_headers = HeaderMap::new();
        br_headers.insert(
            header::ACCEPT_ENCODING,
            "gzip, deflate, br".parse().unwrap(),
        );
        let br_resp = serve_spa(Method::GET, uri.clone(), br_headers.clone()).await;
        assert_eq!(br_resp.status(), StatusCode::OK);
        assert_eq!(br_resp.headers()[header::CONTENT_ENCODING], "br");
        assert_eq!(br_resp.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(
            br_resp.headers()[header::CONTENT_TYPE],
            "application/javascript; charset=utf-8"
        );
        let br_etag = br_resp.headers()[header::ETAG].clone();
        assert_ne!(br_etag, raw_etag);
        let br_len = axum::body::to_bytes(br_resp.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap()
            .len();
        assert!(br_len < raw_len);

        let mut gz_headers = HeaderMap::new();
        gz_headers.insert(header::ACCEPT_ENCODING, "gzip, br;q=0".parse().unwrap());
        let gz_resp = serve_spa(Method::GET, uri.clone(), gz_headers).await;
        assert_eq!(gz_resp.status(), StatusCode::OK);
        assert_eq!(gz_resp.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(gz_resp.headers()[header::VARY], "Accept-Encoding");
        let gz_etag = gz_resp.headers()[header::ETAG].clone();
        assert_ne!(gz_etag, br_etag);
        assert_ne!(gz_etag, raw_etag);

        br_headers.insert(header::IF_NONE_MATCH, br_etag.clone());
        let not_modified = serve_spa(Method::GET, uri, br_headers).await;
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(not_modified.headers()[header::ETAG], br_etag);
        assert_eq!(not_modified.headers()[header::VARY], "Accept-Encoding");
    }

    #[cfg(meridian_embed_ui)]
    #[tokio::test]
    async fn spa_asset_validation_and_404() {
        let response = serve_spa(Method::GET, Uri::from_static("/"), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let etag = response.headers()[header::ETAG].clone();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, etag.clone());
        let fallback = serve_spa(Method::GET, Uri::from_static("/cinema"), headers.clone()).await;
        assert_eq!(fallback.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(fallback.headers()[header::ETAG], etag);
        assert_eq!(fallback.headers()[header::CACHE_CONTROL], "no-cache");
        assert_eq!(
            serve_spa(
                Method::GET,
                Uri::from_static("/missing.css"),
                headers.clone()
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            serve_spa(Method::GET, Uri::from_static("/api/missing"), headers)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}
