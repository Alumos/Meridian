//! Domain-separated HMAC-SHA256 playback tokens for `/play/{token}/{filename}` (`DOC-04` §4.1).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::vault::SecretVault;

const PLAY_TOKEN_PREFIX: &str = "pt1";
const PLAY_TOKEN_DOMAIN: &str = "meridian:play-token:v1";

const STRM_TOKEN_PREFIX: &str = "st1";
const STRM_TOKEN_DOMAIN: &str = "meridian:strm-token:v1";

/// Verification errors returned by [`verify_playback_token`] and [`verify_strm_token`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlaybackTokenError {
    #[error("播放链接签名格式无效")]
    InvalidFormat,

    #[error("播放链接签名校验失败")]
    InvalidSignature,

    #[error("播放链接已过期，请重新刷新播放会话")]
    Expired,

    #[error("播放令牌载荷无效")]
    InvalidPayload,
}

/// Claims encoded in a short-lived `pt1.*` Web Cinema playback URL token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackTokenClaims {
    #[serde(rename = "u")]
    pub user_id: Uuid,
    #[serde(rename = "f")]
    pub media_file_id: Uuid,
    #[serde(rename = "e")]
    pub exp_unix: i64,
}

/// Signs an opaque `pt1.<b64_claims>.<b64_mac>` URL token valid until `now_unix + ttl_secs`.
#[must_use]
pub fn sign_playback_token(
    vault: &SecretVault,
    user_id: Uuid,
    media_file_id: Uuid,
    now_unix: i64,
    ttl_secs: i64,
) -> String {
    let claims = PlaybackTokenClaims {
        user_id,
        media_file_id,
        exp_unix: now_unix.saturating_add(ttl_secs.max(1)),
    };
    let payload_bytes = serde_json::to_vec(&claims).unwrap_or_default();
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_bytes);
    let mac = vault.sign_scoped_mac(PLAY_TOKEN_DOMAIN, payload_b64.as_bytes());
    let mac_b64 = URL_SAFE_NO_PAD.encode(mac);
    format!("{PLAY_TOKEN_PREFIX}.{payload_b64}.{mac_b64}")
}

fn verify_signed_token<'a>(
    vault: &SecretVault,
    token: &'a str,
    expected_prefix: &str,
    domain: &str,
) -> Result<&'a str, PlaybackTokenError> {
    let mut parts = token.split('.');
    let prefix = parts.next().ok_or(PlaybackTokenError::InvalidFormat)?;
    let payload = parts.next().ok_or(PlaybackTokenError::InvalidFormat)?;
    let mac_b64 = parts.next().ok_or(PlaybackTokenError::InvalidFormat)?;
    if parts.next().is_some() || prefix != expected_prefix {
        return Err(PlaybackTokenError::InvalidFormat);
    }

    let expected_mac = URL_SAFE_NO_PAD
        .decode(mac_b64)
        .map_err(|_| PlaybackTokenError::InvalidFormat)?;
    if !vault.verify_scoped_mac(domain, payload.as_bytes(), &expected_mac) {
        return Err(PlaybackTokenError::InvalidSignature);
    }
    Ok(payload)
}

/// Verifies a `pt1.*` playback URL token against `vault` and `now_unix`.
pub fn verify_playback_token(
    vault: &SecretVault,
    token: &str,
    now_unix: i64,
) -> Result<PlaybackTokenClaims, PlaybackTokenError> {
    let payload_b64 = verify_signed_token(vault, token, PLAY_TOKEN_PREFIX, PLAY_TOKEN_DOMAIN)?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| PlaybackTokenError::InvalidPayload)?;
    let claims: PlaybackTokenClaims =
        serde_json::from_slice(&payload_bytes).map_err(|_| PlaybackTokenError::InvalidPayload)?;

    if claims.exp_unix < now_unix {
        return Err(PlaybackTokenError::Expired);
    }

    Ok(claims)
}

/// Signs a persistent `st1.<media_file_id_hex>.<b64_mac>` token for optional disk `.strm` files.
#[must_use]
pub fn sign_strm_token(vault: &SecretVault, media_file_id: Uuid) -> String {
    let id_hex = media_file_id.simple().to_string();
    let mac = vault.sign_scoped_mac(STRM_TOKEN_DOMAIN, id_hex.as_bytes());
    let mac_b64 = URL_SAFE_NO_PAD.encode(mac);
    format!("{STRM_TOKEN_PREFIX}.{id_hex}.{mac_b64}")
}

/// Verifies a persistent `st1.*` token from a `.strm` projection and returns `media_file_id`.
pub fn verify_strm_token(vault: &SecretVault, token: &str) -> Result<Uuid, PlaybackTokenError> {
    let id_hex = verify_signed_token(vault, token, STRM_TOKEN_PREFIX, STRM_TOKEN_DOMAIN)?;
    Uuid::parse_str(id_hex).map_err(|_| PlaybackTokenError::InvalidPayload)
}

/// Percent-encodes a single filename path segment for `/play/{token}/{filename}` URLs per RFC 3986.
#[must_use]
pub fn encode_url_path_segment(segment: &str) -> String {
    use std::fmt::Write as _;

    let trimmed = segment.trim();
    let fallback = if trimmed.is_empty() {
        "media.mkv"
    } else {
        trimmed
    };
    let mut out = String::with_capacity(fallback.len() + 16);
    for byte in fallback.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(char::from(*byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::MasterKey;

    fn test_vault(fill: &str) -> SecretVault {
        SecretVault::new(MasterKey::parse(&fill.repeat(32)).expect("valid master key"))
    }

    #[test]
    fn playback_token_roundtrip_expiry_and_tamper_protection() {
        let vault = test_vault("cd");
        let uid = Uuid::now_v7();
        let fid = Uuid::now_v7();
        let now = 1_764_000_000_i64;

        let token = sign_playback_token(&vault, uid, fid, now, 3600);
        let claims = verify_playback_token(&vault, &token, now + 60).expect("valid token");
        assert_eq!(claims.user_id, uid);
        assert_eq!(claims.media_file_id, fid);
        assert_eq!(claims.exp_unix, now + 3600);

        // Expired token must fail.
        assert_eq!(
            verify_playback_token(&vault, &token, now + 3601),
            Err(PlaybackTokenError::Expired)
        );

        // Wrong signing key must fail signature check.
        let other_vault = test_vault("ef");
        assert_eq!(
            verify_playback_token(&other_vault, &token, now + 10),
            Err(PlaybackTokenError::InvalidSignature)
        );

        // Tampered signature byte must fail. Flip the first MAC character: the last one
        // carries padding bits, so changing it can yield a non-canonical (undecodable) MAC.
        let mac_start = token.rfind('.').expect("mac separator") + 1;
        let first = token.as_bytes()[mac_start];
        let mut tampered = token.clone();
        tampered.replace_range(mac_start..=mac_start, if first == b'A' { "B" } else { "A" });
        assert_eq!(
            verify_playback_token(&vault, &tampered, now + 10),
            Err(PlaybackTokenError::InvalidSignature)
        );
    }

    #[test]
    fn strm_token_roundtrip_and_domain_isolation() {
        let vault = test_vault("42");
        let fid = Uuid::now_v7();
        let strm_tok = sign_strm_token(&vault, fid);
        assert!(strm_tok.starts_with("st1."));

        let decoded = verify_strm_token(&vault, &strm_tok).expect("valid strm token");
        assert_eq!(decoded, fid);

        // Cross-domain verification must fail cleanly.
        assert_eq!(
            verify_playback_token(&vault, &strm_tok, 1_764_000_000),
            Err(PlaybackTokenError::InvalidFormat)
        );

        let play_tok = sign_playback_token(&vault, Uuid::now_v7(), fid, 1_764_000_000, 600);
        assert_eq!(
            verify_strm_token(&vault, &play_tok),
            Err(PlaybackTokenError::InvalidFormat)
        );
    }
}
