//! Free-text turns of the web assistant, answered by the AI model configured for recognition
//! (any `OpenAI`-compatible endpoint).
//!
//! The model only reads: its tools search titles, list recent additions and downloads, and
//! read scrubbed logs. Nothing it says can save a share, start a download or change a
//! setting; those stay behind buttons the user presses. Replies stream to the page, pushed at
//! most every [`PUSH_EVERY`] and written to the database once, when they are complete.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use meridian_db::AssistantRepo;
use meridian_media::{OpenAiClient, VALID_REASONING_EFFORTS, extract_upstream_error};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::flow::{self, Out};
use super::logs;
use super::request_cards;
use super::web::WebOut;
use crate::state::AppState;

const MAX_ROUNDS: usize = 5;
const HISTORY_MESSAGES: i64 = 30;
const HISTORY_CHARS: usize = 16_000;
const PUSH_EVERY: Duration = Duration::from_millis(250);
const REQUEST_TIMEOUT: Duration = Duration::from_mins(5);

/// The configured model.
pub struct Ai {
    client: OpenAiClient,
    pub model: String,
    effort: Option<String>,
}

impl Ai {
    /// The model configured under「AI 识别」, when it has an API key and a model name.
    pub async fn load(state: &AppState) -> Option<Self> {
        let (client, cfg) = state
            .media_pipeline
            .build_ai_client(None, None, None)
            .await
            .ok()?;
        let model = cfg.model.trim().to_owned();
        if model.is_empty() {
            return None;
        }
        let effort = Some(cfg.reasoning_effort.trim().to_owned())
            .filter(|e| e != "default" && VALID_REASONING_EFFORTS.contains(&e.as_str()));
        Some(Self {
            client,
            model,
            effort,
        })
    }
}

fn system_prompt() -> String {
    let now = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    format!(
        "你是 Meridian 私有媒体库后台里的助手，当前时间 {now}（UTC）。\n\
         你只能读取信息，不能修改 Meridian 的任何设置、文件、媒体库或任务。转存、分享入库、离线下载、订阅、同意或拒绝求片这些操作只能由用户自己完成：\
         在对话里粘贴网盘分享链接、磁力链或 ed2k 链接，或者在搜索结果下点按钮。用户要你做这些事时，告诉他怎么操作，不要假装已经做了。\n\
         工具说明：search_titles、recent_indexed、download_tasks、list_requests 的结果会直接以卡片或按钮展示给用户，你不必重复列出；\
         read_app_logs、read_emby_errors、read_failed_jobs 返回的日志只给你看。\n\
         排查问题时先读日志再下结论，引用关键的日志行，不要编造日志里没有的内容；日志不够时说明还需要哪些信息。\
         日志里的 IP、邮箱和长令牌已被隐藏，不要追问它们的原值。\n\
         用简体中文回答，简洁，可以使用 Markdown。"
    )
}

fn tool_specs() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "search_titles",
                "description": "按片名搜索电影、剧集或动漫（TMDb），结果以按钮列表展示给用户，用户可以继续搜资源或订阅。",
                "parameters": {
                    "type": "object",
                    "properties": { "query": { "type": "string", "description": "片名" } },
                    "required": ["query"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "recent_indexed",
                "description": "展示最近 30 天入库的作品。",
                "parameters": { "type": "object", "properties": {} }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "download_tasks",
                "description": "展示正在进行的下载任务和进度。",
                "parameters": { "type": "object", "properties": {} }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_requests",
                "description": "以按钮列表展示家人待处理的求片，用户可以点开后同意、拒绝、选资源或发链接。",
                "parameters": { "type": "object", "properties": {} }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_app_logs",
                "description": "读取 Meridian 近期的应用日志（内存缓存，重启后清空）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "level": {
                            "type": "string",
                            "enum": ["error", "warn", "info", "debug"],
                            "description": "最低级别，默认 warn"
                        },
                        "keyword": { "type": "string", "description": "只看包含这个词的日志，例如 115、tmdb、organize" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": logs::MAX_ENTRIES, "description": "最多条数，默认 60" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_emby_errors",
                "description": "读取近期失败（4xx/5xx）的 Emby/Jellyfin 客户端请求，用于排查播放器连接或播放问题。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "minimum": 1, "maximum": logs::MAX_ENTRIES }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_failed_jobs",
                "description": "读取最近 24 小时失败的后台任务（整理、刮削、订阅搜索等）及错误信息。",
                "parameters": { "type": "object", "properties": {} }
            }
        }
    ])
}

/// HTML of a bot reply as plain text, for the model's history.
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut tag: Option<String> = None;
    for c in html.chars() {
        match (c, tag.as_mut()) {
            ('<', _) => tag = Some(String::new()),
            ('>', Some(name)) => {
                // Cells and blocks must not run into each other.
                match name.split_whitespace().next().unwrap_or_default() {
                    "/th" | "/td" => out.push(' '),
                    "br" | "/tr" | "/p" | "/h3" | "/table" | "/blockquote" => out.push('\n'),
                    _ => {}
                }
                tag = None;
            }
            (c, Some(name)) => name.push(c),
            (c, None) => out.push(c),
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The text of a reply without `<think>` blocks (an unclosed one hides the rest).
fn visible(text: &str) -> String {
    meridian_media::strip_think_blocks(text)
        .trim_start()
        .to_owned()
}

async fn history(out: &WebOut) -> Result<Vec<Value>, String> {
    let (rows, _) =
        AssistantRepo::list_messages(out.state.db.pool(), out.session_id, None, HISTORY_MESSAGES)
            .await
            .map_err(|e| e.to_string())?;
    let mut items: Vec<Value> = Vec::new();
    let mut used = 0;
    for row in rows.iter().rev() {
        let mut text = match row.format.as_str() {
            "html" => html_to_text(&row.content),
            _ => row.content.clone(),
        };
        if text.trim().is_empty() {
            continue;
        }
        if row.role == "assistant" && row.format == "html" {
            text = format!("（已展示给用户）\n{text}");
        }
        used += text.chars().count();
        if used > HISTORY_CHARS && !items.is_empty() {
            break;
        }
        items.push(json!({ "role": row.role, "content": text }));
    }
    items.reverse();
    Ok(items)
}

#[derive(Default)]
struct ToolCall {
    id: String,
    name: String,
    args: String,
}

/// What one streamed round produced.
#[derive(Default)]
struct Round {
    text: String,
    calls: Vec<ToolCall>,
}

/// A reply being streamed to the page.
struct Draft<'a> {
    out: &'a WebOut,
    id: Option<(Uuid, OffsetDateTime)>,
    text: String,
    pushed: Instant,
}

impl<'a> Draft<'a> {
    fn new(out: &'a WebOut) -> Self {
        Self {
            out,
            id: None,
            text: String::new(),
            pushed: Instant::now(),
        }
    }

    async fn push(&mut self, delta: &str) -> Result<(), String> {
        self.text.push_str(delta);
        let shown = visible(&self.text);
        if shown.is_empty() {
            return Ok(());
        }
        match self.id {
            None => {
                let row = self
                    .out
                    .insert("assistant", "markdown", &shown, None, "streaming")
                    .await?;
                self.id = Some((row.id, row.created_at));
                self.pushed = Instant::now();
            }
            Some((id, at)) if self.pushed.elapsed() >= PUSH_EVERY => {
                self.out.publish_draft(id, at, &shown);
                self.pushed = Instant::now();
            }
            Some(_) => {}
        }
        Ok(())
    }

    async fn finish(self, meta: Option<&Value>, suffix: &str) -> Result<bool, String> {
        let Some((id, _)) = self.id else {
            return Ok(false);
        };
        let text = format!("{}{suffix}", visible(&self.text));
        self.out.update_text(id, &text, meta, "done").await?;
        Ok(true)
    }
}

/// Sends one round, dropping optional fields the endpoint rejects.
async fn request(
    ai: &Ai,
    messages: &[Value],
    tools: &mut bool,
    effort: &mut bool,
) -> Result<reqwest::Response, String> {
    for _ in 0..3 {
        let mut body = json!({ "model": ai.model, "messages": messages, "stream": true });
        if *tools {
            body["tools"] = tool_specs();
        }
        if *effort && let Some(e) = &ai.effort {
            body["reasoning_effort"] = Value::from(e.as_str());
        }
        let resp = ai
            .client
            .post_chat(&body, REQUEST_TIMEOUT)
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let raw = resp.text().await.unwrap_or_default();
        let lower = raw.to_ascii_lowercase();
        if status.as_u16() == 400 {
            if *effort && (lower.contains("reasoning") || lower.contains("effort")) {
                *effort = false;
                continue;
            }
            if *tools && (lower.contains("tool") || lower.contains("function")) {
                *tools = false;
                continue;
            }
        }
        return Err(format!(
            "模型返回错误 (HTTP {}): {}",
            status.as_u16(),
            extract_upstream_error(&raw)
        ));
    }
    Err("多次兼容重试后仍调用失败".to_owned())
}

/// Reads a streamed response into the draft and the tool calls.
async fn read_stream(
    resp: reqwest::Response,
    draft: &mut Draft<'_>,
    cancel: &AtomicBool,
) -> Result<Round, String> {
    let mut round = Round::default();
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    'read: while let Some(chunk) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        buf.extend_from_slice(&chunk.map_err(|e| format!("读取模型响应失败：{e}"))?);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                break 'read;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = event.get("error") {
                return Err(format!(
                    "模型返回错误：{}",
                    extract_upstream_error(&json!({ "error": err }).to_string())
                ));
            }
            let Some(delta) = event.pointer("/choices/0/delta") else {
                continue;
            };
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                round.text.push_str(text);
                draft.push(text).await?;
            }
            for call in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .unwrap_or(round.calls.len().saturating_sub(1));
                if round.calls.len() <= index {
                    round.calls.resize_with(index + 1, ToolCall::default);
                }
                let slot = &mut round.calls[index];
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    id.clone_into(&mut slot.id);
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    slot.name.push_str(name);
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    slot.args.push_str(args);
                }
            }
        }
    }
    round.calls.retain(|c| !c.name.is_empty());
    Ok(round)
}

/// Runs a tool; returns what the model gets back, and adds a line to `used` when the tool
/// passed data to the model.
async fn run_tool(out: &WebOut, call: &ToolCall, used: &mut Vec<String>) -> String {
    let args: Value = serde_json::from_str(&call.args).unwrap_or_else(|_| json!({}));
    let wrapped = Out::Web(out.clone());
    let limit = |default: usize| {
        args.get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(default)
    };
    match call.name.as_str() {
        "search_titles" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if query.trim().is_empty() {
                return "缺少片名".to_owned();
            }
            match flow::search_titles(&wrapped, query).await {
                Ok(hits) if hits.is_empty() => "没有找到，已告诉用户".to_owned(),
                Ok(hits) => {
                    let list: Vec<String> = hits
                        .iter()
                        .map(|h| {
                            format!(
                                "{}{}（{}，TMDb {}）",
                                h.title,
                                h.year.map(|y| format!(" ({y})")).unwrap_or_default(),
                                h.kind,
                                h.tmdb_id
                            )
                        })
                        .collect();
                    format!("已以按钮列表展示给用户：{}", list.join("；"))
                }
                Err(err) => format!("搜索失败：{err}"),
            }
        }
        "recent_indexed" => match flow::recent(&wrapped).await {
            Ok(n) => format!("已展示最近入库的 {n} 部作品"),
            Err(err) => format!("读取失败：{err}"),
        },
        "download_tasks" => match flow::tasks(&wrapped).await {
            Ok(n) => format!("已展示 {n} 个下载任务"),
            Err(err) => format!("读取失败：{err}"),
        },
        "list_requests" => match request_cards::list(&wrapped).await {
            Ok(n) => format!("已展示 {n} 条待处理的求片"),
            Err(err) => format!("读取失败：{err}"),
        },
        "read_app_logs" => {
            let level = args
                .get("level")
                .and_then(Value::as_str)
                .filter(|l| matches!(*l, "error" | "warn" | "info" | "debug"))
                .unwrap_or("warn");
            let keyword = args.get("keyword").and_then(Value::as_str);
            let (text, n) = logs::app_logs(level, keyword, limit(60));
            used.push(format!("应用日志 {n} 条"));
            text
        }
        "read_emby_errors" => {
            let (text, n) = logs::emby_errors(limit(60));
            used.push(format!("Emby 请求 {n} 条"));
            text
        }
        "read_failed_jobs" => match logs::failed_jobs(&out.state).await {
            Ok((text, n)) => {
                used.push(format!("失败任务 {n} 条"));
                text
            }
            Err(err) => format!("读取失败：{err}"),
        },
        other => format!("没有名为 {other} 的工具"),
    }
}

/// Answers the latest user message of the session.
pub async fn answer(out: &WebOut, ai: &Ai, cancel: &AtomicBool) -> Result<(), String> {
    let mut messages = vec![json!({ "role": "system", "content": system_prompt() })];
    messages.extend(history(out).await?);
    let (mut tools, mut effort) = (true, ai.effort.is_some());
    let mut used: Vec<String> = Vec::new();
    let mut said = false;
    let mut ran_tools = false;
    for round_no in 0..MAX_ROUNDS {
        let resp = request(ai, &messages, &mut tools, &mut effort).await?;
        let mut draft = Draft::new(out);
        let round = read_stream(resp, &mut draft, cancel).await;
        let stopped = cancel.load(Ordering::Relaxed);
        let meta = (!used.is_empty()).then(|| json!({ "read": used }));
        let round = match round {
            Ok(r) => r,
            Err(err) => {
                draft.finish(meta.as_ref(), "").await?;
                return Err(err);
            }
        };
        said |= draft
            .finish(meta.as_ref(), if stopped { "\n\n（已停止）" } else { "" })
            .await?;
        if stopped || round.calls.is_empty() || round_no + 1 == MAX_ROUNDS {
            break;
        }
        ran_tools = true;
        let calls: Vec<Value> = round
            .calls
            .iter()
            .enumerate()
            .map(|(n, c)| {
                json!({
                    "id": if c.id.is_empty() { format!("call_{n}") } else { c.id.clone() },
                    "type": "function",
                    "function": { "name": c.name, "arguments": if c.args.is_empty() { "{}" } else { &c.args } }
                })
            })
            .collect();
        messages.push(json!({
            "role": "assistant",
            "content": if round.text.is_empty() { Value::Null } else { Value::from(round.text.clone()) },
            "tool_calls": calls,
        }));
        for (n, call) in round.calls.iter().enumerate() {
            let result = run_tool(out, call, &mut used).await;
            let id = if call.id.is_empty() {
                format!("call_{n}")
            } else {
                call.id.clone()
            };
            messages.push(json!({ "role": "tool", "tool_call_id": id, "content": result }));
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
    }
    if !said && !ran_tools && !cancel.load(Ordering::Relaxed) {
        out.insert(
            "assistant",
            "markdown",
            "（模型没有返回内容）",
            None,
            "done",
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_blocks_are_hidden() {
        assert_eq!(visible("<think>嗯</think>\n答案"), "答案");
        assert_eq!(visible("前<think>还在想"), "前");
        assert_eq!(visible("普通回答"), "普通回答");
    }

    #[test]
    fn bot_html_becomes_text() {
        assert_eq!(
            html_to_text("<b>沙丘</b> &lt;2021&gt; <code>a&amp;b</code>"),
            "沙丘 <2021> a&b"
        );
        assert_eq!(
            html_to_text(
                "<h3>沙丘</h3><table bordered><tr><th>大小</th><td colspan=\"3\">80 GB</td></tr></table>"
            ),
            "沙丘\n大小 80 GB \n\n"
        );
    }

    #[test]
    fn tools_are_read_only() {
        let names: Vec<String> = tool_specs()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "search_titles",
                "recent_indexed",
                "download_tasks",
                "list_requests",
                "read_app_logs",
                "read_emby_errors",
                "read_failed_jobs"
            ]
        );
    }
}
