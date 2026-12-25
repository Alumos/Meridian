//! Read-only views of recent logs for the AI model, scrubbed before they leave the server.
//!
//! The ring buffers already redact secret fields and query parameters; this also masks IP
//! addresses, e-mail addresses and long token-like strings, and caps the size of the text.

use std::fmt::Write as _;

use meridian_db::AssistantRepo;

use crate::diag_logs::{DiagLogFilter, query_app_logs, query_emby_traces};
use crate::state::AppState;

/// Longest log line passed on, in characters.
const MAX_LINE_CHARS: usize = 300;
/// Longest text one tool call returns, in characters.
const MAX_TEXT_CHARS: usize = 24_000;
/// Most entries one tool call returns.
pub const MAX_ENTRIES: usize = 120;

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/')
}

/// Masks IPv4 addresses, e-mail addresses and token-like runs of 32 or more characters.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !is_token_char(chars[i]) && chars[i] != '.' && chars[i] != '@' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (is_token_char(chars[i]) || chars[i] == '.' || chars[i] == '@') {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        out.push_str(&redact_word(&word));
    }
    out
}

fn redact_word(word: &str) -> String {
    if word.contains('@') && word.contains('.') {
        return "[邮箱]".to_owned();
    }
    let trimmed = word.trim_end_matches('.');
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
    {
        return format!("x.x.x.x{}", &word[trimmed.len()..]);
    }
    let longest_run = word.split(['.', '/']).map(str::len).max().unwrap_or(0);
    if longest_run >= 32 {
        return "[已隐藏]".to_owned();
    }
    word.to_owned()
}

fn line(text: &str) -> String {
    let flat = text.replace(['\n', '\r'], " ");
    let clipped: String = flat.chars().take(MAX_LINE_CHARS).collect();
    redact(&clipped)
}

fn cap(mut text: String) -> String {
    if text.chars().count() > MAX_TEXT_CHARS {
        text = text.chars().take(MAX_TEXT_CHARS).collect();
        text.push_str("\n…（已截断）");
    }
    text
}

/// Recent application logs at `level` or above, optionally containing `keyword`.
/// Returns the text and how many entries it holds.
#[must_use]
pub fn app_logs(level: &str, keyword: Option<&str>, limit: usize) -> (String, usize) {
    let (entries, buffered) = query_app_logs(&DiagLogFilter {
        limit: limit.clamp(1, MAX_ENTRIES),
        level: Some(level.to_owned()),
        path: keyword
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_owned),
        ..DiagLogFilter::default()
    });
    if entries.is_empty() {
        return (
            format!("没有匹配的应用日志（内存中共缓存 {buffered} 条，重启后清空）"),
            0,
        );
    }
    let mut text = format!(
        "应用日志 {} 条（内存中共缓存 {buffered} 条，旧的在前）：\n",
        entries.len()
    );
    for e in &entries {
        let mut row = format!("{} {} {} {}", e.timestamp, e.level, e.target, e.message);
        for (k, v) in &e.fields {
            let _ = write!(row, " {k}={v}");
        }
        text.push_str(&line(&row));
        text.push('\n');
    }
    (cap(text), entries.len())
}

/// Recent failed Emby/Jellyfin requests (HTTP 4xx/5xx).
#[must_use]
pub fn emby_errors(limit: usize) -> (String, usize) {
    let (entries, _) = query_emby_traces(&DiagLogFilter {
        limit: limit.clamp(1, MAX_ENTRIES),
        status: Some("error".to_owned()),
        ..DiagLogFilter::default()
    });
    if entries.is_empty() {
        return ("最近没有失败的 Emby/Jellyfin 请求".to_owned(), 0);
    }
    let mut text = format!(
        "失败的 Emby/Jellyfin 请求 {} 条（旧的在前）：\n",
        entries.len()
    );
    for e in &entries {
        let row = format!(
            "{} {} {} {} {}ms client={} {}",
            e.timestamp,
            e.status,
            e.method,
            e.normalized_path.as_deref().unwrap_or(&e.raw_path),
            e.latency_ms,
            e.client.as_deref().unwrap_or("-"),
            e.error_preview.as_deref().unwrap_or_default()
        );
        text.push_str(&line(&row));
        text.push('\n');
    }
    (cap(text), entries.len())
}

/// Background jobs that failed in the last day.
pub async fn failed_jobs(state: &AppState) -> Result<(String, usize), String> {
    let rows = AssistantRepo::recent_failed_jobs(state.db.pool(), 24, 30)
        .await
        .map_err(|e| e.to_string())?;
    if rows.is_empty() {
        return Ok(("最近 24 小时没有失败的后台任务".to_owned(), 0));
    }
    let mut text = format!(
        "最近 24 小时失败的后台任务 {} 条（新的在前）：\n",
        rows.len()
    );
    for r in &rows {
        let at = r
            .updated_at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let row = format!(
            "{at} {} {} 第{}次 {}",
            r.topic,
            r.status,
            r.attempts,
            r.last_error.as_deref().unwrap_or("-")
        );
        text.push_str(&line(&row));
        text.push('\n');
    }
    Ok((cap(text), rows.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_values_are_masked() {
        let out = redact(
            "连接 192.168.1.20:8096 失败，用户 me@example.com，token=abcdefghijklmnopqrstuvwxyz0123456789 版本 1.2.3",
        );
        assert!(out.contains("x.x.x.x:8096"), "{out}");
        assert!(out.contains("[邮箱]"), "{out}");
        assert!(out.contains("token=[已隐藏]"), "{out}");
        assert!(out.contains("版本 1.2.3"), "{out}");
        assert!(!out.contains("192.168"));
    }

    #[test]
    fn lines_are_flattened_and_clipped() {
        let long = format!("a\nb{}", "c".repeat(400));
        let out = line(&long);
        assert!(!out.contains('\n'));
        assert!(out.chars().count() <= MAX_LINE_CHARS);
    }
}
