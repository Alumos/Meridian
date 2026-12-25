//! Bounded in-memory diagnostic ring buffers for application logs and sanitized Emby HTTP traces.
//!
//! Exposed to `SuperAdmin` callers via `GET/DELETE /api/v1/system/logs` so NAS operators can debug
//! Emby/Jellyfin client compatibility directly over HTTP without shell access.
//! All credentials (`api_key`, `token`, `password`, `authorization`, `cookie`, etc.) are redacted
//! before entering memory.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use time::OffsetDateTime;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

const MAX_APP_LOGS: usize = 500;
const MAX_EMBY_TRACES: usize = 500;
const MAX_FIELD_LEN: usize = 512;
const MAX_MESSAGE_LEN: usize = 1024;

/// A single structured application log record captured from `tracing`.
#[derive(Debug, Clone, Serialize)]
pub struct AppLogEntry {
    pub seq: u64,
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
}

/// A sanitized HTTP request/response trace for an Emby/Jellyfin endpoint.
#[derive(Debug, Clone, Serialize)]
pub struct EmbyTraceEntry {
    pub seq: u64,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub method: String,
    pub raw_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_path: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// The request's `Range` header: shows whether a seek came back to Meridian.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_preview: Option<String>,
    /// Summary of a playback report (position, pause state, event), see [`PlaybackTrace`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback: Option<String>,
}

/// Response extension set by playback report handlers; the trace middleware copies it into
/// [`EmbyTraceEntry::playback`] so seeks can be read from the position sequence.
#[derive(Debug, Clone)]
pub struct PlaybackTrace(pub String);

/// Input parameters for recording an Emby HTTP trace.
#[derive(Debug, Clone)]
pub struct NewEmbyTrace {
    pub request_id: Option<String>,
    pub method: String,
    pub raw_path: String,
    pub normalized_path: Option<String>,
    pub raw_query: Option<String>,
    pub client: Option<String>,
    pub device: Option<String>,
    pub user_agent: Option<String>,
    pub range: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    pub content_type: Option<String>,
    pub error_preview: Option<String>,
    pub playback: Option<String>,
}

/// Query filter for reading buffered logs & traces.
#[derive(Debug, Clone, Default)]
pub struct DiagLogFilter {
    pub limit: usize,
    pub since_seq: Option<u64>,
    pub status: Option<String>,
    pub path: Option<String>,
    pub client: Option<String>,
    pub level: Option<String>,
}

struct DiagStore {
    app_seq: AtomicU64,
    emby_seq: AtomicU64,
    app_logs: Mutex<VecDeque<AppLogEntry>>,
    emby_traces: Mutex<VecDeque<EmbyTraceEntry>>,
}

impl DiagStore {
    fn new() -> Self {
        Self {
            app_seq: AtomicU64::new(1),
            emby_seq: AtomicU64::new(1),
            app_logs: Mutex::new(VecDeque::with_capacity(MAX_APP_LOGS)),
            emby_traces: Mutex::new(VecDeque::with_capacity(MAX_EMBY_TRACES)),
        }
    }
}

fn store() -> &'static DiagStore {
    static STORE: OnceLock<DiagStore> = OnceLock::new();
    STORE.get_or_init(DiagStore::new)
}

fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn truncate_chars(s: &str, max: usize) -> String {
    crate::notifications::truncate_ellipsis(s, max)
}

/// Returns `true` when a query or tracing field key might carry credentials.
#[must_use]
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api_key"
            | "apikey"
            | "token"
            | "access_token"
            | "accesstoken"
            | "refresh_token"
            | "x-emby-token"
            | "x-mediabrowser-token"
            | "authorization"
            | "x-emby-authorization"
            | "cookie"
            | "set-cookie"
            | "pw"
            | "password"
            | "secret"
            | "master_key"
            | "uid"
            | "cid"
            | "seid"
            | "kid"
    ) || lower.contains("token")
        || lower.contains("password")
        || lower.contains("secret")
        || lower.contains("cookie")
}

/// Sanitizes a raw query string: keeps non-secret parameters (`ParentId`, `SeasonId`, `Fields`,
/// `Limit`, `IsMissing`, etc.) readable while replacing sensitive values with `[REDACTED]`.
#[must_use]
pub fn sanitize_query(raw_query: Option<&str>) -> String {
    let Some(raw) = raw_query.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            if is_sensitive_key(k) {
                parts.push(format!("{k}=[REDACTED]"));
            } else {
                parts.push(format!("{k}={}", truncate_chars(v, 160)));
            }
        } else {
            parts.push(pair.to_owned());
        }
    }
    truncate_chars(&parts.join("&"), MAX_FIELD_LEN)
}

/// Records an Emby HTTP request/response trace in the in-memory ring buffer.
pub fn record_emby_trace(input: NewEmbyTrace) {
    let s = store();
    let seq = s.emby_seq.fetch_add(1, Ordering::Relaxed);
    let entry = EmbyTraceEntry {
        seq,
        timestamp: now_rfc3339(),
        request_id: input.request_id,
        method: input.method,
        raw_path: truncate_chars(&input.raw_path, 256),
        normalized_path: input.normalized_path.map(|p| truncate_chars(&p, 256)),
        query: sanitize_query(input.raw_query.as_deref()),
        client: input.client.map(|c| truncate_chars(&c, 80)),
        device: input.device.map(|d| truncate_chars(&d, 80)),
        user_agent: input.user_agent.map(|ua| truncate_chars(&ua, 120)),
        range: input.range.map(|r| truncate_chars(&r, 80)),
        status: input.status,
        latency_ms: input.latency_ms,
        content_type: input.content_type.map(|ct| truncate_chars(&ct, 80)),
        error_preview: input
            .error_preview
            .map(|e| truncate_chars(&e, MAX_FIELD_LEN)),
        playback: input.playback.map(|p| truncate_chars(&p, 160)),
    };
    if let Ok(mut guard) = s.emby_traces.lock() {
        if guard.len() >= MAX_EMBY_TRACES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }
}

/// Records an application log entry in the in-memory ring buffer.
pub fn record_app_log(level: &str, target: &str, message: &str, fields: BTreeMap<String, String>) {
    let s = store();
    let seq = s.app_seq.fetch_add(1, Ordering::Relaxed);
    let entry = AppLogEntry {
        seq,
        timestamp: now_rfc3339(),
        level: level.to_owned(),
        target: target.to_owned(),
        message: truncate_chars(message, MAX_MESSAGE_LEN),
        fields,
    };
    if let Ok(mut guard) = s.app_logs.lock() {
        if guard.len() >= MAX_APP_LOGS {
            guard.pop_front();
        }
        guard.push_back(entry);
    }
}

/// Reads filtered Emby traces and the total buffered count.
#[must_use]
pub fn query_emby_traces(filter: &DiagLogFilter) -> (Vec<EmbyTraceEntry>, usize) {
    let Ok(guard) = store().emby_traces.lock() else {
        return (Vec::new(), 0);
    };
    let total = guard.len();
    let limit = filter.limit.clamp(1, MAX_EMBY_TRACES);
    let path_needle = filter.path.as_deref().map(str::to_ascii_lowercase);
    let client_needle = filter.client.as_deref().map(str::to_ascii_lowercase);

    let mut matched: Vec<EmbyTraceEntry> = guard
        .iter()
        .filter(|e| filter.since_seq.is_none_or(|seq| e.seq > seq))
        .filter(|e| matches_status_filter(e.status, filter.status.as_deref()))
        .filter(|e| {
            path_needle.as_deref().is_none_or(|needle| {
                e.raw_path.to_ascii_lowercase().contains(needle)
                    || e.normalized_path
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase().contains(needle))
            })
        })
        .filter(|e| {
            client_needle.as_deref().is_none_or(|needle| {
                e.client
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(needle))
                    || e.user_agent
                        .as_deref()
                        .is_some_and(|ua| ua.to_ascii_lowercase().contains(needle))
            })
        })
        .cloned()
        .collect();

    if matched.len() > limit {
        let drop_n = matched.len() - limit;
        matched.drain(..drop_n);
    }
    (matched, total)
}

/// Reads filtered application log entries and the total buffered count.
#[must_use]
pub fn query_app_logs(filter: &DiagLogFilter) -> (Vec<AppLogEntry>, usize) {
    let Ok(guard) = store().app_logs.lock() else {
        return (Vec::new(), 0);
    };
    let total = guard.len();
    let limit = filter.limit.clamp(1, MAX_APP_LOGS);
    let min_rank = filter.level.as_deref().map_or(0, level_rank);
    let path_needle = filter.path.as_deref().map(str::to_ascii_lowercase);

    let mut matched: Vec<AppLogEntry> = guard
        .iter()
        .filter(|e| filter.since_seq.is_none_or(|seq| e.seq > seq))
        .filter(|e| level_rank(&e.level) >= min_rank)
        .filter(|e| {
            path_needle.as_deref().is_none_or(|needle| {
                e.message.to_ascii_lowercase().contains(needle)
                    || e.target.to_ascii_lowercase().contains(needle)
                    || e.fields
                        .values()
                        .any(|v| v.to_ascii_lowercase().contains(needle))
            })
        })
        .cloned()
        .collect();

    if matched.len() > limit {
        let drop_n = matched.len() - limit;
        matched.drain(..drop_n);
    }
    (matched, total)
}

/// Clears both diagnostic ring buffers.
pub fn clear_all() {
    let s = store();
    if let Ok(mut guard) = s.emby_traces.lock() {
        guard.clear();
    }
    if let Ok(mut guard) = s.app_logs.lock() {
        guard.clear();
    }
}

fn matches_status_filter(status: u16, raw: Option<&str>) -> bool {
    let Some(f) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let lower = f.to_ascii_lowercase();
    match lower.as_str() {
        "error" | "err" => status >= 400,
        "2xx" => (200..300).contains(&status),
        "3xx" => (300..400).contains(&status),
        "4xx" => (400..500).contains(&status),
        "5xx" => status >= 500,
        other => other.parse::<u16>().map_or(true, |exact| status == exact),
    }
}

fn level_rank(level: &str) -> u8 {
    match level.trim().to_ascii_uppercase().as_str() {
        "ERROR" => 4,
        "WARN" => 3,
        "INFO" => 2,
        "DEBUG" => 1,
        _ => 0,
    }
}

/// `tracing_subscriber` layer that captures Meridian application events into [`DiagStore`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RingBufferLogLayer;

struct FieldCollector {
    message: String,
    fields: BTreeMap<String, String>,
}

impl FieldCollector {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: BTreeMap::new(),
        }
    }

    fn insert(&mut self, name: &str, value: String) {
        if name == "message" {
            self.message = value;
        } else if is_sensitive_key(name) {
            self.fields.insert(name.to_owned(), "[REDACTED]".to_owned());
        } else {
            self.fields
                .insert(name.to_owned(), truncate_chars(&value, MAX_FIELD_LEN));
        }
    }
}

impl Visit for FieldCollector {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field.name(), value.to_owned());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field.name(), value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field.name(), value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field.name(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field.name(), format!("{value:?}"));
    }
}

impl<S: Subscriber> Layer<S> for RingBufferLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let target = meta.target();
        // Only retain Meridian and tower_http events so third-party noise does not evict diagnostics.
        if !target.starts_with("meridian") && !target.starts_with("tower_http") {
            return;
        }
        let mut collector = FieldCollector::new();
        event.record(&mut collector);
        record_app_log(
            meta.level().as_str(),
            target,
            &collector.message,
            collector.fields,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_sensitive_query_params_while_keeping_debug_params() {
        let out = sanitize_query(Some(
            "UserId=abc&SeasonId=s1&Fields=MediaSources,Overview&api_key=secret_tok&X-Emby-Token=tok2&Limit=50",
        ));
        assert!(out.contains("UserId=abc"));
        assert!(out.contains("SeasonId=s1"));
        assert!(out.contains("Fields=MediaSources,Overview"));
        assert!(out.contains("Limit=50"));
        assert!(out.contains("api_key=[REDACTED]"));
        assert!(out.contains("X-Emby-Token=[REDACTED]"));
        assert!(!out.contains("secret_tok"));
        assert!(!out.contains("tok2"));
    }

    #[test]
    fn status_and_level_filters_work() {
        assert!(matches_status_filter(404, Some("error")));
        assert!(matches_status_filter(500, Some("error")));
        assert!(!matches_status_filter(200, Some("error")));
        assert!(matches_status_filter(404, Some("4xx")));
        assert!(matches_status_filter(404, Some("404")));
        assert!(!matches_status_filter(400, Some("404")));
        assert!(level_rank("ERROR") > level_rank("WARN"));
        assert!(level_rank("WARN") > level_rank("INFO"));
    }
}
