//! Unified error types for `meridian-media` recognition, scraping, probing, image caching, and organization.

use meridian_core::PresetError;
use meridian_db::DbError;
use meridian_storage::{StorageError, drive_message};
use thiserror::Error;

/// Domain error returned across all `meridian-media` engines.
#[derive(Debug, Error)]
pub enum MediaError {
    #[error("无效的自定义识别规则（{pattern}）：{reason}")]
    InvalidRecognitionRule { pattern: String, reason: String },

    #[error("刮削配置缺失或无效：{0}")]
    ScraperNotConfigured(String),

    #[error("AI 识别配置缺失或无效：{0}")]
    AiNotConfigured(String),

    #[error("AI 接口调用失败：{0}")]
    AiRequest(String),

    #[error("TMDb 接口调用失败：{0}")]
    TmdbRequest(String),

    #[error("外部元数据接口调用失败：{0}")]
    MetadataRequest(String),

    #[error("媒体元数据未找到：{0}")]
    MetadataNotFound(String),

    #[error("图片缓存处理失败：{0}")]
    ImageStore(String),

    #[error("系统未检测到 ffprobe 可执行文件，当前环境已跳过流探测")]
    FfprobeNotFound,

    #[error("ffprobe 探测超时或执行失败：{0}")]
    FfprobeFailed(String),

    #[error("{0}")]
    ProbeUnsupported(String),

    #[error("命名模板渲染失败：{0}")]
    NamingTemplate(String),

    #[error("整理执行被安全策略拦截：{0}")]
    SafetyBlocked(String),

    #[error(transparent)]
    WorkspaceAccountRemoved(meridian_db::WorkspaceAccountRemoved),

    /// No folder to move organized files into; names the drive and where to choose one.
    #[error("{0}")]
    NoTargetFolder(String),

    #[error("预设求值失败：{0}")]
    Preset(#[from] PresetError),

    #[error("存储层操作失败：{0}")]
    Storage(#[from] StorageError),

    #[error("{}", drive_message(.0).map_or_else(|| format!("115 接口错误：{}", .0), str::to_owned))]
    P115(#[from] p115_core::P115Error),

    #[error("数据库操作失败：{0}")]
    Db(#[from] DbError),

    #[error("本地文件 I/O 失败：{0}")]
    Io(#[from] std::io::Error),
}

impl MediaError {
    /// The 115 link or CDN failed rather than the file: connection reset or refused, timeout,
    /// HTTP 403/404/5xx, a cut-off read. Worth retrying with a new link, never a verdict on the file.
    #[must_use]
    pub fn is_transient_link_error(&self) -> bool {
        const NEEDLES: [&str; 13] = [
            "connection reset",
            "connection refused",
            "error in the pull function",
            "broken pipe",
            "timed out",
            "硬超时",
            "403 forbidden",
            "404 not found",
            "server returned 5",
            "end of file",
            "i/o error",
            "上游拒绝",
            "原盘读取中断",
        ];
        let detail = match self {
            Self::FfprobeFailed(detail) | Self::SafetyBlocked(detail) => {
                detail.to_ascii_lowercase()
            }
            _ => return false,
        };
        NEEDLES.iter().any(|needle| detail.contains(needle))
    }

    /// A share-specific failure does not mean the account or other shares are unhealthy.
    #[must_use]
    pub fn is_share_unavailable(&self) -> bool {
        match self {
            Self::SafetyBlocked(message) => message.contains("分享"),
            Self::P115(p115_core::P115Error::ApiError { code, message })
            | Self::Storage(StorageError::P115(p115_core::P115Error::ApiError { code, message })) => {
                matches!(
                    code,
                    4_100_008
                        | 4_100_010
                        | 4_100_012
                        | 4_100_018
                        | 4_100_024
                        | 4_100_026
                        | 4_100_028
                        | 4_100_029
                ) || message.contains("分享")
                    || message.contains("访问码")
            }
            _ => false,
        }
    }

    /// `true` when 115 pushed back (rate limit, captcha, open circuit): callers should stop
    /// issuing further 115 requests for now instead of moving on to the next file.
    #[must_use]
    pub const fn is_risk_signal(&self) -> bool {
        match self {
            Self::P115(err) | Self::Storage(StorageError::P115(err)) => err.is_risk_signal(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdn_resets_are_transient_but_bad_files_are_not() {
        let reset = MediaError::FfprobeFailed(
            "ffprobe 退出码 Some(1): [tls @ 0x7f0c] Error in the pull function. | IO error: Connection reset by peer".to_owned(),
        );
        assert!(reset.is_transient_link_error());
        let bad = MediaError::FfprobeFailed(
            "ffprobe 退出码 Some(1): moov atom not found | Invalid data found when processing input".to_owned(),
        );
        assert!(!bad.is_transient_link_error());
        assert!(!MediaError::ProbeUnsupported("ISO".to_owned()).is_transient_link_error());
        assert!(
            MediaError::FfprobeFailed("ISO 原盘读取中断：range body failed".to_owned())
                .is_transient_link_error()
        );
    }
    use p115_core::P115Error;

    #[test]
    fn unavailable_shares_are_not_account_risk_errors() {
        let expired = MediaError::P115(P115Error::ApiError {
            code: 4_100_026,
            message: String::new(),
        });
        assert!(expired.is_share_unavailable());
        assert!(!expired.is_risk_signal());
        let limited = MediaError::Storage(StorageError::P115(P115Error::RateLimited {
            status: 429,
            retry_after_sec: None,
        }));
        assert!(!limited.is_share_unavailable());
        assert!(limited.is_risk_signal());
    }
}
