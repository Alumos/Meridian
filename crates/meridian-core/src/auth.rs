//! Argon2id password hashing, RBAC roles, and cryptographically random session tokens.

use std::fmt;
use std::str::FromStr;

use argon2::password_hash::phc::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const SESSION_TOKEN_PREFIX: &str = "mrd_sess_";
const DUMMY_ARGON2ID_PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// RBAC role defined in `DOC-01` and `users.role` constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    SuperAdmin,
    Member,
    Guest,
}

impl UserRole {
    /// Returns the database string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SuperAdmin => "super_admin",
            Self::Member => "member",
            Self::Guest => "guest",
        }
    }

    /// Returns a human-friendly Chinese role label for UI display.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::SuperAdmin => "超级管理员",
            Self::Member => "家庭成员",
            Self::Guest => "受限访客",
        }
    }
}

impl fmt::Display for UserRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UserRole {
    type Err = AuthError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "super_admin" => Ok(Self::SuperAdmin),
            "member" => Ok(Self::Member),
            "guest" => Ok(Self::Guest),
            other => Err(AuthError::InvalidRole(other.to_owned())),
        }
    }
}

/// API token categories aligned with `api_tokens.token_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    WebSession,
    EmbyClient,
    Mcp,
    Webdav,
}

impl TokenKind {
    /// Returns the database string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebSession => "web_session",
            Self::EmbyClient => "emby_client",
            Self::Mcp => "mcp",
            Self::Webdav => "webdav",
        }
    }
}

/// Authentication domain errors.
#[derive(Debug, Error)]
pub enum AuthError {
    #[error(
        "用户名长度需在 3 到 32 个字符之间，以字母或数字开头，仅限字母、数字、下划线、短横线与点号"
    )]
    InvalidUsername,

    #[error("密码长度需在 8 到 128 个字符之间，且不能全为空白字符")]
    WeakPassword,

    #[error("角色类型无效: {0}")]
    InvalidRole(String),

    #[error("密码哈希计算失败")]
    HashFailed,

    #[error("存储的密码哈希格式无效")]
    InvalidHash,

    #[error("系统安全随机源不可用")]
    EntropyFailed,
}

/// Validates and normalizes a Meridian username.
pub fn validate_username(raw: &str) -> Result<&str, AuthError> {
    let trimmed = raw.trim();
    if !(3..=32).contains(&trimmed.len()) {
        return Err(AuthError::InvalidUsername);
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err(AuthError::InvalidUsername);
    };
    if !first.is_ascii_alphanumeric() {
        return Err(AuthError::InvalidUsername);
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err(AuthError::InvalidUsername);
    }
    Ok(trimmed)
}

/// Validates password strength bounds before Argon2id hashing.
pub fn validate_password(password: &str) -> Result<(), AuthError> {
    let char_count = password.chars().count();
    if !(8..=128).contains(&char_count) || password.trim().is_empty() {
        return Err(AuthError::WeakPassword);
    }
    Ok(())
}

/// Hashes a password with Argon2id (v19) and a fresh cryptographically random salt.
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    validate_password(password)?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|_| AuthError::HashFailed)?;
    Ok(hash.to_string())
}

/// Verifies a candidate password against a stored Argon2id PHC string.
///
/// Returns `Ok(false)` on password mismatch and `Err(AuthError::InvalidHash)` only if the stored
/// PHC string cannot be parsed.
pub fn verify_password(password: &str, phc_hash: &str) -> Result<bool, AuthError> {
    let parsed = PasswordHash::new(phc_hash).map_err(|_| AuthError::InvalidHash)?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// Performs constant-shape dummy Argon2id verification when a username is absent to hinder timing
/// enumeration.
pub fn verify_dummy_password(password: &str) {
    if let Ok(parsed) = PasswordHash::new(DUMMY_ARGON2ID_PHC) {
        let _ = Argon2::default().verify_password(password.as_bytes(), &parsed);
    }
}

/// Generates a fresh 256-bit session token (`mrd_sess_...`) together with its SHA-256 hash.
pub fn generate_session_token() -> Result<(String, [u8; 32]), AuthError> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|_| AuthError::EntropyFailed)?;
    let token = format!("{SESSION_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw));
    let digest = hash_token(&token);
    Ok((token, digest))
}

/// Computes the SHA-256 digest stored in `api_tokens.token_hash` and `Moka` cache keys.
#[must_use]
pub fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_hash_and_verify_round_trip() {
        let hash_a = hash_password("Meridian#2026").expect("hash a");
        let hash_b = hash_password("Meridian#2026").expect("hash b");
        assert!(hash_a.starts_with("$argon2id$v=19$"));
        assert_ne!(hash_a, hash_b, "unique random salt per password hash");

        assert!(verify_password("Meridian#2026", &hash_a).expect("verify ok"));
        assert!(!verify_password("WrongPassword!", &hash_a).expect("mismatch returns false"));
        assert!(matches!(
            verify_password("anything", "not-a-phc"),
            Err(AuthError::InvalidHash)
        ));
    }

    #[test]
    fn validation_and_session_tokens() {
        assert_eq!(validate_username("alumos_01").expect("valid"), "alumos_01");
        assert!(validate_username("ab").is_err());
        assert!(validate_username("_admin").is_err());
        assert!(validate_username("bad user").is_err());

        assert!(validate_password("short").is_err());
        assert!(validate_password("        ").is_err());
        assert!(validate_password("correct-horse-battery").is_ok());

        let (t1, h1) = generate_session_token().expect("token 1");
        let (t2, h2) = generate_session_token().expect("token 2");
        assert!(t1.starts_with(SESSION_TOKEN_PREFIX));
        assert_ne!(t1, t2);
        assert_ne!(h1, h2);
        assert_eq!(hash_token(&t1), h1);
    }
}
