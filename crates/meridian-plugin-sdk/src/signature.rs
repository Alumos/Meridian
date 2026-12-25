//! `Ed25519` plugin package signature verification and verification trust tiers (`DOC-05` §4.3).

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::SdkError;

/// Three-tier package trust classification stored in `plugin_packages.ed25519_sig_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    Official,
    CommunityVerified,
    UnsignedDev,
}

impl SignatureStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::CommunityVerified => "community_verified",
            Self::UnsignedDev => "unsigned_dev",
        }
    }
}

/// Verifies an `Ed25519` signature over a package payload/manifest digest.
pub fn verify_ed25519_signature(
    pubkey_bytes: &[u8; 32],
    payload: &[u8],
    signature_bytes: &[u8; 64],
) -> Result<(), SdkError> {
    let verifying_key = VerifyingKey::from_bytes(pubkey_bytes)
        .map_err(|err| SdkError::InvalidSignature(format!("无效的 Ed25519 公钥：{err}")))?;
    let signature = Signature::from_bytes(signature_bytes);
    verifying_key
        .verify_strict(payload, &signature)
        .map_err(|err| SdkError::InvalidSignature(format!("Ed25519 签名校验失败：{err}")))
}
