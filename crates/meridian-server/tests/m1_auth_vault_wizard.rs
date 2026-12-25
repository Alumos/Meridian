//! End-to-end integration test covering wizard bootstrap, Argon2id auth,
//! AES-256-GCM Secret Vault storage, and RFC 7396 preset overrides + rollback.
//!
//! Run locally with `PostgreSQL` up:
//! `DATABASE_URL=postgres://meridian:meridian_dev@127.0.0.1:5432/meridian_dev cargo test -p meridian-server -- --ignored`

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use meridian_core::{AppConfig, MasterKey, SecretScope, SecretVault};
use meridian_db::{Database, DbConfig, SecretRepo};
use meridian_server::build_router;
use meridian_server::state::AppState;
use serde_json::{Value, json};
use tower::ServiceExt as _;

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let req = match body {
        Some(val) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(val.to_string()))
            .expect("build request"),
        None => builder.body(Body::empty()).expect("build request"),
    };

    let resp = app.clone().oneshot(req).await.expect("oneshot request");
    let status = resp.status();
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(';').next())
        .map(str::to_owned);
    let raw_bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read body");
    let parsed = serde_json::from_slice::<Value>(&raw_bytes).unwrap_or(Value::Null);
    (status, set_cookie, parsed)
}

async fn reset_dev_tables(db: &Database) {
    db.truncate_m1_tables_for_test()
        .await
        .expect("truncate dev test tables");
}

#[tokio::test]
#[ignore = "requires live PostgreSQL and MERIDIAN_ALLOW_TEST_RESET=1"]
async fn wizard_bootstrap_auth_vault_and_presets_end_to_end() {
    assert!(
        std::env::var("MERIDIAN_ALLOW_TEST_RESET").as_deref() == Ok("1"),
        "refusing to truncate database without MERIDIAN_ALLOW_TEST_RESET=1"
    );
    let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        "postgres://meridian:meridian_dev@127.0.0.1:5432/meridian_dev".to_owned()
    });
    let db = Database::connect_and_migrate(&DbConfig::new(database_url))
        .await
        .expect("connect to local PostgreSQL");

    reset_dev_tables(&db).await;

    let master_key = MasterKey::generate().expect("master key");
    let vault = SecretVault::new(master_key);
    let state = AppState::new(AppConfig::default(), db.clone(), vault.clone());
    let app = build_router(state);

    let session_cookie = assert_bootstrap_and_secrets(&app, &db, &vault).await;
    let relogin_cookie = assert_auth_round_trip(&app, &session_cookie).await;
    assert_preset_override_and_rollback(&app, &relogin_cookie).await;

    reset_dev_tables(&db).await;
}

async fn assert_bootstrap_and_secrets(
    app: &axum::Router,
    db: &Database,
    vault: &SecretVault,
) -> String {
    let (status, _, health_json) = send_json(app, "GET", "/api/v1/system/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health_json["data"]["initialized"], json!(false));

    let fake_cookie = "UID=88881234_A1_test; CID=abcdef123456; SEID=xyz789";
    let fake_tmdb = "tmdb_test_key_v3_999999";
    let (status, session_cookie, boot_json) = send_json(
        app,
        "POST",
        "/api/v1/wizard/bootstrap",
        None,
        Some(json!({
            "admin_username": "alumos",
            "admin_password": "Meridian#Test2026",
            "delivery_mode": "builtin_cinema_emby",
            "media_source": "p115_primary",
            "presets": [
                { "domain": "classify", "preset_id": "classify.region_genre_split" }
            ],
            "p115": {
                "mode": "cookie",
                "cookie": fake_cookie,
                "client_app": "apple_tv",
                "display_name": "测试 115 主号"
            },
            "tmdb_api_key": fake_tmdb,
            "library_delivery_mode": "strm",
            "media_root_path": "/media"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "bootstrap failed: {boot_json}");
    assert_eq!(boot_json["data"]["initialized"], json!(true));
    assert_eq!(boot_json["data"]["configured_presets"], json!(4));
    assert_eq!(boot_json["data"]["encrypted_secrets_count"], json!(2));
    assert_eq!(boot_json["data"]["libraries_count"], json!(7));
    let cookie_val = session_cookie.expect("HttpOnly session cookie issued");
    assert!(cookie_val.starts_with("meridian_session=mrd_sess_"));

    let (status, _, _) = send_json(
        app,
        "POST",
        "/api/v1/wizard/bootstrap",
        None,
        Some(json!({
            "admin_username": "second_admin",
            "admin_password": "Another#Password2026",
            "delivery_mode": "builtin_cinema_emby",
            "media_source": "local_nas",
            "presets": [],
            "p115": { "mode": "skip" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let secrets = SecretRepo::list_metadata(db.pool())
        .await
        .expect("list secret metadata");
    assert_eq!(secrets.len(), 2);
    for meta in &secrets {
        let (_, plain) = SecretRepo::get_decrypted_with_purpose(db.pool(), vault, meta.id)
            .await
            .expect("decrypt secret");
        let plain = plain.into_utf8_string().expect("utf8 secret");
        if meta.purpose == "p115_cookie" {
            assert_eq!(plain, fake_cookie);
            assert_eq!(meta.owner_scope, SecretScope::StorageAccount.as_str());
        } else if meta.purpose == "tmdb_api_key" {
            assert_eq!(plain, fake_tmdb);
            assert_eq!(meta.owner_scope, SecretScope::System.as_str());
        }
    }
    cookie_val
}

async fn assert_auth_round_trip(app: &axum::Router, session_cookie: &str) -> String {
    let (status, _, me_json) =
        send_json(app, "GET", "/api/v1/auth/me", Some(session_cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me_json["data"]["username"], json!("alumos"));

    let (status, _, _) = send_json(
        app,
        "POST",
        "/api/v1/auth/logout",
        Some(session_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send_json(app, "GET", "/api/v1/auth/me", Some(session_cookie), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send_json(
        app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "alumos", "password": "WrongPassword!" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, relogin_cookie, _) = send_json(
        app,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({ "username": "alumos", "password": "Meridian#Test2026" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    relogin_cookie.expect("relogin cookie")
}

async fn assert_preset_override_and_rollback(app: &axum::Router, relogin_cookie: &str) {
    let (status, _, updated_preset) = send_json(
        app,
        "PUT",
        "/api/v1/presets/p115_guard",
        Some(relogin_cookie),
        Some(json!({
            "preset_id": "p115_guard.conservative",
            "inheritance_mode": "linked",
            "override_patch": { "read_qps": 2.25 },
            "change_summary": "微调读速率为 2.25"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated_preset["data"]["current_revision"], json!(2));
    assert_eq!(
        updated_preset["data"]["effective_config"]["read_qps"],
        json!(2.25)
    );
    assert_eq!(
        updated_preset["data"]["effective_config"]["write_qps"],
        json!(0.5)
    );

    let (status, _, rolled_back) = send_json(
        app,
        "POST",
        "/api/v1/presets/p115_guard/rollback",
        Some(relogin_cookie),
        Some(json!({ "revision_no": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rolled_back["data"]["current_revision"], json!(3));
    assert_eq!(
        rolled_back["data"]["effective_config"]["read_qps"],
        json!(1.5)
    );
}
