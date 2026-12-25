//! Error definitions for `meridian-plugin-host`.

use meridian_db::DbError;
use meridian_plugin_sdk::SdkError;
use thiserror::Error;

/// Errors raised during plugin loading, sandboxing, domain policy enforcement, or DB persistence.
#[derive(Debug, Error)]
pub enum PluginHostError {
    #[error("插件包或实例不存在: {0}")]
    NotFound(String),

    #[error("插件配置或操作冲突: {0}")]
    Conflict(String),

    #[error("插件权限清单校验失败: {0}")]
    Manifest(#[from] SdkError),

    #[error("安全沙箱拦截：域名 `{host}` 未获得管理员白名单授权")]
    DomainDenied { host: String },

    #[error("Wasmtime 沙箱燃料耗尽（已强制熔断以防死循环）")]
    FuelExhausted,

    #[error("插件运行超时")]
    Timeout,

    #[error("{message}")]
    Plugin {
        code: String,
        message: String,
        retryable: bool,
    },

    #[error("Wasmtime 沙箱执行失败: {0}")]
    Runtime(String),

    #[error("数据库操作失败: {0}")]
    Db(#[from] DbError),
}
