//! Official "RE0" plugin: finds 115 shares and magnets of a title on RE0 (re0.me) by TMDb ID,
//! and unlocks the chosen one with the connected RE0 account.
//!
//! RE0 OpenAPI wants the app secret (`X-API-Key`) plus a user token obtained through OAuth.
//! `authorize` returns the RE0 authorization page; after approving, the admin pastes the
//! address the browser lands on and `connect` trades its code for tokens, which stay in the
//! vault and are refreshed whenever RE0 asks for it. Releases carry no link: `resolve`
//! unlocks them. The scheduled task is the daily check-in, and a ledger keeps what check-ins
//! and unlocks did to the balance.

wit_bindgen::generate!({
    world: "search-task-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

mod ledger;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use exports::meridian::plugin::search::Guest as Search;
use exports::meridian::plugin::task::Guest as Task;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_http::{self, HttpRequest};
use meridian::plugin::host_kv;
use meridian::plugin::host_secrets::{get_secret, set_secret};
use meridian::plugin::types::{MediaKind, PluginError, SearchCandidate, SearchQuery};
use serde_json::{Value, json};

use ledger::{Account, Ledger};

struct Re0;

const DEFAULT_BASE: &str = "https://re0.me";
const SCOPES: &str = "meta query unlock";
const LEDGER_KEY: &str = "points";
const POINTS_PAGE: &str = "https://re0.me/manager/points-logs";
const TIMEOUT_MS: u32 = 15_000;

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

fn secret(name: &str) -> Result<Option<String>, PluginError> {
    Ok(get_secret(name)?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()))
}

fn base(cfg: &Value) -> String {
    config_str(cfg, "api_base")
        .unwrap_or_else(|| DEFAULT_BASE.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn app_secret() -> Result<String, PluginError> {
    secret("app_secret")?.ok_or_else(|| err("NOT_CONFIGURED", "请先填写 RE0 应用 Secret", false))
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

fn decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 128 unpredictable bits: std seeds `RandomState` from WASI random, fresh for every call.
fn random_hex() -> String {
    (0..2u64)
        .map(|i| {
            let mut h = RandomState::new().build_hasher();
            h.write_u64(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Reply {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status) && self.body.get("success") != Some(&Value::Bool(false))
    }

    fn code(&self) -> &str {
        self.body
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

fn send(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<Reply, PluginError> {
    let mut headers = vec![
        ("accept".to_owned(), "application/json".to_owned()),
        ("x-api-key".to_owned(), app_secret()?),
    ];
    if let Some(t) = token {
        headers.push(("authorization".to_owned(), format!("Bearer {t}")));
    }
    if body.is_some() {
        headers.push(("content-type".to_owned(), "application/json".to_owned()));
    }
    let resp = host_http::send(&HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body: body.map(|b| b.to_string().into_bytes()),
        timeout_ms: Some(TIMEOUT_MS),
    })?;
    Ok(Reply {
        status: resp.status,
        headers: resp.headers,
        body: serde_json::from_slice(&resp.body).unwrap_or(Value::Null),
    })
}

/// A readable error for a failed RE0 reply.
fn failure(r: &Reply) -> PluginError {
    let code = r.code();
    let said = ["description", "message"]
        .iter()
        .find_map(|k| r.body.get(*k).and_then(Value::as_str))
        .map(str::to_owned);
    match r.status {
        429 => {
            let wait = r
                .body
                .get("retry_after_seconds")
                .and_then(Value::as_u64)
                .or_else(|| {
                    r.headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                        .and_then(|(_, v)| v.trim().parse().ok())
                });
            let who = match r.body.get("limit_scope").and_then(Value::as_str) {
                Some("user") => "当前账号",
                Some("app") => "当前应用",
                Some("global") => "RE0 全站",
                _ => "RE0",
            };
            let msg = match wait {
                Some(s) => format!("{who}请求太频繁，请 {s} 秒后再试"),
                None => format!("{who}请求太频繁，请稍后再试"),
            };
            err("RATE_LIMITED", msg, true)
        }
        402 => err("INSUFFICIENT_POINTS", "RE0 积分不足", false),
        401 if matches!(
            code,
            "OPENAPI_REAUTH_REQUIRED"
                | "INVALID_OPENAPI_USER_TOKEN"
                | "OPENAPI_USER_REQUIRED"
                | "OPENAPI_REFRESH_REQUIRED"
        ) =>
        {
            err("REAUTH_REQUIRED", "RE0 授权已失效，请重新连接", false)
        }
        401 => err(
            if code.is_empty() {
                "UNAUTHORIZED"
            } else {
                code
            },
            said.unwrap_or_else(|| "RE0 应用 Secret 无效或应用未启用".to_owned()),
            false,
        ),
        s if s >= 500 => err("UPSTREAM", format!("RE0 暂时不可用（{s}）"), true),
        s => err(
            if code.is_empty() {
                "BAD_RESPONSE"
            } else {
                code
            },
            said.unwrap_or_else(|| format!("RE0 返回 {s}")),
            false,
        ),
    }
}

fn store_tokens(data: &Value) -> Result<String, PluginError> {
    let access = data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("BAD_RESPONSE", "RE0 没有返回访问令牌", false))?
        .to_owned();
    set_secret("access_token", Some(&access))?;
    if let Some(refresh) = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        set_secret("refresh_token", Some(refresh))?;
    }
    Ok(access)
}

fn refresh(base: &str) -> Result<String, PluginError> {
    let token = secret("refresh_token")?
        .ok_or_else(|| err("REAUTH_REQUIRED", "RE0 授权已失效，请重新连接", false))?;
    let r = send(
        "POST",
        &format!("{base}/api/public/openapi/oauth/refresh"),
        None,
        Some(&json!({ "refresh_token": token })),
    )?;
    if !r.ok() {
        return Err(if r.status == 401 || r.status == 400 {
            err("REAUTH_REQUIRED", "RE0 授权已失效，请重新连接", false)
        } else {
            failure(&r)
        });
    }
    store_tokens(r.body.get("data").unwrap_or(&Value::Null))
}

/// Calls a `/api/open` endpoint as the connected user; returns `data`.
fn call(method: &str, path: &str, body: Option<&Value>) -> Result<Value, PluginError> {
    let base = base(&config());
    let mut token =
        secret("access_token")?.ok_or_else(|| err("NOT_CONNECTED", "请先连接 RE0 账号", false))?;
    for attempt in 0..2 {
        let r = send(method, &format!("{base}{path}"), Some(&token), body)?;
        if r.ok() {
            return Ok(r.body.get("data").cloned().unwrap_or(Value::Null));
        }
        if attempt == 0 && r.status == 401 && r.code() == "OPENAPI_REFRESH_REQUIRED" {
            token = refresh(&base)?;
            continue;
        }
        return Err(failure(&r));
    }
    Err(err("REAUTH_REQUIRED", "RE0 授权已失效，请重新连接", false))
}

fn authorize_url() -> Result<String, PluginError> {
    let cfg = config();
    let client_id = config_str(&cfg, "client_id")
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写 RE0 应用的 Client ID", false))?;
    let redirect = config_str(&cfg, "redirect_uri")
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写回调地址", false))?;
    app_secret()?;
    let state = random_hex();
    set_secret("oauth_state", Some(&state))?;
    Ok(format!(
        "{}/openapi/authorize?client_id={}&redirect_uri={}&scope={}&state={state}",
        base(&cfg),
        encode(&client_id),
        encode(&redirect),
        encode(&scopes(&cfg)),
    ))
}

/// Checking in needs `write`, which also covers publishing shares: it is asked for only once
/// scheduled check-ins are switched on.
fn scopes(cfg: &Value) -> String {
    let scheduled = cfg
        .get("checkin_schedule")
        .and_then(|s| s.get("mode"))
        .and_then(Value::as_str)
        .is_some_and(|m| m != "off");
    if scheduled {
        format!("{SCOPES} write")
    } else {
        SCOPES.to_owned()
    }
}

/// `code` and `state` of the address the browser landed on after authorizing.
fn callback_params(raw: &str) -> (Option<String>, Option<String>) {
    let query = raw.split_once('?').map_or(raw, |(_, q)| q);
    let query = query.split('#').next().unwrap_or_default();
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k.trim() {
            "code" => code = Some(decode(v.trim())).filter(|s| !s.is_empty()),
            "state" => state = Some(decode(v.trim())).filter(|s| !s.is_empty()),
            _ => {}
        }
    }
    (code, state)
}

fn account_line(me: &Value) -> Option<String> {
    let name = ["nickname", "username", "name"]
        .iter()
        .find_map(|k| me.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))?;
    Some(match me.get("points").and_then(Value::as_i64) {
        Some(p) => format!("{name} · 积分 {p}"),
        None => name.to_owned(),
    })
}

fn connect() -> Result<String, PluginError> {
    let cfg = config();
    let raw = secret("callback_url")?.ok_or_else(|| {
        err(
            "NOT_CONFIGURED",
            "请粘贴授权后浏览器地址栏里的完整地址",
            false,
        )
    })?;
    let (code, state) = callback_params(&raw);
    let code =
        code.ok_or_else(|| err("BAD_CALLBACK", "地址里没有授权码，可能是取消了授权", false))?;
    let expected = secret("oauth_state")?
        .ok_or_else(|| err("NO_PENDING", "请先点「打开授权页」重新授权", false))?;
    if state.as_deref() != Some(expected.as_str()) {
        return Err(err(
            "STATE_MISMATCH",
            "这个地址不属于本次授权，请重新打开授权页",
            false,
        ));
    }
    let redirect = config_str(&cfg, "redirect_uri")
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写回调地址", false))?;
    let r = send(
        "POST",
        &format!("{}/api/public/openapi/oauth/token", base(&cfg)),
        None,
        Some(
            &json!({ "grant_type": "authorization_code", "code": code, "redirect_uri": redirect }),
        ),
    )?;
    if !r.ok() {
        return Err(failure(&r));
    }
    store_tokens(r.body.get("data").unwrap_or(&Value::Null))?;
    set_secret("oauth_state", None)?;
    set_secret("callback_url", None)?;
    Ok(
        match call("GET", "/api/open/me", None)
            .ok()
            .as_ref()
            .and_then(account_line)
        {
            Some(who) => format!("已连接 RE0：{who}"),
            None => "已连接 RE0".to_owned(),
        },
    )
}

fn test() -> Result<String, PluginError> {
    let me = call("GET", "/api/open/me", None)?;
    Ok(match account_line(&me) {
        Some(who) => format!("连接正常：{who}"),
        None => "连接正常".to_owned(),
    })
}

fn disconnect() -> Result<String, PluginError> {
    let cfg = config();
    let revoked = match secret("refresh_token")? {
        Some(token) => send(
            "POST",
            &format!("{}/api/public/openapi/oauth/revoke", base(&cfg)),
            None,
            Some(&json!({ "refresh_token": token })),
        )
        .map(|r| r.ok())
        .unwrap_or(false),
        None => true,
    };
    for name in [
        "access_token",
        "refresh_token",
        "oauth_state",
        "callback_url",
    ] {
        set_secret(name, None)?;
    }
    Ok(if revoked {
        "已断开 RE0".to_owned()
    } else {
        "已在本机断开；RE0 端撤销没有成功，可在 RE0 后台手动取消授权".to_owned()
    })
}

fn list_of(data: &Value) -> Vec<Value> {
    if let Some(a) = data.as_array() {
        return a.clone();
    }
    ["items", "resources", "list", "data"]
        .iter()
        .find_map(|k| data.get(*k).and_then(Value::as_array))
        .cloned()
        .unwrap_or_default()
}

/// Text of a string or an array of strings.
fn joined(v: Option<&Value>) -> Option<String> {
    let text = match v? {
        Value::String(s) => s.trim().to_owned(),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / "),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    (!text.is_empty()).then_some(text)
}

/// Bytes of `12.5 GB`, `800M`, `1.2T` or a plain byte count.
fn parse_size(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let s = s.trim().to_ascii_uppercase().replace(' ', "");
            let split = s
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(s.len());
            let (num, unit) = s.split_at(split);
            let n: f64 = num.parse().ok()?;
            let mul: f64 = match unit.trim_end_matches("IB").trim_end_matches('B') {
                "" => 1.0,
                "K" => 1024.0,
                "M" => 1024.0 * 1024.0,
                "G" => 1024.0 * 1024.0 * 1024.0,
                "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
                _ => return None,
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some((n * mul) as u64)
        }
        _ => None,
    }
}

/// `115` or `magnet`; other cloud drives are left out, Meridian cannot use them.
fn pan_of(item: &Value) -> Option<&'static str> {
    let pan = item
        .get("pan_type")
        .or_else(|| item.get("website"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if pan.contains("115") {
        Some("115")
    } else if pan.contains("magnet") {
        Some("magnet")
    } else {
        None
    }
}

fn candidate(item: &Value) -> Option<SearchCandidate> {
    let slug = item
        .get("slug")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let pan = pan_of(item)?;
    let title = ["title", "share_title", "name"]
        .iter()
        .find_map(|k| {
            item.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("RE0 资源")
        .to_owned();
    let subtitle = [
        joined(item.get("subtitle_language")),
        joined(item.get("subtitle_type")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    // `null` when RE0 names no price: Meridian then never unlocks it on its own.
    let points = item.get("unlock_points").and_then(Value::as_u64);
    let unlocked = item
        .get("is_unlocked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(SearchCandidate {
        candidate_id: slug.to_owned(),
        title,
        size_bytes: parse_size(item.get("share_size")),
        resolution: joined(item.get("video_resolution")),
        source_tag: joined(item.get("source")),
        subtitle_tag: (!subtitle.is_empty()).then_some(subtitle),
        magnet_or_url: None,
        share_code: None,
        extra_json: Some(
            json!({ "pan": pan, "unlock_points": points, "unlocked": unlocked, "slug": slug })
                .to_string(),
        ),
    })
}

fn search(q: &SearchQuery) -> Result<Vec<SearchCandidate>, PluginError> {
    let Some(tmdb) = q
        .tmdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    else {
        return Ok(Vec::new());
    };
    let kinds: &[&str] = match q.kind {
        Some(MediaKind::Movie) => &["movie"],
        Some(MediaKind::Tv) => &["tv"],
        Some(MediaKind::Anime) => &["tv", "movie"],
        None => &["movie", "tv"],
    };
    for kind in kinds {
        let data = call("GET", &format!("/api/open/resources/{kind}/{tmdb}"), None)?;
        let found: Vec<SearchCandidate> = list_of(&data).iter().filter_map(candidate).collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Changes the stored points history. A failure must not undo what RE0 already did.
fn with_ledger(change: impl FnOnce(&mut Ledger)) -> Ledger {
    let mut ledger = Ledger::parse(host_kv::get(LEDGER_KEY).ok().flatten().as_deref());
    change(&mut ledger);
    let _ = host_kv::set(LEDGER_KEY, &ledger.to_bytes());
    ledger
}

fn account() -> Result<Account, PluginError> {
    Ok(Account::of(&call("GET", "/api/open/me", None)?))
}

/// Balance and history for the settings window.
fn points() -> String {
    let me = account();
    let ledger = with_ledger(|l| {
        if let Ok(me) = &me {
            l.settle(me, now());
        }
    });
    ledger
        .view(
            me.as_ref().map_err(|e| e.message.clone()),
            Some(POINTS_PAGE),
        )
        .to_string()
}

/// Checks in for today; asking again the same day changes nothing on RE0.
fn checkin() -> Result<String, PluginError> {
    let lucky = config_str(&config(), "checkin_mode").as_deref() == Some("lucky");
    let before = account().ok();
    if let Some(me) = &before {
        with_ledger(|l| l.settle(me, now()));
    }
    let reply = call(
        "POST",
        "/api/open/checkin",
        Some(&json!({ "is_gambler": lucky })),
    )
    .map_err(|e| match e.code.as_str() {
        "SCOPE_NOT_ALLOWED" => err(
            &e.code,
            "你的 RE0 应用没有签到权限，请在 RE0 给应用申请 write",
            false,
        ),
        "USER_SCOPE_NOT_ALLOWED" => err(
            &e.code,
            "RE0 授权里没有签到权限，请打开定时签到并保存，再重新授权",
            false,
        ),
        _ => e,
    })?;
    let after = account().ok();
    let balance = |a: &Option<Account>| a.as_ref().and_then(|a| a.points);
    let won = ledger::checkin_points(&reply, balance(&before), balance(&after));
    with_ledger(|l| {
        if let Some(points) = won {
            l.book(
                if lucky {
                    "运气签到"
                } else {
                    "普通签到"
                },
                points,
                now(),
            );
        }
        if let Some(me) = &after {
            l.settle(me, now());
        }
    });
    let said = reply
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(if won.is_some() {
            "签到成功"
        } else {
            "今天已经签到过"
        });
    Ok(match balance(&after) {
        Some(p) => format!("{said}，当前 {p} 积分"),
        None => said.to_owned(),
    })
}

/// Unlocks a release (free when already owned) and returns its share link or magnet.
fn unlock(payload: &Value) -> Result<String, PluginError> {
    let slug = payload
        .get("extra")
        .and_then(|e| e.get("slug"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("BAD_REQUEST", "缺少资源编号", false))?;
    let data = call(
        "POST",
        "/api/open/resources/unlock",
        Some(&json!({ "slug": slug })),
    )?;
    let item = list_of(&data).into_iter().next().unwrap_or(data);
    if item.get("success") == Some(&Value::Bool(false)) {
        let msg = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("RE0 没能解锁这个资源");
        return Err(err("UNLOCK_FAILED", msg, false));
    }
    let cost = ledger::unlock_cost(payload, &item);
    if cost > 0 {
        let title = payload.get("title").and_then(Value::as_str);
        with_ledger(|l| l.book(title.unwrap_or("解锁资源"), -cost, now()));
    }
    if let Some(full) = item
        .get("full_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(full.trim().to_owned());
    }
    let url = item
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("BAD_RESPONSE", "RE0 没有返回链接", false))?;
    Ok(
        match item
            .get("access_code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(code) if !url.starts_with("magnet:") && !url.contains("password=") => {
                let sep = if url.contains('?') { '&' } else { '?' };
                format!("{url}{sep}password={code}")
            }
            _ => url.to_owned(),
        },
    )
}

impl Search for Re0 {
    fn search_resources(q: SearchQuery) -> Result<Vec<SearchCandidate>, PluginError> {
        search(&q)
    }
}

impl Task for Re0 {
    fn run_scheduled(_trigger_kind: String) -> Result<String, PluginError> {
        Ok(json!({ "summary": checkin()? }).to_string())
    }
}

impl UiActions for Re0 {
    fn handle_action(action_id: String, payload_json: String) -> Result<String, PluginError> {
        match action_id.as_str() {
            "authorize" => authorize_url(),
            "connect" => connect(),
            "test" => test(),
            "disconnect" => disconnect(),
            "checkin" => checkin(),
            "points" => Ok(points()),
            "resolve" => {
                let payload: Value = serde_json::from_str(&payload_json).unwrap_or(Value::Null);
                unlock(&payload)
            }
            other => Err(err(
                "UNKNOWN_ACTION",
                format!("不支持的操作：{other}"),
                false,
            )),
        }
    }
}

export!(Re0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_address_yields_code_and_state() {
        let (code, state) = callback_params("https://m.example.org/cb?code=a%2Bb&state=s1#x");
        assert_eq!(code.as_deref(), Some("a+b"));
        assert_eq!(state.as_deref(), Some("s1"));
        let (code, _) = callback_params("https://m.example.org/cb?error=access_denied&state=s1");
        assert_eq!(code, None);
    }

    #[test]
    fn write_is_only_asked_for_with_scheduled_checkins() {
        let with = |mode: &str| scopes(&json!({ "checkin_schedule": { "mode": mode } }));
        assert_eq!(scopes(&json!({})), "meta query unlock");
        assert_eq!(with("off"), "meta query unlock");
        assert_eq!(with("daily"), "meta query unlock write");
    }

    #[test]
    fn sizes_parse_from_text() {
        assert_eq!(parse_size(Some(&json!("1.5 GB"))), Some(1_610_612_736));
        assert_eq!(parse_size(Some(&json!("800MB"))), Some(838_860_800));
        assert_eq!(parse_size(Some(&json!(42))), Some(42));
        assert_eq!(parse_size(Some(&json!("大约"))), None);
    }
}
