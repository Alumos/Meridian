//! Official "qBittorrent" plugin: hands magnet links to a qBittorrent WebUI and reports progress.

wit_bindgen::generate!({
    world: "downloader-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

use exports::meridian::plugin::downloader::Guest as Downloader;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_http::{self, HttpRequest, HttpResponse};
use meridian::plugin::host_kv;
use meridian::plugin::host_secrets::get_secret;
use meridian::plugin::types::PluginError;
use serde_json::{Value, json};

struct Qbit;

const SID_KEY: &str = "sid";
const BOUNDARY: &str = "----MeridianFormBoundary7d9f2a";

fn err(code: &str, message: impl Into<String>, retryable: bool) -> PluginError {
    PluginError {
        code: code.to_owned(),
        message: message.into(),
        retryable,
    }
}

fn config() -> Value {
    serde_json::from_str(&get_config()).unwrap_or(Value::Null)
}

fn config_str(cfg: &Value, key: &str) -> Option<String> {
    cfg.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn base_url(cfg: &Value) -> Result<String, PluginError> {
    config_str(cfg, "base_url")
        .map(|u| u.trim_end_matches('/').to_owned())
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写 qBittorrent 地址", false))
}

fn send(
    method: &str,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
) -> Result<HttpResponse, PluginError> {
    host_http::send(&HttpRequest {
        method: method.to_owned(),
        url,
        headers,
        body,
        timeout_ms: Some(10_000),
    })
}

fn stored_sid() -> Option<String> {
    host_kv::get(SID_KEY)
        .ok()
        .flatten()
        .and_then(|v| String::from_utf8(v).ok())
}

/// Logs in and stores the session cookie. Without a username the WebUI is assumed to
/// trust Meridian (qBittorrent's "bypass authentication" whitelist).
fn login(cfg: &Value) -> Result<Option<String>, PluginError> {
    let Some(user) = config_str(cfg, "username") else {
        return Ok(None);
    };
    let base = base_url(cfg)?;
    let pass = get_secret("password")?.unwrap_or_default();
    let resp = send(
        "POST",
        format!("{base}/api/v2/auth/login"),
        vec![
            (
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            ),
            ("referer".to_owned(), base.clone()),
            ("origin".to_owned(), base.clone()),
        ],
        Some(format!("username={}&password={}", encode(&user), encode(&pass)).into_bytes()),
    )?;
    if resp.status == 403 {
        return Err(err(
            "AUTH_BLOCKED",
            "登录失败次数过多，qBittorrent 暂时封禁了这个地址",
            true,
        ));
    }
    let text = String::from_utf8_lossy(&resp.body);
    if resp.status != 200 || !text.trim().eq_ignore_ascii_case("Ok.") {
        return Err(err("AUTH_FAILED", "用户名或密码不正确", false));
    }
    let sid = resp
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| {
            let pair = v.split(';').next()?.trim();
            pair.contains('=').then(|| pair.to_owned())
        })
        .ok_or_else(|| err("AUTH_FAILED", "qBittorrent 没有返回登录凭证", false))?;
    let _ = host_kv::set(SID_KEY, sid.as_bytes());
    Ok(Some(sid))
}

/// Calls the WebUI API, logging in again once when the stored session has expired.
fn api(
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<HttpResponse, PluginError> {
    let cfg = config();
    let base = base_url(&cfg)?;
    let mut sid = stored_sid();
    for attempt in 0..2 {
        if sid.is_none() && config_str(&cfg, "username").is_some() {
            sid = login(&cfg)?;
        }
        let mut headers = vec![("referer".to_owned(), base.clone())];
        if let Some(ct) = content_type {
            headers.push(("content-type".to_owned(), ct.to_owned()));
        }
        if let Some(cookie) = &sid {
            headers.push(("cookie".to_owned(), cookie.clone()));
        }
        let resp = send(method, format!("{base}{path}"), headers, body.clone())?;
        if resp.status == 403 && attempt == 0 && config_str(&cfg, "username").is_some() {
            let _ = host_kv::delete(SID_KEY);
            sid = None;
            continue;
        }
        return match resp.status {
            200..=299 => Ok(resp),
            403 => Err(err("AUTH_FAILED", "qBittorrent 拒绝访问，请检查用户名和密码", false)),
            s => Err(err(
                "UPSTREAM_ERROR",
                format!("qBittorrent 返回 {s}"),
                s >= 500,
            )),
        };
    }
    Err(err("AUTH_FAILED", "qBittorrent 拒绝访问", false))
}

fn base32_to_hex(s: &str) -> Option<String> {
    let mut bits: u64 = 0;
    let mut nbits = 0;
    let mut out = String::new();
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u64::from(v);
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            out.push_str(&format!("{:02x}", (bits >> nbits) & 0xff));
        }
    }
    Some(out)
}

/// Lower-case hex info hash of a magnet link.
fn magnet_hash(magnet: &str) -> Option<String> {
    let query = magnet.strip_prefix("magnet:?")?;
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if !k.eq_ignore_ascii_case("xt") {
            return None;
        }
        let lower = v.to_ascii_lowercase();
        let hash = lower.strip_prefix("urn:btih:")?;
        match hash.len() {
            40 if hash.bytes().all(|b| b.is_ascii_hexdigit()) => Some(hash.to_owned()),
            32 => base32_to_hex(hash),
            _ => None,
        }
    })
}

fn multipart(fields: &[(&str, String)]) -> Vec<u8> {
    let mut body = String::new();
    for (name, value) in fields {
        body.push_str(&format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str(&format!("--{BOUNDARY}--\r\n"));
    body.into_bytes()
}

fn submit(url: &str, save_subpath: &str, tag: &str) -> Result<String, PluginError> {
    let url = url.trim();
    let hash = magnet_hash(url).ok_or_else(|| err("BAD_INPUT", "只支持磁力链接", false))?;
    let cfg = config();
    let mut fields = vec![("urls", url.to_owned())];
    let base_path = config_str(&cfg, "save_path");
    let sub = save_subpath.trim().trim_matches('/');
    match (base_path, sub.is_empty()) {
        (Some(p), true) => fields.push(("savepath", p)),
        (Some(p), false) => fields.push(("savepath", format!("{}/{sub}", p.trim_end_matches('/')))),
        (None, _) => {}
    }
    if let Some(cat) = config_str(&cfg, "category") {
        fields.push(("category", cat));
    }
    if !tag.trim().is_empty() {
        fields.push(("tags", tag.trim().to_owned()));
    }
    let resp = api(
        "POST",
        "/api/v2/torrents/add",
        Some(&format!("multipart/form-data; boundary={BOUNDARY}")),
        Some(multipart(&fields)),
    )?;
    let text = String::from_utf8_lossy(&resp.body);
    if text.trim().eq_ignore_ascii_case("Fails.") {
        return Err(err("REJECTED", "qBittorrent 没有接受这个磁力链接", false));
    }
    Ok(hash)
}

fn status(task_id: &str) -> Result<String, PluginError> {
    let hash = task_id.trim().to_ascii_lowercase();
    let resp = api("GET", &format!("/api/v2/torrents/info?hashes={}", encode(&hash)), None, None)?;
    let list: Value = serde_json::from_slice(&resp.body)
        .map_err(|_| err("BAD_RESPONSE", "qBittorrent 返回了无法识别的内容", false))?;
    let Some(t) = list.as_array().and_then(|a| a.first()) else {
        return Ok(json!({ "state": "missing" }).to_string());
    };
    let progress = t.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
    let raw = t.get("state").and_then(Value::as_str).unwrap_or_default();
    let state = match raw {
        "error" | "missingFiles" => "failed",
        _ if progress >= 1.0 => "done",
        "metaDL" | "queuedDL" | "pausedDL" | "stoppedDL" | "checkingResumeData" => "waiting",
        _ => "downloading",
    };
    Ok(json!({
        "state": state,
        "progress": (progress * 100.0).clamp(0.0, 100.0),
        "name": t.get("name"),
        "path": t.get("content_path"),
        "save_path": t.get("save_path"),
        "size": t.get("size"),
    })
    .to_string())
}

impl Downloader for Qbit {
    fn submit_task(url_or_magnet: String, save_subpath: String, tag: String) -> Result<String, PluginError> {
        submit(&url_or_magnet, &save_subpath, &tag)
    }

    fn query_status(task_id: String) -> Result<String, PluginError> {
        status(&task_id)
    }
}

impl UiActions for Qbit {
    fn handle_action(action_id: String, _payload_json: String) -> Result<String, PluginError> {
        match action_id.as_str() {
            "test" => {
                let _ = host_kv::delete(SID_KEY);
                let resp = api("GET", "/api/v2/app/version", None, None)?;
                let version = String::from_utf8_lossy(&resp.body).trim().to_owned();
                Ok(format!("连接正常，qBittorrent {version}"))
            }
            other => Err(err("UNKNOWN_ACTION", format!("不支持的操作：{other}"), false)),
        }
    }
}

export!(Qbit);
