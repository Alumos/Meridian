//! Official "消息通知" plugin: delivers Meridian notifications to Bark, WeCom group robots,
//! ServerChan or a generic JSON webhook. Telegram is served by the built-in Telegram bot.

wit_bindgen::generate!({
    world: "notifier-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

use exports::meridian::plugin::notifier::Guest as Notifier;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_http::{self, HttpRequest};
use meridian::plugin::host_secrets::get_secret;
use meridian::plugin::types::{NotificationMessage, PluginError};
use serde_json::{Value, json};

struct Notify;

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

fn secret(name: &str, label: &str) -> Result<String, PluginError> {
    get_secret(name)?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("NOT_CONFIGURED", format!("请先填写{label}"), false))
}

/// Percent-encodes a path segment or query value.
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

fn post_json(url: String, body: &Value) -> Result<Vec<u8>, PluginError> {
    let resp = host_http::send(&HttpRequest {
        method: "POST".to_owned(),
        url,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body: Some(body.to_string().into_bytes()),
        timeout_ms: Some(10_000),
    })?;
    if !(200..300).contains(&resp.status) {
        let retryable = resp.status == 429 || resp.status >= 500;
        let detail = String::from_utf8_lossy(&resp.body);
        let detail: String = detail.chars().take(200).collect();
        return Err(err(
            "DELIVERY_FAILED",
            format!("推送服务返回 {}：{detail}", resp.status),
            retryable,
        ));
    }
    Ok(resp.body)
}

/// Some services answer HTTP 200 with an error code in the body.
fn check_body(body: &[u8], code_key: &str, ok_value: i64, msg_key: &str) -> Result<(), PluginError> {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return Ok(());
    };
    match v.get(code_key).and_then(Value::as_i64) {
        Some(code) if code != ok_value => Err(err(
            "DELIVERY_FAILED",
            format!(
                "推送服务拒绝：{}",
                v.get(msg_key).and_then(Value::as_str).unwrap_or("未知错误")
            ),
            false,
        )),
        _ => Ok(()),
    }
}

fn text_of(msg: &NotificationMessage) -> String {
    if msg.body.is_empty() {
        msg.title.clone()
    } else {
        format!("{}\n{}", msg.title, msg.body)
    }
}

fn deliver(msg: &NotificationMessage) -> Result<(), PluginError> {
    let cfg = config();
    let channel = config_str(&cfg, "channel").unwrap_or_else(|| "bark".to_owned());
    match channel.as_str() {
        "bark" => {
            let server = config_str(&cfg, "bark_server")
                .unwrap_or_else(|| "https://api.day.app".to_owned());
            let key = secret("bark_key", " Bark 设备密钥")?;
            let mut body = json!({
                "device_key": key,
                "title": msg.title,
                "body": if msg.body.is_empty() { " " } else { msg.body.as_str() },
                "group": "Meridian",
            });
            if msg.level == "critical" {
                body["level"] = json!("timeSensitive");
            }
            if let Some(icon) = &msg.poster_url {
                body["icon"] = json!(icon);
            }
            let resp = post_json(format!("{}/push", server.trim_end_matches('/')), &body)?;
            check_body(&resp, "code", 200, "message")
        }
        "wecom" => {
            let key = secret("wecom_key", "企业微信机器人密钥")?;
            let resp = post_json(
                format!(
                    "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key={}",
                    encode(&key)
                ),
                &json!({ "msgtype": "text", "text": { "content": text_of(msg) } }),
            )?;
            check_body(&resp, "errcode", 0, "errmsg")
        }
        "serverchan" => {
            let key = secret("serverchan_key", " Server 酱 SendKey")?;
            // SendKeys of Server酱³ look like `sctp<uid>t...` and use a per-user host.
            let url = match key.strip_prefix("sctp").and_then(|rest| rest.split('t').next()) {
                Some(uid) if !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()) => {
                    format!("https://{uid}.push.ft07.com/send/{}.send", encode(&key))
                }
                _ => format!("https://sctapi.ftqq.com/{}.send", encode(&key)),
            };
            let resp = post_json(url, &json!({ "title": msg.title, "desp": msg.body }))?;
            check_body(&resp, "code", 0, "message")
        }
        "webhook" => {
            let url = config_str(&cfg, "webhook_url")
                .ok_or_else(|| err("NOT_CONFIGURED", "请先填写 Webhook 地址", false))?;
            post_json(
                url,
                &json!({
                    "topic": msg.topic,
                    "title": msg.title,
                    "body": msg.body,
                    "level": msg.level,
                    "poster_url": msg.poster_url,
                }),
            )
            .map(|_| ())
        }
        other => Err(err("NOT_CONFIGURED", format!("未知的推送渠道：{other}"), false)),
    }
}

impl Notifier for Notify {
    fn deliver(msg: NotificationMessage) -> Result<(), PluginError> {
        deliver(&msg)
    }
}

impl UiActions for Notify {
    fn handle_action(action_id: String, _payload_json: String) -> Result<String, PluginError> {
        match action_id.as_str() {
            "send_test" => {
                deliver(&NotificationMessage {
                    topic: "plugin.test".to_owned(),
                    title: "Meridian 测试通知".to_owned(),
                    body: "收到这条消息说明推送渠道已配置好。".to_owned(),
                    poster_url: None,
                    level: "info".to_owned(),
                })?;
                Ok("测试通知已发送".to_owned())
            }
            other => Err(err("UNKNOWN_ACTION", format!("不支持的操作：{other}"), false)),
        }
    }
}

export!(Notify);
