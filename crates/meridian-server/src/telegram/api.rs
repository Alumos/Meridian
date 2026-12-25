//! The few Telegram Bot API methods the bot uses. The token only ever appears in request
//! URLs, and errors are stripped of their URL so it never reaches the logs.

use std::fmt;
use std::time::Duration;

use serde_json::{Value, json};

const API_BASE: &str = "https://api.telegram.org";

/// An error answered by Telegram, or a transport failure (`code` 0).
#[derive(Debug, Clone)]
pub struct TgError {
    pub code: i64,
    pub description: String,
}

impl fmt::Display for TgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code == 0 {
            write!(f, "连不上 Telegram：{}", self.description)
        } else {
            write!(f, "Telegram 返回 {}：{}", self.code, self.description)
        }
    }
}

impl TgError {
    fn transport(err: &reqwest::Error) -> Self {
        let msg = if err.is_timeout() {
            "请求超时".to_owned()
        } else {
            // Never format the error with its URL: the URL carries the token.
            let mut text = err.to_string();
            if let Some(url) = err.url() {
                text = text.replace(url.as_str(), "");
            }
            text
        };
        Self {
            code: 0,
            description: msg,
        }
    }
}

/// Artwork of a message.
pub enum Photo {
    Jpeg(Vec<u8>),
    Url(String),
}

/// A bot identified by its token.
#[derive(Clone)]
pub struct BotApi {
    base: String,
}

impl BotApi {
    pub fn new(token: &str) -> Result<Self, TgError> {
        meridian_core::outbound::shared_client()
            .map_err(|e| TgError::transport(&e.without_url()))?;
        Ok(Self {
            base: format!("{API_BASE}/bot{}", token.trim()),
        })
    }

    async fn parse(resp: reqwest::Response) -> Result<Value, TgError> {
        let body: Value = resp
            .json()
            .await
            .map_err(|e| TgError::transport(&e.without_url()))?;
        if body.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(body.get("result").cloned().unwrap_or(Value::Null));
        }
        Err(TgError {
            code: body.get("error_code").and_then(Value::as_i64).unwrap_or(-1),
            description: body
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
                .to_owned(),
        })
    }

    pub async fn call(&self, method: &str, body: &Value) -> Result<Value, TgError> {
        let resp = meridian_core::outbound::shared_client()
            .map_err(|e| TgError::transport(&e.without_url()))?
            .post(format!("{}/{method}", self.base))
            .timeout(Duration::from_secs(70))
            .json(body)
            .send()
            .await
            .map_err(|e| TgError::transport(&e.without_url()))?;
        Self::parse(resp).await
    }

    /// Long-polls for updates after `offset`, waiting up to `timeout_secs`.
    pub async fn get_updates(&self, offset: i64, timeout_secs: u32) -> Result<Vec<Value>, TgError> {
        let result = self
            .call(
                "getUpdates",
                &json!({
                    "offset": offset,
                    "timeout": timeout_secs,
                    "allowed_updates": ["message", "callback_query"],
                }),
            )
            .await?;
        Ok(result.as_array().cloned().unwrap_or_default())
    }

    /// Sends an HTML message; returns its message id.
    pub async fn send_message(
        &self,
        chat_id: i64,
        html: &str,
        markup: Option<Value>,
    ) -> Result<i64, TgError> {
        let mut body = json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        });
        if let Some(m) = markup {
            body["reply_markup"] = m;
        }
        let msg = self.call("sendMessage", &body).await?;
        Ok(msg.get("message_id").and_then(Value::as_i64).unwrap_or(0))
    }

    /// Sends a rich message (headings, tables); `photo` is what its HTML refers to as
    /// `tg://photo?id=<photo.0>`.
    pub async fn send_rich(
        &self,
        chat_id: i64,
        html: &str,
        photo: Option<(&str, Photo)>,
    ) -> Result<(), TgError> {
        let mut message = json!({ "html": html });
        let mut file = None;
        if let Some((id, photo)) = photo {
            let media = match photo {
                Photo::Url(url) => url,
                Photo::Jpeg(jpeg) => {
                    file = Some((id, jpeg));
                    format!("attach://{id}")
                }
            };
            message["media"] = json!([{ "id": id, "media": { "type": "photo", "media": media } }]);
        }
        if let Some((id, jpeg)) = file {
            let fields = [
                ("chat_id", chat_id.to_string()),
                ("rich_message", message.to_string()),
            ];
            return self.upload("sendRichMessage", &fields, id, &jpeg).await;
        }
        self.call(
            "sendRichMessage",
            &json!({ "chat_id": chat_id, "rich_message": message }),
        )
        .await
        .map(|_| ())
    }

    /// Calls `method` with form fields and one JPEG as `file_field`.
    async fn upload(
        &self,
        method: &str,
        fields: &[(&str, String)],
        file_field: &str,
        jpeg: &[u8],
    ) -> Result<(), TgError> {
        let (content_type, body) = multipart(fields, file_field, "cover.jpg", "image/jpeg", jpeg);
        let resp = meridian_core::outbound::shared_client()
            .map_err(|e| TgError::transport(&e.without_url()))?
            .post(format!("{}/{method}", self.base))
            .timeout(Duration::from_secs(70))
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| TgError::transport(&e.without_url()))?;
        Self::parse(resp).await.map(|_| ())
    }

    /// Replaces the text (and buttons) of a message the bot sent.
    pub async fn edit_message(
        &self,
        chat_id: i64,
        message_id: i64,
        html: &str,
        markup: Option<Value>,
    ) -> Result<(), TgError> {
        let mut body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": html,
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        });
        if let Some(m) = markup {
            body["reply_markup"] = m;
        }
        match self.call("editMessageText", &body).await {
            Err(e) if e.description.contains("message is not modified") => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// Sends a photo by public URL with an HTML caption.
    pub async fn send_photo_url(
        &self,
        chat_id: i64,
        url: &str,
        caption: &str,
        markup: Option<Value>,
    ) -> Result<(), TgError> {
        let mut body = json!({
            "chat_id": chat_id,
            "photo": url,
            "caption": caption,
            "parse_mode": "HTML",
        });
        if let Some(m) = markup {
            body["reply_markup"] = m;
        }
        self.call("sendPhoto", &body).await.map(|_| ())
    }

    /// Uploads a JPEG with an HTML caption.
    pub async fn send_photo_bytes(
        &self,
        chat_id: i64,
        jpeg: Vec<u8>,
        caption: &str,
        markup: Option<Value>,
    ) -> Result<(), TgError> {
        let mut fields = vec![
            ("chat_id", chat_id.to_string()),
            ("caption", caption.to_owned()),
            ("parse_mode", "HTML".to_owned()),
        ];
        if let Some(m) = markup {
            fields.push(("reply_markup", m.to_string()));
        }
        self.upload("sendPhoto", &fields, "photo", &jpeg).await
    }

    pub async fn answer_callback(&self, callback_id: &str, text: Option<&str>) {
        let mut body = json!({ "callback_query_id": callback_id });
        if let Some(t) = text {
            body["text"] = json!(t);
        }
        if let Err(err) = self.call("answerCallbackQuery", &body).await {
            tracing::debug!(error = %err, "telegram: answerCallbackQuery failed");
        }
    }
}

/// `multipart/form-data` body with text fields and one file.
fn multipart(
    fields: &[(&str, String)],
    file_field: &str,
    file_name: &str,
    file_type: &str,
    file: &[u8],
) -> (String, Vec<u8>) {
    let boundary = format!("meridian-{}", uuid::Uuid::now_v7().simple());
    let mut body = Vec::with_capacity(file.len() + 1024);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{file_name}\"\r\nContent-Type: {file_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_body_has_fields_and_file() {
        let (ct, body) = multipart(
            &[("chat_id", "42".to_owned())],
            "photo",
            "a.jpg",
            "image/jpeg",
            b"JPEG",
        );
        let boundary = ct.split("boundary=").nth(1).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"chat_id\"\r\n\r\n42\r\n"));
        assert!(text.contains("filename=\"a.jpg\"\r\nContent-Type: image/jpeg\r\n\r\nJPEG\r\n"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }
}
