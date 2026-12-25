//! Official "媒体服务器刷新" plugin (`task` capability): asks an external Emby,
//! Jellyfin or Plex server to rescan its libraries, so new STRM files show up
//! without waiting for the server's own schedule.

wit_bindgen::generate!({
    world: "task-ui-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

use exports::meridian::plugin::task::Guest as Task;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_http::{self, HttpRequest};
use meridian::plugin::host_secrets::get_secret;
use meridian::plugin::types::PluginError;
use serde_json::{Value, json};

struct MediaRefresh;

fn err(code: &str, message: impl Into<String>, retryable: bool) -> PluginError {
    PluginError {
        code: code.to_owned(),
        message: message.into(),
        retryable,
    }
}

#[derive(Clone, Copy)]
enum Server {
    Emby,
    Jellyfin,
    Plex,
}

impl Server {
    fn label(self) -> &'static str {
        match self {
            Self::Emby => "Emby",
            Self::Jellyfin => "Jellyfin",
            Self::Plex => "Plex",
        }
    }
}

struct Target {
    server: Server,
    base: String,
    token: String,
}

fn target() -> Result<Target, PluginError> {
    let cfg: Value = serde_json::from_str(&get_config()).unwrap_or(Value::Null);
    let text = |key: &str| {
        cfg.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let server = match text("server").as_deref().unwrap_or("emby") {
        "jellyfin" => Server::Jellyfin,
        "plex" => Server::Plex,
        _ => Server::Emby,
    };
    let base = text("base_url")
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写服务器地址", false))?
        .trim_end_matches('/')
        .to_owned();
    let token = get_secret("api_key")?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写 API 密钥", false))?;
    Ok(Target {
        server,
        base,
        token,
    })
}

fn call(t: &Target, method: &str, path: &str) -> Result<(), PluginError> {
    let auth = match t.server {
        Server::Emby => ("x-emby-token".to_owned(), t.token.clone()),
        Server::Jellyfin => (
            "authorization".to_owned(),
            format!("MediaBrowser Token=\"{}\"", t.token),
        ),
        Server::Plex => ("x-plex-token".to_owned(), t.token.clone()),
    };
    let resp = host_http::send(&HttpRequest {
        method: method.to_owned(),
        url: format!("{}{path}", t.base),
        headers: vec![auth, ("accept".to_owned(), "application/json".to_owned())],
        body: None,
        timeout_ms: Some(10_000),
    })?;
    match resp.status {
        200..=299 => Ok(()),
        401 | 403 => Err(err(
            "UNAUTHORIZED",
            format!("{} 拒绝了 API 密钥", t.server.label()),
            false,
        )),
        status => Err(err(
            "REFRESH_FAILED",
            format!("{} 返回 {status}", t.server.label()),
            status >= 500,
        )),
    }
}

fn refresh() -> Result<String, PluginError> {
    let t = target()?;
    match t.server {
        Server::Emby => call(&t, "POST", "/emby/Library/Refresh")?,
        Server::Jellyfin => call(&t, "POST", "/Library/Refresh")?,
        Server::Plex => call(&t, "GET", "/library/sections/all/refresh")?,
    }
    Ok(json!({
        "summary": format!("已通知 {} 刷新媒体库", t.server.label()),
        "changed": 1,
        "issues": 0,
    })
    .to_string())
}

impl Task for MediaRefresh {
    fn run_scheduled(_trigger_kind: String) -> Result<String, PluginError> {
        refresh()
    }
}

impl UiActions for MediaRefresh {
    fn handle_action(action_id: String, _payload_json: String) -> Result<String, PluginError> {
        match action_id.as_str() {
            "test" => {
                let t = target()?;
                match t.server {
                    Server::Emby => call(&t, "GET", "/emby/System/Info")?,
                    Server::Jellyfin => call(&t, "GET", "/System/Info")?,
                    Server::Plex => call(&t, "GET", "/library/sections")?,
                }
                Ok(format!("已连接 {}", t.server.label()))
            }
            "refresh" => {
                refresh()?;
                Ok("已通知刷新媒体库".to_owned())
            }
            other => Err(err("UNKNOWN_ACTION", format!("不支持的操作：{other}"), false)),
        }
    }
}

export!(MediaRefresh);
