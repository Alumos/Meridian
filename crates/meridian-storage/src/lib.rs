//! Unified storage pool, `115` cloud filesystem bridge, and sandboxed local volume manager.

pub mod drive;
pub mod error;
pub mod guard;
pub mod local_fs;
pub mod p115_fs;
pub mod playback_pool;
pub mod pool;
pub mod types;

pub use ::p115_fs::{UploadProgress, UploadResult, UploadStage};
pub use drive::{
    CloudClient, DriveAccount, DriveClient, DriveEntry, DriveError, DriveErrorKind, DriveHost,
    DriveLink, DrivePage, DriveSharePage, drive_message,
};
pub use error::StorageError;
pub use guard::ProtectedCidSet;
pub use local_fs::LocalFsService;
pub use p115_client::ShareExpiry;
pub use p115_fs::{P115FsService, resolve_share_identity};
pub use playback_pool::{
    AccountTelemetry, PlaybackTelemetry, PoolCandidateStats, PoolGate, RankedCandidate,
    SHARED_CLIENT_PREFIX, estimate_served_bytes, owner_affinity, pool_gate, pool_score,
    rank_candidates,
};
pub use pool::{RelayTarget, ShareStatus, StoragePool};
pub use types::{
    AccountProbeReport, FsBreadcrumb, FsEntry, FsListPage, FsSourceType, LocalRootInfo,
    RecycleListEntry, RecycleListPage, RecycleRestoreReport, ShareEntry, ShareListPage,
};
