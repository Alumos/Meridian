//! Official Meridian plugin SDK primitives (`plugin.toml` manifest definitions
//! and `Ed25519` signature verification).

pub mod manifest;
pub mod signature;

use thiserror::Error;

pub use manifest::{
    PluginCapability, PluginDriveRef, PluginManifest, PluginMeta, PluginPermissions, PluginRuntime,
    PluginUiRef, parse_plugin_toml,
};
pub use signature::{SignatureStatus, verify_ed25519_signature};

/// Errors raised during manifest parsing or signature validation.
#[derive(Debug, Error)]
pub enum SdkError {
    #[error("{0}")]
    InvalidManifest(String),

    #[error("{0}")]
    InvalidSignature(String),
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    #[test]
    fn parses_plugin_toml_and_validates_capabilities() {
        let raw = r#"
# Example official search plugin
[plugin]
id = "org.meridian.demo-search"
name = "演示搜片"
version = "0.1.0"
api_version = "1.0"
runtime = "wasm"
entry = "plugin.wasm"
capabilities = ["search", "notifier"]
allow_clone = true
min_meridian_version = "1.0.0"

[permissions]
http_domains = ["search.meridian.local"]
events = ["organize.item.updated"]
secrets = ["api_token"]

[ui]
schema = "ui/schema.json"
"#;
        let parsed = parse_plugin_toml(raw).expect("valid manifest");
        assert_eq!(parsed.plugin.id, "org.meridian.demo-search");
        assert_eq!(parsed.plugin.runtime, PluginRuntime::Wasm);
        assert_eq!(
            parsed.plugin.capabilities,
            vec![PluginCapability::Search, PluginCapability::Notifier]
        );
        assert_eq!(
            parsed.permissions.http_domains,
            vec!["search.meridian.local"]
        );
        assert_eq!(parsed.ui.schema.as_deref(), Some("ui/schema.json"));
    }

    #[test]
    fn verifies_ed25519_signature_and_rejects_tamper() {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let pubkey = signing.verifying_key().to_bytes();
        let payload = b"org.meridian.demo-search:0.1.0:deadbeef";
        let sig = signing.sign(payload).to_bytes();

        verify_ed25519_signature(&pubkey, payload, &sig).expect("valid signature");
        assert!(verify_ed25519_signature(&pubkey, b"tampered", &sig).is_err());
    }
}
