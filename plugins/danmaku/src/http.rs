//! GET requests through the host, with the decoding the feeds need (deflate, gzip).

use std::fmt::Write as _;

use serde::de::DeserializeOwned;

use crate::err;
use crate::meridian::plugin::host_http::{self, HttpRequest};
use crate::meridian::plugin::types::PluginError;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
(KHTML, like Gecko) Chrome/131.0 Safari/537.36";
const TIMEOUT_MS: u32 = 12_000;
/// Decompressed size cap; the host already caps what goes over the wire.
const MAX_INFLATED: usize = 48 << 20;

pub struct Response {
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// `name=value` of every `Set-Cookie` header.
    pub fn cookies(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .filter_map(|(_, v)| v.split(';').next().map(|c| c.trim().to_owned()))
            .filter(|c| c.contains('='))
            .collect()
    }
}

/// `application/x-www-form-urlencoded` style query encoding.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn with_query(url: &str, params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return url.to_owned();
    }
    let query: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect();
    format!("{url}?{}", query.join("&"))
}

/// GETs `url`; a non-2xx answer is an error.
pub fn get(
    url: &str,
    params: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> Result<Response, PluginError> {
    let mut all = vec![
        ("User-Agent".to_owned(), USER_AGENT.to_owned()),
        (
            "Accept".to_owned(),
            "application/json,text/xml,*/*".to_owned(),
        ),
    ];
    for (k, v) in headers {
        all.push(((*k).to_owned(), (*v).to_owned()));
    }
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: with_query(url, params),
        headers: all,
        body: None,
        timeout_ms: Some(TIMEOUT_MS),
    };
    // Some feeds drop a TLS handshake now and then; one more try usually gets through.
    let resp = match host_http::send(&req) {
        Err(e) if e.retryable && e.code == "HTTP_FAILED" => host_http::send(&req)?,
        other => other?,
    };
    if !(200..300).contains(&resp.status) {
        return Err(err(
            if resp.status == 429 {
                "BUSY"
            } else {
                "HTTP_STATUS"
            },
            format!("弹幕来源返回 HTTP {}", resp.status),
            resp.status == 429 || resp.status >= 500,
        ));
    }
    let encoding = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let body = match encoding.as_str() {
        "deflate" => inflate(&resp.body)?,
        "gzip" => gunzip(&resp.body)?,
        _ => resp.body,
    };
    Ok(Response {
        headers: resp.headers,
        body,
    })
}

/// GETs and decodes JSON.
pub fn json<T: DeserializeOwned>(
    url: &str,
    params: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> Result<T, PluginError> {
    let resp = get(url, params, headers)?;
    serde_json::from_slice(&resp.body)
        .map_err(|_| err("BAD_RESPONSE", "弹幕来源返回的数据无法解析", false))
}

/// zlib or raw deflate data.
pub fn inflate(data: &[u8]) -> Result<Vec<u8>, PluginError> {
    use miniz_oxide::inflate::{decompress_to_vec_with_limit, decompress_to_vec_zlib_with_limit};
    decompress_to_vec_zlib_with_limit(data, MAX_INFLATED)
        .or_else(|_| decompress_to_vec_with_limit(data, MAX_INFLATED))
        .map_err(|_| err("BAD_RESPONSE", "弹幕数据解压失败", false))
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, PluginError> {
    let bad = || err("BAD_RESPONSE", "弹幕数据解压失败", false);
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err(bad());
    }
    let flags = data[3];
    let mut at = 10;
    if flags & 4 != 0 {
        let extra = usize::from(*data.get(at).ok_or_else(bad)?)
            | usize::from(*data.get(at + 1).ok_or_else(bad)?) << 8;
        at += 2 + extra;
    }
    for bit in [8_u8, 16] {
        if flags & bit != 0 {
            at += data
                .get(at..)
                .ok_or_else(bad)?
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(bad)?
                + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    miniz_oxide::inflate::decompress_to_vec_with_limit(
        data.get(at..).ok_or_else(bad)?,
        MAX_INFLATED,
    )
    .map_err(|_| bad())
}
