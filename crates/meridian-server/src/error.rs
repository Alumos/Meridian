//! RFC 9457 Problem Details error response mapping (`DOC-04` §1.1).

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use meridian_core::{AuthError, PresetError, VaultError};
use meridian_db::DbError;
use meridian_media::MediaError;
use meridian_plugin_host::PluginHostError;
use meridian_storage::{StorageError, drive_message};
use p115_core::P115Error;
use serde::Serialize;

/// RFC 9457 error payload returned by all `/api/v1/*` endpoints.
#[derive(Debug, Serialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub kind_uri: String,
    pub title: &'static str,
    pub status: u16,
    pub code: &'static str,
    pub detail: String,
    pub request_id: String,
}

/// Application error type mapped cleanly into RFC 9457 HTTP responses.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub slug: &'static str,
    pub title: &'static str,
    pub code: &'static str,
    pub detail: String,
    pub request_id: String,
}

impl ApiError {
    /// Builds a structured API error without leaking internal secrets or stack traces.
    #[must_use]
    pub fn new(
        status: StatusCode,
        slug: &'static str,
        title: &'static str,
        code: &'static str,
        detail: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self {
            status,
            slug,
            title,
            code,
            detail: detail.into(),
            request_id: request_id.into(),
        }
    }

    #[must_use]
    pub fn unauthorized(detail: impl Into<String>, request_id: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "身份验证失败",
            "UNAUTHORIZED",
            detail,
            request_id,
        )
    }

    #[must_use]
    pub fn forbidden(detail: impl Into<String>, request_id: impl Into<String>) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "权限不足",
            "FORBIDDEN",
            detail,
            request_id,
        )
    }

    #[must_use]
    pub fn bad_request(
        code: &'static str,
        detail: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "bad-request",
            "请求参数有误",
            code,
            detail,
            request_id,
        )
    }

    #[must_use]
    pub fn conflict(
        code: &'static str,
        detail: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "conflict",
            "状态冲突",
            code,
            detail,
            request_id,
        )
    }

    #[must_use]
    pub fn not_found(detail: impl Into<String>, request_id: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not-found",
            "资源不存在",
            "NOT_FOUND",
            detail,
            request_id,
        )
    }

    #[must_use]
    pub fn internal(request_id: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal-error",
            "服务内部异常",
            "INTERNAL_ERROR",
            "服务器处理请求时遇到内部错误，请查看服务端日志定位问题",
            request_id,
        )
    }

    /// Maps an authentication domain error into an RFC 9457 error.
    #[must_use]
    pub fn from_auth(err: &AuthError, request_id: &str) -> Self {
        match err {
            AuthError::InvalidUsername | AuthError::WeakPassword | AuthError::InvalidRole(_) => {
                Self::bad_request("INVALID_CREDENTIALS_INPUT", err.to_string(), request_id)
            }
            AuthError::HashFailed | AuthError::InvalidHash | AuthError::EntropyFailed => {
                tracing::error!(request_id, error = %err, "auth cryptographic failure");
                Self::internal(request_id)
            }
        }
    }

    /// Maps a preset error into an RFC 9457 error.
    #[must_use]
    pub fn from_preset(err: &PresetError, request_id: &str) -> Self {
        match err {
            PresetError::UnknownDomain(_) | PresetError::UnknownPresetId(_) => {
                Self::not_found(err.to_string(), request_id)
            }
            PresetError::InvalidInheritanceMode(_)
            | PresetError::DomainMismatch { .. }
            | PresetError::ValidationFailed(_) => {
                Self::bad_request("INVALID_PRESET_CONFIG", err.to_string(), request_id)
            }
        }
    }

    /// Maps a database repository error into an RFC 9457 error without leaking SQL details.
    #[must_use]
    pub fn from_db(err: &DbError, request_id: &str) -> Self {
        match err {
            DbError::Conflict(msg) => Self::conflict("RESOURCE_CONFLICT", msg, request_id),
            DbError::NotFound(msg) => Self::not_found(msg, request_id),
            DbError::Preset(preset_err) => Self::from_preset(preset_err, request_id),
            DbError::Vault(VaultError::InvalidMasterKey | VaultError::InvalidScope(_)) => {
                Self::bad_request("VAULT_INVALID_INPUT", err.to_string(), request_id)
            }
            DbError::Sqlx(sqlx_err) => {
                tracing::error!(request_id, error = %sqlx_err, "database query failure");
                Self::internal(request_id)
            }
            DbError::Migrate(mig_err) => {
                tracing::error!(request_id, error = %mig_err, "database migration failure");
                Self::internal(request_id)
            }
            DbError::Vault(VaultError::DecryptionFailed) => {
                tracing::error!(
                    request_id,
                    "secret vault failure: a stored credential does not match the current master key"
                );
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "vault-key-mismatch",
                    "凭据无法解密",
                    "VAULT_KEY_MISMATCH",
                    "已保存的凭据无法用当前主密钥解密，通常是 master.key 被替换或丢失。请把原来的 master.key 放回配置目录后重启；找不回时，重新扫码绑定 115 账号，并重新填写其他密钥。",
                    request_id,
                )
            }
            DbError::Vault(vault_err) => {
                tracing::error!(request_id, error = %vault_err, "secret vault failure");
                Self::internal(request_id)
            }
            DbError::Core(msg) => {
                tracing::error!(request_id, error = %msg, "core mapping failure");
                Self::internal(request_id)
            }
        }
    }

    /// Maps a unified storage pool or filesystem driver error into an RFC 9457 error.
    #[must_use]
    pub fn from_storage(err: &StorageError, request_id: &str) -> Self {
        match err {
            StorageError::AccountNotFound(_) | StorageError::NotFound(_) => {
                Self::not_found(err.to_string(), request_id)
            }
            StorageError::AccountDisabled => {
                Self::conflict("STORAGE_ACCOUNT_DISABLED", err.to_string(), request_id)
            }
            StorageError::MissingSecret | StorageError::InvalidCredential(_) => {
                Self::conflict("STORAGE_CREDENTIAL_INVALID", err.to_string(), request_id)
            }
            StorageError::InvalidPath(_) => {
                Self::bad_request("INVALID_FS_PATH", err.to_string(), request_id)
            }
            StorageError::InvalidInput(_) => {
                Self::bad_request("INVALID_INPUT", err.to_string(), request_id)
            }
            StorageError::PathOutsideSandbox => Self::forbidden(err.to_string(), request_id),
            StorageError::ProtectedRoot => {
                Self::conflict("PROTECTED_ROOT", err.to_string(), request_id)
            }
            StorageError::AlreadyExists(_) => {
                Self::conflict("ENTRY_ALREADY_EXISTS", err.to_string(), request_id)
            }
            StorageError::P115(p115_err) => Self::from_p115(p115_err, request_id),
            StorageError::Io(io_err) => match io_err.kind() {
                std::io::ErrorKind::NotFound => Self::not_found(err.to_string(), request_id),
                std::io::ErrorKind::PermissionDenied => {
                    Self::forbidden(err.to_string(), request_id)
                }
                std::io::ErrorKind::AlreadyExists => {
                    Self::conflict("ENTRY_ALREADY_EXISTS", err.to_string(), request_id)
                }
                _ => {
                    tracing::error!(request_id, error = %io_err, "local filesystem I/O failure");
                    Self::internal(request_id)
                }
            },
            StorageError::Db(db_err) => Self::from_db(db_err, request_id),
        }
    }

    /// Maps a `meridian-media` error into an RFC 9457 error without leaking API keys or SQL.
    #[must_use]
    pub fn from_media(err: &MediaError, request_id: &str) -> Self {
        match err {
            MediaError::InvalidRecognitionRule { .. } | MediaError::NamingTemplate(_) => {
                Self::bad_request(
                    "INVALID_MEDIA_RULE_OR_TEMPLATE",
                    err.to_string(),
                    request_id,
                )
            }
            MediaError::ScraperNotConfigured(_) => {
                Self::conflict("SCRAPER_NOT_CONFIGURED", err.to_string(), request_id)
            }
            MediaError::AiNotConfigured(_) => {
                Self::conflict("AI_NOT_CONFIGURED", err.to_string(), request_id)
            }
            MediaError::MetadataNotFound(_) | MediaError::ImageStore(_) => {
                Self::not_found(err.to_string(), request_id)
            }
            MediaError::SafetyBlocked(_)
            | MediaError::NoTargetFolder(_)
            | MediaError::WorkspaceAccountRemoved(_) => {
                Self::conflict("MEDIA_SAFETY_BLOCKED", err.to_string(), request_id)
            }
            MediaError::FfprobeNotFound => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ffprobe-unavailable",
                "流信息探测工具未就绪",
                "FFPROBE_UNAVAILABLE",
                err.to_string(),
                request_id,
            ),
            MediaError::ProbeUnsupported(_) => {
                Self::conflict("PROBE_UNSUPPORTED", err.to_string(), request_id)
            }
            MediaError::FfprobeFailed(detail) => Self::new(
                StatusCode::BAD_GATEWAY,
                "ffprobe-failed",
                "媒体流探测失败",
                "FFPROBE_FAILED",
                crate::probe_service::ffprobe_failure_reason(detail),
                request_id,
            ),
            MediaError::AiRequest(_) => Self::new(
                StatusCode::BAD_GATEWAY,
                "ai-upstream-error",
                "AI 辅助识别接口异常",
                "AI_UPSTREAM_ERROR",
                err.to_string(),
                request_id,
            ),
            MediaError::TmdbRequest(_) => Self::new(
                StatusCode::BAD_GATEWAY,
                "tmdb-upstream-error",
                "TMDb 接口调用异常",
                "TMDB_UPSTREAM_ERROR",
                err.to_string(),
                request_id,
            ),
            MediaError::MetadataRequest(_) => Self::new(
                StatusCode::BAD_GATEWAY,
                "metadata-upstream-error",
                "外部元数据接口调用异常",
                "METADATA_UPSTREAM_ERROR",
                err.to_string(),
                request_id,
            ),
            MediaError::Preset(preset_err) => Self::from_preset(preset_err, request_id),
            MediaError::Storage(storage_err) => Self::from_storage(storage_err, request_id),
            MediaError::P115(p115_err) => Self::from_p115(p115_err, request_id),
            MediaError::Db(db_err) => Self::from_db(db_err, request_id),
            MediaError::Io(io_err) => {
                tracing::error!(request_id, error = %io_err, "media filesystem I/O failure");
                Self::internal(request_id)
            }
        }
    }

    /// Maps a `meridian-plugin-host` sandbox or manifest error into an RFC 9457 error.
    #[must_use]
    pub fn from_plugin_host(err: &PluginHostError, request_id: &str) -> Self {
        match err {
            PluginHostError::NotFound(msg) => Self::not_found(msg, request_id),
            PluginHostError::Conflict(msg) => Self::conflict("PLUGIN_CONFLICT", msg, request_id),
            PluginHostError::Manifest(sdk_err) => {
                Self::bad_request("INVALID_PLUGIN_MANIFEST", sdk_err.to_string(), request_id)
            }
            PluginHostError::DomainDenied { .. } => Self::forbidden(err.to_string(), request_id),
            PluginHostError::FuelExhausted => Self::new(
                StatusCode::REQUEST_TIMEOUT,
                "plugin-fuel-exhausted",
                "插件沙箱触发燃料上限保护",
                "PLUGIN_FUEL_EXHAUSTED",
                err.to_string(),
                request_id,
            ),
            PluginHostError::Timeout => Self::new(
                StatusCode::GATEWAY_TIMEOUT,
                "plugin-timeout",
                "插件运行超时",
                "PLUGIN_TIMEOUT",
                err.to_string(),
                request_id,
            ),
            PluginHostError::Plugin { message, .. } => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "plugin-error",
                "插件返回错误",
                "PLUGIN_ERROR",
                message,
                request_id,
            ),
            PluginHostError::Runtime(msg) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "plugin-runtime-error",
                "插件运行异常",
                "PLUGIN_RUNTIME_ERROR",
                msg,
                request_id,
            ),
            PluginHostError::Db(db_err) => Self::from_db(db_err, request_id),
        }
    }

    fn from_p115(err: &P115Error, request_id: &str) -> Self {
        if let Some(message) = drive_message(err) {
            return Self::new(
                StatusCode::BAD_GATEWAY,
                "cloud-drive-error",
                "网盘返回错误",
                "CLOUD_DRIVE_ERROR",
                message,
                request_id,
            );
        }
        match err {
            P115Error::CircuitOpen { .. }
            | P115Error::RateLimited { .. }
            | P115Error::CaptchaRequired => Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "p115-risk-guard",
                "115 风控保护已触发",
                "P115_RISK_GUARD_OPEN",
                err.to_string(),
                request_id,
            ),
            P115Error::SessionExpired { .. } => Self::new(
                StatusCode::UNAUTHORIZED,
                "p115-session-expired",
                "115 凭据已失效",
                "P115_SESSION_EXPIRED",
                "当前 115 账号登录态已失效，请在存储池中重新扫码绑定",
                request_id,
            ),
            P115Error::DirectoryNotFound { .. } => Self::not_found(err.to_string(), request_id),
            P115Error::RootMoveForbidden => Self::conflict(
                "ROOT_ZERO_FORBIDDEN",
                "安全护栏已拦截：禁止将文件或目录直接移动/复制到 115 根目录（cid=0），请先选择子文件夹",
                request_id,
            ),
            P115Error::InvalidInput(msg) => {
                Self::bad_request("P115_INVALID_INPUT", msg.clone(), request_id)
            }
            P115Error::ApiError { code, message } if !message.trim().is_empty() => {
                tracing::warn!(request_id, code, message, "115 api rejected request");
                Self::new(
                    StatusCode::BAD_GATEWAY,
                    "p115-upstream-error",
                    "115 接口返回错误",
                    "P115_UPSTREAM_ERROR",
                    message.trim().to_owned(),
                    request_id,
                )
            }
            P115Error::ApiError { .. } | P115Error::Cipher(_) | P115Error::Transport(_) => {
                Self::new(
                    StatusCode::BAD_GATEWAY,
                    "p115-upstream-error",
                    "115 接口通信异常",
                    "P115_UPSTREAM_ERROR",
                    err.to_string(),
                    request_id,
                )
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ProblemDetails {
            kind_uri: format!("https://meridian.local/errors/{}", self.slug),
            title: self.title,
            status: self.status.as_u16(),
            code: self.code,
            detail: self.detail,
            request_id: self.request_id,
        };
        let mut resp = (self.status, Json(body)).into_response();
        if let Ok(val) = header::HeaderValue::from_str("application/problem+json") {
            resp.headers_mut().insert(header::CONTENT_TYPE, val);
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_master_key_mismatch_says_how_to_recover() {
        let err = ApiError::from_db(&DbError::Vault(VaultError::DecryptionFailed), "req");
        assert_eq!(err.code, "VAULT_KEY_MISMATCH");
        assert!(err.detail.contains("master.key"));
    }
}
