//! Core configuration, Argon2id authentication, AES-256-GCM Secret Vault,
//! and `DOC-01B` official presets / RFC 7396 evaluator for Meridian.

pub mod auth;
pub mod config;
pub mod outbound;
pub mod playback_token;
pub mod presets;
pub mod vault;

pub use auth::{
    AuthError, TokenKind, UserRole, generate_session_token, hash_password, hash_token,
    validate_password, validate_username, verify_dummy_password, verify_password,
};
pub use config::{
    AppConfig, CLOUD_WORKSPACE_SETTINGS_KEY, CacheMode, CloudWorkspaceConfig, StoragePathsConfig,
    normalize_strm_base_url,
};
pub use playback_token::{
    PlaybackTokenClaims, PlaybackTokenError, encode_url_path_segment, sign_playback_token,
    sign_strm_token, verify_playback_token, verify_strm_token,
};
pub use presets::{
    DeliveryMode, DerivedLibrarySpec, InheritanceMode, LibraryDeliveryMode, MediaSource,
    OfficialPreset, PresetBindingSpec, PresetDomain, PresetError, RecommendedScenarioBundle,
    derive_libraries_from_classify_config, evaluate_effective_config, find_official_preset,
    official_preset_catalog, official_presets_for_domain, recommend_presets_for_scenario,
    scenario_matrix,
};
pub use vault::{
    EncryptedSecret, MasterKey, MasterKeySource, PassphraseCiphertext, SecretPlaintext,
    SecretScope, SecretVault, VaultError, decrypt_with_passphrase, encrypt_with_passphrase,
};
