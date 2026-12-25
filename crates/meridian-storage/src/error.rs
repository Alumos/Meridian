//! Error types returned by `meridian-storage` account pool and dual file system drivers.

use meridian_db::DbError;
use p115_core::P115Error;
use thiserror::Error;

use crate::drive::drive_message;

/// Unified storage driver and pool error.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("未找到存储账号：{0}")]
    AccountNotFound(String),

    #[error("存储账号当前已停用，请先启用")]
    AccountDisabled,

    #[error("存储账号缺少关联凭据")]
    MissingSecret,

    #[error("115 凭据格式无效或已损坏：{0}")]
    InvalidCredential(String),

    #[error("非法路径或名称：{0}")]
    InvalidPath(String),

    #[error("{0}")]
    InvalidInput(String),

    #[error("安全策略拦截：路径超出已授权挂载根目录范围")]
    PathOutsideSandbox,

    #[error("安全策略拦截：不允许删除、重命名或移动挂载根目录本身")]
    ProtectedRoot,

    #[error("目标文件或目录不存在：{0}")]
    NotFound(String),

    #[error("目标位置已存在同名文件或目录：{0}")]
    AlreadyExists(String),

    #[error("{}", drive_message(.0).map_or_else(|| format!("115 网盘接口错误：{}", .0), str::to_owned))]
    P115(#[from] P115Error),

    #[error("本地文件系统错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("数据库读写错误：{0}")]
    Db(#[from] DbError),
}
