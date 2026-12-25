//! Shared paging, batch-delete and cleanup shapes for record lists (task queue, organize logs).

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::error::ApiError;

const MAX_PAGE_SIZE: i64 = 100;
const MAX_DELETE_IDS: usize = 500;
const MAX_CLEANUP_DAYS: u32 = 3650;

/// `page` (1-based) and `page_size`; list queries carry these two fields themselves (not via
/// `#[serde(flatten)]`, which breaks numeric fields in query strings) and build this.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct PageQuery {
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

#[must_use]
pub const fn default_page() -> i64 {
    1
}

#[must_use]
pub const fn default_page_size() -> i64 {
    20
}

impl PageQuery {
    /// Clamped `(page, page_size, offset)`.
    #[must_use]
    pub fn resolve(self) -> (i64, i64, i64) {
        let size = self.page_size.clamp(1, MAX_PAGE_SIZE);
        let page = self.page.max(1);
        (page, size, (page - 1) * size)
    }
}

/// Body of `POST …/batch/delete`.
#[derive(Debug, Deserialize)]
pub struct DeleteRecordsRequest {
    pub ids: Vec<Uuid>,
}

/// Result of a batch delete: rows removed and ids left alone.
#[derive(Debug, Serialize)]
pub struct DeleteRecordsResponse {
    pub deleted: u64,
    pub skipped: u64,
}

impl DeleteRecordsResponse {
    #[must_use]
    pub fn from_counts(requested: usize, deleted: u64) -> Self {
        Self {
            deleted,
            skipped: (requested as u64).saturating_sub(deleted),
        }
    }
}

/// Splits a comma-separated query filter (e.g. `status=failed,dead_letter`) into trimmed tokens.
#[must_use]
pub fn parse_status_filter(raw: Option<&str>) -> Vec<&str> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Body of `POST …/cleanup`: statuses to clear (empty = every allowed one), an optional age,
/// and `dry_run` to only count.
#[derive(Debug, Deserialize)]
pub struct CleanupRecordsRequest {
    #[serde(default)]
    pub statuses: Vec<String>,
    pub older_than_days: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

/// Matching (dry run) or deleted record count.
#[derive(Debug, Serialize)]
pub struct CleanupRecordsResponse {
    pub count: u64,
    pub dry_run: bool,
}

/// Deduplicated ids, 1 to [`MAX_DELETE_IDS`] of them.
pub fn delete_ids(ids: Vec<Uuid>, request_id: &str) -> Result<Vec<Uuid>, ApiError> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<Uuid> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if ids.is_empty() || ids.len() > MAX_DELETE_IDS {
        return Err(ApiError::bad_request(
            "INVALID_BATCH",
            format!("一次需选择 1–{MAX_DELETE_IDS} 条记录"),
            request_id,
        ));
    }
    Ok(ids)
}

impl CleanupRecordsRequest {
    /// The statuses to clear, all within `allowed`, and the cut-off time.
    pub fn resolve(
        &self,
        allowed: &[&str],
        request_id: &str,
    ) -> Result<(Vec<String>, Option<OffsetDateTime>), ApiError> {
        let statuses: Vec<String> = if self.statuses.is_empty() {
            allowed.iter().map(|s| (*s).to_owned()).collect()
        } else {
            self.statuses.iter().map(|s| s.trim().to_owned()).collect()
        };
        if let Some(bad) = statuses.iter().find(|s| !allowed.contains(&s.as_str())) {
            return Err(ApiError::bad_request(
                "INVALID_STATUS",
                format!("状态 {bad} 不能清理，可清理：{}", allowed.join("、")),
                request_id,
            ));
        }
        let before = match self.older_than_days {
            None | Some(0) => None,
            Some(d) if d <= MAX_CLEANUP_DAYS => {
                Some(OffsetDateTime::now_utc() - Duration::days(i64::from(d)))
            }
            Some(_) => {
                return Err(ApiError::bad_request(
                    "INVALID_AGE",
                    format!("天数需在 0 到 {MAX_CLEANUP_DAYS} 之间"),
                    request_id,
                ));
            }
        };
        Ok((statuses, before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_query_clamps() {
        let q = PageQuery {
            page: 0,
            page_size: 1000,
        };
        assert_eq!(q.resolve(), (1, 100, 0));
        let q = PageQuery {
            page: 3,
            page_size: 20,
        };
        assert_eq!(q.resolve(), (3, 20, 40));
    }

    #[test]
    fn cleanup_rejects_statuses_outside_allowed() {
        let req = CleanupRecordsRequest {
            statuses: vec!["running".to_owned()],
            older_than_days: None,
            dry_run: true,
        };
        assert!(req.resolve(&["succeeded"], "r").is_err());
        let all = CleanupRecordsRequest {
            statuses: Vec::new(),
            older_than_days: Some(7),
            dry_run: true,
        };
        let (statuses, before) = all.resolve(&["succeeded", "dead_letter"], "r").unwrap();
        assert_eq!(statuses, ["succeeded", "dead_letter"]);
        assert!(before.is_some());
    }
}
