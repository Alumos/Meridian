//! `Wasmtime 51` Component Model plugin host (`DOC-05`): sandboxed WASM components with
//! fuel / memory / wall-clock limits, an HTTP domain allowlist, per-instance KV and
//! vault-backed secrets, plus official plugin installation and virtual clones.

pub mod component;
pub mod error;
pub mod library;
pub mod official;
pub mod service;

pub use component::{
    DEFAULT_WASM_FUEL_LIMIT, DEFAULT_WASM_MEMORY_LIMIT_BYTES, InvocationBudget, InvocationReport,
    SandboxLogEntry, safe_join_relative, url_host, validate_outbound_url,
};
pub use error::PluginHostError;
pub use library::{LibraryArtwork, LibraryBridge, LibraryInfo};
pub use official::{
    DANMAKU_PLUGIN_ID, MEDIA_REFRESH_PLUGIN_ID, NOTIFY_PLUGIN_ID, NOTIFY_TOPIC_KEYS,
    OFFLINE115_PLUGIN_ID, QBITTORRENT_PLUGIN_ID, RE0_PLUGIN_ID, SHARE_DIRECT_DEFAULT_PATROL_HOURS,
    SHARE_DIRECT_PLUGIN_ID, TELEGRAM_PLUGIN_ID, TORZNAB_PLUGIN_ID, official_plugins,
    resolve_builtin_artifact, sha256_hex,
};
/// Types of the `cloud-drive` interface.
pub mod drive {
    pub use crate::service::{DriveAccount, DriveEntry, DriveLink, DrivePage, SharePage};
}
pub use service::{
    DanmakuComment, DanmakuFeed, DanmakuRequest, MediaCard, MediaSpecs, Notification,
    PluginMetadataIdentity, PluginRuntimeService, PluginStorageEntry, ResourceCandidate,
    ResourceQuery, SubtitleBatch, instance_permissions, package_artifact_path, package_dir,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    use crate::component::bindings::exports::meridian::plugin::{
        downloader, notifier, search, subtitle_danmaku, task, ui_actions,
    };
    use crate::component::bindings::meridian::plugin::types::{
        DanmakuQuery, DanmakuSource, MediaKind, NotificationMessage, SearchQuery,
    };
    use crate::component::{ComponentHost, InvocationBudget, InvocationContext};
    use crate::official::{SANDBOX_PROBE_WASM, resolve_builtin_artifact};
    use crate::{PluginHostError, validate_outbound_url};

    fn ctx(domains: &[&str], config: &str) -> InvocationContext {
        InvocationContext {
            instance_id: Uuid::nil(),
            approved_domains: domains.iter().map(|d| (*d).to_owned()).collect(),
            config_json: config.to_owned(),
            declared_secrets: Vec::new(),
            secrets: HashMap::new(),
            db_pool: sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(200))
                .connect_lazy("postgres://unused@127.0.0.1:1/unused")
                .expect("lazy"),
            vault: None,
            library_access: Vec::new(),
            library: None,
            assets_dir: None,
        }
    }

    async fn run_probe(
        host: &ComponentHost,
        domains: &[&str],
        url: &str,
    ) -> (String, crate::InvocationReport) {
        let host = host.clone();
        let ctx = ctx(domains, "{}");
        let url = url.to_owned();
        let rt = tokio::runtime::Handle::current();
        let (result, report) = tokio::task::spawn_blocking(move || {
            host.invoke(
                "probe",
                SANDBOX_PROBE_WASM,
                ctx,
                rt,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    task::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_run_scheduled(&mut *store, &url)
                },
            )
        })
        .await
        .expect("join");
        (result.expect("probe runs"), report)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn undeclared_domain_and_host_files_are_denied() {
        let host = ComponentHost::new().expect("host");
        let (out, report) = run_probe(&host, &["api.example.com"], "https://evil.org/exfil").await;
        assert_eq!(out, "file:denied;http-error:DOMAIN_DENIED");
        assert_eq!(report.blocked_domains, vec!["evil.org".to_owned()]);
        assert_eq!(report.http_requests, 0);
        assert!(report.fuel_consumed > 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn approved_domain_reaches_the_network() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0_u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\n\r\n")
                .await;
        });
        let host = ComponentHost::new().expect("host");
        let (out, report) = run_probe(
            &host,
            &["127.0.0.1"],
            &format!("http://127.0.0.1:{port}/ok"),
        )
        .await;
        assert_eq!(out, "file:denied;http:204");
        assert!(report.blocked_domains.is_empty());
        assert_eq!(report.http_requests, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn notify_plugin_posts_webhook_json() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let received = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut data = Vec::new();
            let mut buf = [0_u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if body.len() >= len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                .await;
            String::from_utf8_lossy(&data).into_owned()
        });

        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://notify/1.0.0").expect("notify wasm");
        let config =
            format!(r#"{{"channel":"webhook","webhook_url":"http://127.0.0.1:{port}/hook"}}"#);
        let ctx = ctx(&["127.0.0.1"], &config);
        let rt = tokio::runtime::Handle::current();
        let (result, report) = tokio::task::spawn_blocking(move || {
            host.invoke("notify", wasm, ctx, rt, |store, instance| {
                let pre = instance.instance_pre(&*store);
                notifier::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_deliver(
                        &mut *store,
                        &NotificationMessage {
                            topic: "media.indexed".to_owned(),
                            title: "新入库 1 项".to_owned(),
                            body: "沙丘".to_owned(),
                            poster_url: None,
                            level: "info".to_owned(),
                        },
                    )
            })
        })
        .await
        .expect("join");
        result.expect("delivered");
        let request = received.await.expect("server");
        assert!(request.starts_with("POST /hook "));
        assert!(request.contains(r#""title":"新入库 1 项""#));
        assert!(report.fuel_consumed < crate::DEFAULT_WASM_FUEL_LIMIT);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn notify_plugin_without_secret_reports_not_configured() {
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://notify/1.0.0").expect("notify wasm");
        let ctx = ctx(&[], r#"{"channel":"bark"}"#);
        let rt = tokio::runtime::Handle::current();
        let (result, _) = tokio::task::spawn_blocking(move || {
            host.invoke("notify", wasm, ctx, rt, |store, instance| {
                let pre = instance.instance_pre(&*store);
                notifier::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_deliver(
                        &mut *store,
                        &NotificationMessage {
                            topic: "t".to_owned(),
                            title: "t".to_owned(),
                            body: String::new(),
                            poster_url: None,
                            level: "info".to_owned(),
                        },
                    )
            })
        })
        .await
        .expect("join");
        match result {
            Err(PluginHostError::Plugin { code, .. }) => assert_eq!(code, "SECRET_DENIED"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn outbound_url_policy() {
        let allowed = vec!["api.example.com".to_owned()];
        assert!(validate_outbound_url("https://api.example.com/v1", &allowed).is_ok());
        assert!(validate_outbound_url("https://cdn.api.example.com/x", &allowed).is_ok());
        assert!(validate_outbound_url("https://example.com.evil.org/", &allowed).is_err());
        assert!(validate_outbound_url("file:///etc/passwd", &allowed).is_err());
    }

    type Requests = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// Serves one response per connection from `respond(request_text)` until the test ends.
    async fn fake_server(respond: fn(&str) -> Vec<u8>) -> (u16, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen: Requests = std::sync::Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut data = Vec::new();
                let mut buf = [0_u8; 8192];
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&data).into_owned();
                let reply = respond(&text);
                log.lock().expect("log").push(text);
                let _ = sock.write_all(&reply).await;
            }
        });
        (port, seen)
    }

    fn http(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n",
            body.len()
        );
        for h in headers {
            out.push_str(h);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn ctx_with_secret(config: &str, secret: (&str, &str)) -> InvocationContext {
        let mut c = ctx(&["127.0.0.1"], config);
        c.declared_secrets = vec![secret.0.to_owned()];
        c.secrets.insert(secret.0.to_owned(), secret.1.to_owned());
        c
    }

    const TORRENT_INFO: &[u8] = b"d4:name3:abc12:piece lengthi16384ee";
    /// SHA-1 of [`TORRENT_INFO`].
    const TORRENT_INFO_SHA1: &str = "a875c1109f74317a08ddd06541c8e042c1f8a8d5";

    fn torznab_responder(req: &str) -> Vec<u8> {
        let path = req.split_whitespace().nth(1).unwrap_or_default();
        if path.starts_with("/dl/torrent") {
            let mut body = b"d8:announce3:x:y4:info".to_vec();
            body.extend_from_slice(TORRENT_INFO);
            body.push(b'e');
            return http("200 OK", &["content-type: application/x-bittorrent"], &body);
        }
        if path.starts_with("/dl/redirect") {
            return http(
                "302 Found",
                &["location: magnet:?xt=urn:btih:feedface"],
                b"",
            );
        }
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
<channel>
<item><title>Show.S01E02.1080p.WEB-DL.H264-GRP</title><guid>g1</guid><size>1500000000</size>
<jackettindexer id="x">IndexerA</jackettindexer>
<torznab:attr name="magneturl" value="magnet:?xt=urn:btih:aaaa&amp;dn=Show"/>
<torznab:attr name="seeders" value="12"/></item>
<item><title><![CDATA[Show S01E03 2160p]]></title><guid>g2</guid>
<torznab:attr name="infohash" value="BBBB"/><torznab:attr name="size" value="42"/></item>
<item><title>Show.S01.Complete</title><guid>g3</guid><link>http://127.0.0.1/dl/torrent</link></item>
</channel></rss>"#;
        http(
            "200 OK",
            &["content-type: application/rss+xml"],
            xml.as_bytes(),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn torznab_plugin_searches_and_resolves_links() {
        let (port, seen) = fake_server(torznab_responder).await;
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://torznab/1.0.0").expect("torznab wasm");
        let config = format!(r#"{{"base_url":"http://127.0.0.1:{port}/"}}"#);
        let rt = tokio::runtime::Handle::current();

        let (h, c, r) = (
            host.clone(),
            ctx_with_secret(&config, ("api_key", "k1")),
            rt.clone(),
        );
        let (result, _) = tokio::task::spawn_blocking(move || {
            h.invoke("torznab", wasm, c, r, |store, instance| {
                let pre = instance.instance_pre(&*store);
                search::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_search_resources(
                        &mut *store,
                        &SearchQuery {
                            keyword: "Show".to_owned(),
                            kind: Some(MediaKind::Tv),
                            imdb_id: None,
                            tmdb_id: Some("123".to_owned()),
                            season: Some(1),
                            episode: None,
                        },
                    )
            })
        })
        .await
        .expect("join");
        let list = result.expect("search");
        assert_eq!(list.len(), 3);
        assert_eq!(
            list[0].magnet_or_url.as_deref(),
            Some("magnet:?xt=urn:btih:aaaa&dn=Show")
        );
        assert_eq!(list[0].source_tag.as_deref(), Some("IndexerA"));
        assert_eq!(list[0].size_bytes, Some(1_500_000_000));
        assert!(
            list[0]
                .extra_json
                .as_deref()
                .unwrap_or_default()
                .contains(r#""seeders":12"#)
        );
        assert_eq!(list[1].title, "Show S01E03 2160p");
        assert!(
            list[1]
                .magnet_or_url
                .as_deref()
                .unwrap_or_default()
                .starts_with("magnet:?xt=urn:btih:bbbb")
        );
        assert_eq!(list[1].size_bytes, Some(42));
        assert_eq!(
            list[2].magnet_or_url.as_deref(),
            Some("http://127.0.0.1/dl/torrent")
        );
        let req = seen.lock().expect("log")[0].clone();
        assert!(req.starts_with("GET /api?t=tvsearch&"), "{req}");
        for part in ["q=Show", "cat=5000", "tmdbid=123", "season=1", "apikey=k1"] {
            assert!(req.contains(part), "{part} missing in {req}");
        }

        for (path, expected) in [
            (
                "/dl/torrent",
                format!("magnet:?xt=urn:btih:{TORRENT_INFO_SHA1}"),
            ),
            ("/dl/redirect", "magnet:?xt=urn:btih:feedface".to_owned()),
        ] {
            let payload = format!(r#"{{"url":"http://127.0.0.1:{port}{path}","title":"T"}}"#);
            let (h, c, r) = (
                host.clone(),
                ctx_with_secret(&config, ("api_key", "k1")),
                rt.clone(),
            );
            let (result, _) = tokio::task::spawn_blocking(move || {
                h.invoke("torznab", wasm, c, r, move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    ui_actions::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_handle_action(&mut *store, "resolve", &payload)
                })
            })
            .await
            .expect("join");
            let magnet = result.expect("resolve");
            assert!(magnet.starts_with(&expected), "{magnet} vs {expected}");
        }
    }

    fn qbit_responder(req: &str) -> Vec<u8> {
        let path = req.split_whitespace().nth(1).unwrap_or_default();
        if path == "/api/v2/auth/login" {
            return http(
                "200 OK",
                &["set-cookie: SID=s3cr3t; HttpOnly; path=/"],
                b"Ok.",
            );
        }
        if !req.contains("cookie: SID=s3cr3t") {
            return http("403 Forbidden", &[], b"Forbidden");
        }
        if path == "/api/v2/torrents/add" {
            return http("200 OK", &[], b"Ok.");
        }
        if path.starts_with("/api/v2/torrents/info") {
            let body = br#"[{"name":"Show S01","state":"uploading","progress":1.0,"content_path":"/downloads/Show S01","save_path":"/downloads","size":10}]"#;
            return http("200 OK", &["content-type: application/json"], body);
        }
        http("404 Not Found", &[], b"")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn qbittorrent_plugin_logs_in_submits_and_reports_status() {
        let (port, seen) = fake_server(qbit_responder).await;
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://qbittorrent/1.0.0").expect("qbit wasm");
        let config = format!(
            r#"{{"base_url":"http://127.0.0.1:{port}","username":"admin","save_path":"/downloads","category":"meridian"}}"#
        );
        let rt = tokio::runtime::Handle::current();
        let magnet = "magnet:?xt=urn:btih:ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD&dn=x";

        let (h, c, r) = (
            host.clone(),
            ctx_with_secret(&config, ("password", "pw")),
            rt.clone(),
        );
        let (result, _) = tokio::task::spawn_blocking(move || {
            h.invoke("qbit", wasm, c, r, move |store, instance| {
                let pre = instance.instance_pre(&*store);
                downloader::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_submit_task(&mut *store, magnet, "", "meridian")
            })
        })
        .await
        .expect("join");
        assert_eq!(
            result.expect("submit"),
            "abcdefabcdefabcdefabcdefabcdefabcdefabcd"
        );

        let (h, c, r) = (
            host.clone(),
            ctx_with_secret(&config, ("password", "pw")),
            rt.clone(),
        );
        let (result, _) = tokio::task::spawn_blocking(move || {
            h.invoke("qbit", wasm, c, r, |store, instance| {
                let pre = instance.instance_pre(&*store);
                downloader::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_query_status(&mut *store, "abcdefabcdefabcdefabcdefabcdefabcdefabcd")
            })
        })
        .await
        .expect("join");
        let status: serde_json::Value =
            serde_json::from_str(&result.expect("status")).expect("json");
        assert_eq!(status["state"], "done");
        assert_eq!(status["path"], "/downloads/Show S01");

        let log = seen.lock().expect("log").clone();
        let login = log
            .iter()
            .find(|r| r.starts_with("POST /api/v2/auth/login"))
            .expect("login");
        assert!(login.contains("username=admin&password=pw"));
        let add = log
            .iter()
            .find(|r| r.starts_with("POST /api/v2/torrents/add"))
            .expect("add");
        assert!(add.contains("name=\"urls\"\r\n\r\nmagnet:?xt=urn:btih:ABCDEF"));
        assert!(add.contains("name=\"savepath\"\r\n\r\n/downloads\r\n"));
        assert!(add.contains("name=\"category\"\r\n\r\nmeridian\r\n"));
    }

    fn media_server_responder(req: &str) -> Vec<u8> {
        let first = req.lines().next().unwrap_or_default();
        let lower = req.to_ascii_lowercase();
        let authorized = lower.contains("authorization: mediabrowser token=\"k3y\"")
            || lower.contains("x-plex-token: k3y");
        if !authorized {
            return http("401 Unauthorized", &[], b"");
        }
        match first {
            "POST /Library/Refresh HTTP/1.1" => http("204 No Content", &[], b""),
            "GET /library/sections/all/refresh HTTP/1.1" => http("200 OK", &[], b""),
            _ => http("404 Not Found", &[], b""),
        }
    }

    async fn run_media_refresh(
        host: &ComponentHost,
        config: String,
        key: &str,
    ) -> Result<String, PluginHostError> {
        let wasm = resolve_builtin_artifact("builtin://media-refresh/1.0.0").expect("wasm");
        let (h, c, r) = (
            host.clone(),
            ctx_with_secret(&config, ("api_key", key)),
            tokio::runtime::Handle::current(),
        );
        tokio::task::spawn_blocking(move || {
            h.invoke("media-refresh", wasm, c, r, |store, instance| {
                let pre = instance.instance_pre(&*store);
                task::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_run_scheduled(&mut *store, "workflow")
            })
        })
        .await
        .expect("join")
        .0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn media_refresh_plugin_triggers_library_scans() {
        let (port, seen) = fake_server(media_server_responder).await;
        let host = ComponentHost::new().expect("host");
        let base = format!("http://127.0.0.1:{port}/");

        let out = run_media_refresh(
            &host,
            format!(r#"{{"server":"jellyfin","base_url":"{base}"}}"#),
            "k3y",
        )
        .await
        .expect("jellyfin");
        let out: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(out["summary"], "已通知 Jellyfin 刷新媒体库");

        run_media_refresh(
            &host,
            format!(r#"{{"server":"plex","base_url":"{base}"}}"#),
            "k3y",
        )
        .await
        .expect("plex");

        let denied = run_media_refresh(
            &host,
            format!(r#"{{"server":"jellyfin","base_url":"{base}"}}"#),
            "wrong",
        )
        .await;
        assert!(
            matches!(denied, Err(PluginHostError::Plugin { ref code, .. }) if code == "UNAUTHORIZED")
        );

        let log = seen.lock().expect("log").clone();
        assert!(log[0].starts_with("POST /Library/Refresh "));
        assert!(log[1].starts_with("GET /library/sections/all/refresh "));
    }

    fn dandanplay_responder(req: &str) -> Vec<u8> {
        let path = req.split_whitespace().nth(1).unwrap_or_default();
        let json = |body: &str| {
            http(
                "200 OK",
                &["content-type: application/json"],
                body.as_bytes(),
            )
        };
        if path.starts_with("/tok/api/v2/search/episodes") {
            return json(
                r#"{"animes":[{"animeTitle":"葬送的芙莉莲 (2023)【动漫】 from bilibili","type":"tvseries","episodes":[
                    {"episodeId":11,"episodeTitle":"第1集"},{"episodeId":12,"episodeTitle":"第2集"}]}]}"#,
            );
        }
        if path.starts_with("/tok/api/v2/comment/12") && path.contains("async=1") {
            return json(r#"{"status":"pending","taskId":"t1"}"#);
        }
        if path.starts_with("/tok/api/v2/taskcomment/t1") {
            return json(r#"{"status":"completed"}"#);
        }
        if path.starts_with("/tok/api/v2/comment/12") {
            return json(
                r#"{"count":2,"comments":[{"p":"1.5,1,16711680,[bilibili]","m":"来了"},{"p":"62,5,16777215","m":"顶部"}]}"#,
            );
        }
        http("404 Not Found", &[], b"")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn danmaku_plugin_matches_and_reads_a_custom_api() {
        let (port, seen) = fake_server(dandanplay_responder).await;
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://danmaku/1.0.0").expect("danmaku wasm");
        let api = format!("http://127.0.0.1:{port}/tok");
        let rt = tokio::runtime::Handle::current();

        let (h, c, r) = (
            host.clone(),
            ctx_with_secret(r#"{"source":"custom"}"#, ("api_url", &api)),
            rt.clone(),
        );
        let (found, _) = tokio::task::spawn_blocking(move || {
            h.invoke_with_budget(
                "danmaku",
                wasm,
                c,
                r,
                InvocationBudget::DANMAKU,
                |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    subtitle_danmaku::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_match_danmaku(
                            &mut *store,
                            &DanmakuQuery {
                                kind: MediaKind::Anime,
                                title: "葬送的芙莉莲".to_owned(),
                                original_title: None,
                                year: Some(2023),
                                season: Some(1),
                                episode: Some(2),
                            },
                        )
                },
            )
        })
        .await
        .expect("join");
        let found = found.expect("match");
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].platform.as_str(),
                found[0].token.as_str(),
                found[0].whole_track
            ),
            ("custom", "12", true)
        );

        let (h, c) = (
            host.clone(),
            ctx_with_secret(r#"{"source":"custom"}"#, ("api_url", &api)),
        );
        let source = DanmakuSource {
            platform: "custom".to_owned(),
            token: "12".to_owned(),
            whole_track: true,
        };
        let (items, report) = tokio::task::spawn_blocking(move || {
            h.invoke_with_budget(
                "danmaku",
                wasm,
                c,
                rt,
                InvocationBudget::DANMAKU,
                move |store, instance| {
                    let pre = instance.instance_pre(&*store);
                    subtitle_danmaku::GuestIndices::new(&pre)?
                        .load(&mut *store, instance)?
                        .call_fetch_danmaku(&mut *store, &source, 0, u64::MAX)
                },
            )
        })
        .await
        .expect("join");
        let items = items.expect("fetch");
        assert_eq!(items.len(), 2);
        assert_eq!(
            (items[0].time_ms, items[0].color_rgb, items[0].text.as_str()),
            (1500, 0xFF_0000, "来了")
        );
        assert_eq!((items[1].time_ms, items[1].mode), (62_000, 5));
        assert_eq!(report.http_requests, 3);

        let log = seen.lock().expect("log").clone();
        assert!(
            log[0].starts_with("GET /tok/api/v2/search/episodes?anime="),
            "{}",
            log[0]
        );
        assert!(
            log.iter()
                .any(|l| l.starts_with("GET /tok/api/v2/taskcomment/t1 "))
        );
    }

    #[test]
    fn danmaku_and_resource_budgets_are_larger_than_the_default() {
        let (d, k) = (InvocationBudget::DEFAULT, InvocationBudget::DANMAKU);
        assert!(InvocationBudget::RESOURCE.fuel > d.fuel);
        assert!(k.fuel > d.fuel && k.memory_bytes > d.memory_bytes);
        assert!(k.http_requests > d.http_requests && k.response_bytes > d.response_bytes);
    }

    /// Reads real platforms; run when maintaining sources:
    /// `cargo test -p meridian-plugin-host live_danmaku -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "reaches the public danmaku platforms"]
    #[allow(clippy::too_many_lines)]
    async fn live_danmaku_sources() {
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://danmaku/1.0.0").expect("danmaku wasm");
        let domains = [
            "360kan.com",
            "bilibili.com",
            "video.qq.com",
            "iqiyi.com",
            "youku.com",
            "mgtv.com",
        ];
        let config = r#"{"source":"builtin"}"#;
        let titles = [
            (MediaKind::Movie, "流浪地球", Some(2019), None, None),
            (MediaKind::Tv, "庆余年", None, Some(2), Some(1)),
            (MediaKind::Anime, "葬送的芙莉莲", None, Some(1), Some(2)),
            (MediaKind::Tv, "狂飙", None, Some(1), Some(1)),
            (MediaKind::Tv, "长安十二时辰", None, Some(1), Some(1)),
            (MediaKind::Tv, "去有风的地方", None, Some(1), Some(1)),
        ];
        for (kind, title, year, season, episode) in titles {
            let (h, c, rt) = (
                host.clone(),
                ctx(&domains, config),
                tokio::runtime::Handle::current(),
            );
            let query = DanmakuQuery {
                kind,
                title: title.to_owned(),
                original_title: None,
                year,
                season,
                episode,
            };
            let (found, report) = tokio::task::spawn_blocking(move || {
                h.invoke_with_budget(
                    "danmaku",
                    wasm,
                    c,
                    rt,
                    InvocationBudget::DANMAKU,
                    move |store, instance| {
                        let pre = instance.instance_pre(&*store);
                        subtitle_danmaku::GuestIndices::new(&pre)?
                            .load(&mut *store, instance)?
                            .call_match_danmaku(&mut *store, &query)
                    },
                )
            })
            .await
            .expect("join");
            let found = match found {
                Ok(found) => found,
                Err(err) => {
                    println!("{title}: match failed: {err} {:?}", report.logs);
                    continue;
                }
            };
            println!(
                "{title}: {} feeds, {} requests",
                found.len(),
                report.http_requests
            );
            for source in found {
                let (h, c, rt) = (
                    host.clone(),
                    ctx(&domains, config),
                    tokio::runtime::Handle::current(),
                );
                let (start, end) = if source.whole_track {
                    (0, u64::MAX)
                } else {
                    (120_000, 240_000)
                };
                let label = format!("{} {}", source.platform, source.token);
                let (items, report) = tokio::task::spawn_blocking(move || {
                    h.invoke_with_budget(
                        "danmaku",
                        wasm,
                        c,
                        rt,
                        InvocationBudget::DANMAKU,
                        move |store, instance| {
                            let pre = instance.instance_pre(&*store);
                            subtitle_danmaku::GuestIndices::new(&pre)?
                                .load(&mut *store, instance)?
                                .call_fetch_danmaku(&mut *store, &source, start, end)
                        },
                    )
                })
                .await
                .expect("join");
                match items {
                    Ok(items) => println!(
                        "  {label}: {} comments, {} requests, {} ms, fuel {}{}",
                        items.len(),
                        report.http_requests,
                        report.duration_ms,
                        report.fuel_consumed,
                        items
                            .first()
                            .map(|c| format!(", first {} ms {:?}", c.time_ms, c.text))
                            .unwrap_or_default()
                    ),
                    Err(err) => println!("  {label}: failed: {err} {:?}", report.logs),
                }
            }
        }
    }

    fn re0_responder(req: &str) -> Vec<u8> {
        let path = req.split_whitespace().nth(1).unwrap_or_default();
        let json = |status: &str, body: &str| {
            http(status, &["content-type: application/json"], body.as_bytes())
        };
        if !req.contains("x-api-key: sk") {
            return json(
                "401 Unauthorized",
                r#"{"success":false,"code":"INVALID_API_KEY"}"#,
            );
        }
        match path {
            "/api/public/openapi/oauth/token" if req.contains(r#""code":"c9""#) => json(
                "200 OK",
                r#"{"success":true,"code":"200","data":{"access_token":"new","refresh_token":"r2","token_type":"Bearer"}}"#,
            ),
            "/api/public/openapi/oauth/refresh" if req.contains(r#""refresh_token":"r1""#) => json(
                "200 OK",
                r#"{"success":true,"code":"200","data":{"access_token":"new","refresh_token":"r2"}}"#,
            ),
            _ if req.contains("authorization: Bearer old") => json(
                "401 Unauthorized",
                r#"{"success":false,"code":"OPENAPI_REFRESH_REQUIRED"}"#,
            ),
            _ if !req.contains("authorization: Bearer new") => json(
                "401 Unauthorized",
                r#"{"success":false,"code":"OPENAPI_REAUTH_REQUIRED"}"#,
            ),
            "/api/open/me" => json(
                "200 OK",
                r#"{"success":true,"code":"200","data":{"id":7,"username":"alice","points":42}}"#,
            ),
            "/api/open/checkin" if req.contains(r#""is_gambler":true"#) => json(
                "200 OK",
                r#"{"success":true,"code":"200","data":{"checked_in":true,"message":"签到成功，获得 8 积分","points":8}}"#,
            ),
            "/api/open/checkin" => json(
                "403 Forbidden",
                r#"{"success":false,"code":"USER_SCOPE_NOT_ALLOWED"}"#,
            ),
            "/api/open/resources/movie/550" => json(
                "200 OK",
                r#"{"success":true,"code":"200","data":[
                    {"slug":"a1","title":"Fight Club 2160p","pan_type":"115","share_size":"12.5 GB","video_resolution":["4K"],"unlock_points":5,"is_unlocked":false},
                    {"slug":"b2","title":"Fight Club quark","pan_type":"quark","unlock_points":1},
                    {"slug":"c3","title":"Fight Club 1080p","pan_type":"magnet","unlock_points":0,"is_unlocked":true}
                ]}"#,
            ),
            "/api/open/resources/unlock" if req.contains(r#""slug":"a1""#) => json(
                "200 OK",
                r#"{"success":true,"code":"200","message":"解锁成功","data":{"url":"https://115cdn.com/s/swabc","access_code":"x1y2","already_owned":false}}"#,
            ),
            _ => json("404 Not Found", r#"{"success":false,"code":"NOT_FOUND"}"#),
        }
    }

    fn re0_ctx(port: u16, secrets: &[(&str, &str)]) -> InvocationContext {
        let config = format!(
            r#"{{"api_base":"http://127.0.0.1:{port}","client_id":"app_1","redirect_uri":"https://m.example.org/re0/cb"}}"#
        );
        let mut c = ctx(&["127.0.0.1"], &config);
        c.declared_secrets = [
            "app_secret",
            "callback_url",
            "oauth_state",
            "access_token",
            "refresh_token",
        ]
        .map(str::to_owned)
        .to_vec();
        c.secrets.insert("app_secret".to_owned(), "sk".to_owned());
        for (k, v) in secrets {
            c.secrets.insert((*k).to_owned(), (*v).to_owned());
        }
        c
    }

    async fn re0_action(
        host: &ComponentHost,
        c: InvocationContext,
        action: &'static str,
        payload: &'static str,
    ) -> Result<String, PluginHostError> {
        let wasm = resolve_builtin_artifact("builtin://re0/1.0.0").expect("re0 wasm");
        let (h, r) = (host.clone(), tokio::runtime::Handle::current());
        tokio::task::spawn_blocking(move || {
            h.invoke("re0", wasm, c, r, move |store, instance| {
                let pre = instance.instance_pre(&*store);
                ui_actions::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_handle_action(&mut *store, action, payload)
            })
        })
        .await
        .expect("join")
        .0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn re0_plugin_checks_in_on_schedule_and_shows_points() {
        let (port, _) = fake_server(re0_responder).await;
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://re0/1.0.0").expect("re0 wasm");
        let mut c = re0_ctx(port, &[("access_token", "new")]);
        c.config_json =
            format!(r#"{{"api_base":"http://127.0.0.1:{port}","checkin_mode":"lucky"}}"#);
        let (h, r) = (host.clone(), tokio::runtime::Handle::current());
        let (out, _) = tokio::task::spawn_blocking(move || {
            h.invoke("re0", wasm, c, r, |store, instance| {
                let pre = instance.instance_pre(&*store);
                task::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_run_scheduled(&mut *store, "schedule")
            })
        })
        .await
        .expect("join");
        assert!(
            out.expect("check-in")
                .contains("签到成功，获得 8 积分，当前 42 积分")
        );

        let secrets = [("access_token", "new")];
        let refused = re0_action(&host, re0_ctx(port, &secrets), "checkin", "{}").await;
        assert!(
            matches!(&refused, Err(PluginHostError::Plugin { code, message, .. })
                if code == "USER_SCOPE_NOT_ALLOWED" && message.contains("重新授权")),
            "{refused:?}"
        );

        let view = |c| re0_action(&host, c, "points", "{}");
        let shown: serde_json::Value =
            serde_json::from_str(&view(re0_ctx(port, &secrets)).await.expect("points")).unwrap();
        assert_eq!(
            (&shown["balance"], &shown["account"]),
            (&42.into(), &"alice".into())
        );
        let shown = view(re0_ctx(port, &[]))
            .await
            .expect("history without account");
        assert!(shown.contains("请先连接 RE0 账号"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn re0_plugin_searches_by_tmdb_and_unlocks_after_refresh() {
        let (port, seen) = fake_server(re0_responder).await;
        let host = ComponentHost::new().expect("host");
        let wasm = resolve_builtin_artifact("builtin://re0/1.0.0").expect("re0 wasm");
        let (h, c, r) = (
            host.clone(),
            re0_ctx(port, &[("access_token", "new")]),
            tokio::runtime::Handle::current(),
        );
        let (result, _) = tokio::task::spawn_blocking(move || {
            h.invoke("re0", wasm, c, r, |store, instance| {
                let pre = instance.instance_pre(&*store);
                search::GuestIndices::new(&pre)?
                    .load(&mut *store, instance)?
                    .call_search_resources(
                        &mut *store,
                        &SearchQuery {
                            keyword: "Fight Club".to_owned(),
                            kind: Some(MediaKind::Movie),
                            imdb_id: None,
                            tmdb_id: Some("550".to_owned()),
                            season: None,
                            episode: None,
                        },
                    )
            })
        })
        .await
        .expect("join");
        let list = result.expect("search");
        assert_eq!(list.len(), 2, "other cloud drives are left out");
        assert_eq!(list[0].candidate_id, "a1");
        assert_eq!(list[0].magnet_or_url, None);
        assert_eq!(list[0].size_bytes, Some(13_421_772_800));
        assert_eq!(list[0].resolution.as_deref(), Some("4K"));
        let extra = list[0].extra_json.as_deref().unwrap_or_default();
        assert!(
            extra.contains(r#""pan":"115""#) && extra.contains(r#""unlock_points":5"#),
            "{extra}"
        );
        assert!(
            list[1]
                .extra_json
                .as_deref()
                .unwrap_or_default()
                .contains(r#""pan":"magnet""#)
        );

        let link = re0_action(
            &host,
            re0_ctx(port, &[("access_token", "old"), ("refresh_token", "r1")]),
            "resolve",
            r#"{"id":"a1","url":"","title":"Fight Club","extra":{"slug":"a1"}}"#,
        )
        .await
        .expect("unlock");
        assert_eq!(link, "https://115cdn.com/s/swabc?password=x1y2");
        let paths: Vec<String> = seen
            .lock()
            .expect("log")
            .iter()
            .map(|r| r.split_whitespace().nth(1).unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            paths[1..],
            [
                "/api/open/resources/unlock",
                "/api/public/openapi/oauth/refresh",
                "/api/open/resources/unlock",
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn re0_plugin_connects_from_the_pasted_callback() {
        let (port, _) = fake_server(re0_responder).await;
        let host = ComponentHost::new().expect("host");

        let url = re0_action(&host, re0_ctx(port, &[]), "authorize", "null")
            .await
            .expect("authorize");
        let prefix = format!(
            "http://127.0.0.1:{port}/openapi/authorize?client_id=app_1&redirect_uri=https%3A%2F%2Fm.example.org%2Fre0%2Fcb&scope=meta%20query%20unlock&state="
        );
        let state = url.strip_prefix(&prefix).expect("authorize url");
        assert_eq!(state.len(), 32);
        assert!(state.bytes().all(|b| b.is_ascii_hexdigit()));

        let pending = [
            ("oauth_state", "st1"),
            (
                "callback_url",
                "https://m.example.org/re0/cb?code=c9&state=st1",
            ),
        ];
        let msg = re0_action(&host, re0_ctx(port, &pending), "connect", "null")
            .await
            .expect("connect");
        assert_eq!(msg, "已连接 RE0：alice · 积分 42");

        let forged = [
            ("oauth_state", "st1"),
            (
                "callback_url",
                "https://m.example.org/re0/cb?code=c9&state=other",
            ),
        ];
        match re0_action(&host, re0_ctx(port, &forged), "connect", "null").await {
            Err(PluginHostError::Plugin { code, .. }) => assert_eq!(code, "STATE_MISMATCH"),
            other => panic!("unexpected {other:?}"),
        }
        match re0_action(&host, re0_ctx(port, &[]), "test", "null").await {
            Err(PluginHostError::Plugin { code, .. }) => assert_eq!(code, "NOT_CONNECTED"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
