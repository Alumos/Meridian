//! Test fixture, never shipped: tries an outbound request to the URL it is given and a
//! host file read, then reports what the sandbox allowed.

wit_bindgen::generate!({
    world: "task-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

use exports::meridian::plugin::task::Guest;
use meridian::plugin::host_http::{self, HttpRequest};
use meridian::plugin::types::PluginError;

struct Probe;

impl Guest for Probe {
    fn run_scheduled(trigger_kind: String) -> Result<String, PluginError> {
        let file = match std::fs::read("/etc/hosts") {
            Ok(_) => "file:read",
            Err(_) => "file:denied",
        };
        let http = host_http::send(&HttpRequest {
            method: "GET".to_owned(),
            url: trigger_kind,
            headers: Vec::new(),
            body: None,
            timeout_ms: Some(3_000),
        });
        match http {
            Ok(resp) => Ok(format!("{file};http:{}", resp.status)),
            Err(err) => Ok(format!("{file};http-error:{}", err.code)),
        }
    }
}

export!(Probe);
