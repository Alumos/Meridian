//! Process-wide outbound proxy for HTTP clients that reach the public internet
//! (`TMDb`, image CDN, Bangumi, AI endpoints, plugins, registry update checks).
//!
//! Clients built with [`client_builder`] consult the current proxy on every request,
//! so a change from the console applies without rebuilding them. Routing decisions belong
//! to the proxy itself; only targets a remote proxy cannot reach (loopback, private
//! addresses, single-label docker service names) connect directly.

use std::net::IpAddr;
use std::sync::RwLock;
use std::time::Duration;

use reqwest::{Client, ClientBuilder, Proxy, Url};

struct ConsoleProxyState {
    generation: u64,
    proxy: Option<Url>,
    client: Option<Client>,
    no_redirect: Option<Client>,
}

static CONSOLE_STATE: RwLock<ConsoleProxyState> = RwLock::new(ConsoleProxyState {
    generation: 0,
    proxy: None,
    client: None,
    no_redirect: None,
});

const LOCAL_SUFFIXES: &[&str] = &[".localhost", ".local"];

/// Replaces the active proxy; `None` makes every client connect directly.
pub fn set_proxy(proxy: Option<Url>) {
    let mut state = CONSOLE_STATE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.proxy != proxy {
        state.generation = state.generation.wrapping_add(1);
        state.proxy = proxy;
        state.client = None;
        state.no_redirect = None;
    }
}

/// Whether a proxy is currently configured.
#[must_use]
pub fn proxy_active() -> bool {
    CONSOLE_STATE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .proxy
        .is_some()
}

/// A `reqwest` client builder routed through the console proxy for public hosts.
pub fn client_builder() -> ClientBuilder {
    Client::builder().proxy(Proxy::custom(route))
}

fn route(target: &Url) -> Option<Url> {
    if is_direct(target) {
        return None;
    }
    CONSOLE_STATE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .proxy
        .clone()
}

fn pooled(builder: ClientBuilder) -> ClientBuilder {
    builder
        .pool_max_idle_per_host(4)
        .pool_idle_timeout(Duration::from_mins(1))
        .connect_timeout(Duration::from_secs(15))
}

/// A pooled console-routed client. Acquire it when starting a request, not at service creation.
pub fn shared_client() -> Result<Client, reqwest::Error> {
    console_client(false)
}

/// A pooled console-routed client that never follows redirects.
pub fn shared_no_redirect_client() -> Result<Client, reqwest::Error> {
    console_client(true)
}

fn console_client(no_redirect: bool) -> Result<Client, reqwest::Error> {
    loop {
        let (generation, proxy) = {
            let state = CONSOLE_STATE
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let client = if no_redirect {
                &state.no_redirect
            } else {
                &state.client
            };
            if let Some(client) = client {
                return Ok(client.clone());
            }
            (state.generation, state.proxy.clone())
        };
        // Hyper pools by origin, not proxy. Bind each pool to a routing snapshot.
        let mut builder = pooled(Client::builder().proxy(Proxy::custom(move |target| {
            if is_direct(target) {
                None
            } else {
                proxy.clone()
            }
        })));
        if no_redirect {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        let client = builder.build()?;
        let mut state = CONSOLE_STATE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.generation == generation {
            let slot = if no_redirect {
                &mut state.no_redirect
            } else {
                &mut state.client
            };
            return Ok(slot.get_or_insert(client).clone());
        }
    }
}

/// A pooled client using reqwest's default environment/system proxy configuration.
pub fn shared_default_client() -> Result<Client, reqwest::Error> {
    static CLIENT: RwLock<Option<Client>> = RwLock::new(None);
    if let Some(client) = CLIENT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        return Ok(client.clone());
    }
    let mut slot = CLIENT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(client) = slot.as_ref() {
        return Ok(client.clone());
    }
    let client = pooled(Client::builder()).build()?;
    *slot = Some(client.clone());
    Ok(client)
}

/// Joins an error with its sources so the console shows the actual cause (refused, 407…).
#[must_use]
pub fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let part = cause.to_string();
        if !text.contains(&part) {
            text.push('：');
            text.push_str(&part);
        }
        source = cause.source();
    }
    text
}

/// Whether `target` must bypass the proxy (loopback, LAN, single-label docker names).
#[must_use]
pub fn is_direct(target: &Url) -> bool {
    match target.host() {
        Some(url::Host::Ipv4(ip)) => is_local_ip(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_local_ip(IpAddr::V6(ip)),
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            !host.contains('.') || LOCAL_SUFFIXES.iter().any(|s| host.ends_with(s))
        }
        None => true,
    }
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_local_ip(IpAddr::V4(v4)))
        }
    }
}

/// Parses a console proxy address (`http`, `https`, `socks5`, `socks5h`; scheme defaults to `http`).
///
/// Path, query and credentials are dropped; credentials are configured separately.
pub fn parse_proxy_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("请填写代理地址".to_owned());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|_| "代理地址格式不正确".to_owned())?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err("只支持 http、https、socks5 代理".to_owned());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("代理地址缺少主机名".to_owned());
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// Adds Basic credentials to a proxy URL parsed by [`parse_proxy_url`].
#[must_use]
pub fn with_credentials(mut url: Url, username: &str, password: Option<&str>) -> Url {
    let username = username.trim();
    if !username.is_empty() {
        let _ = url.set_username(username);
        let _ = url.set_password(password.filter(|p| !p.is_empty()));
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(s: &str) -> bool {
        is_direct(&Url::parse(s).expect("url"))
    }

    #[test]
    fn keeps_lan_and_docker_names_direct() {
        for url in [
            "http://127.0.0.1:8080/x",
            "http://192.168.1.20:9696",
            "http://10.0.0.5",
            "http://172.20.0.3:8096",
            "http://100.100.1.1",
            "http://[::1]:80",
            "http://[fd00::1]",
            "http://updater:8080/v1/update",
            "http://nas.local:8096",
        ] {
            assert!(direct(url), "{url} should be direct");
        }
        for url in [
            "https://api.themoviedb.org/3/movie/1",
            "https://image.tmdb.org/t/p/w500/a.jpg",
            "https://api.bgm.tv/v0/subjects/1",
            "https://ghcr.io/v2/",
            "https://8.8.8.8",
            "https://webapi.115.com/files",
        ] {
            assert!(!direct(url), "{url} should use the proxy");
        }
    }

    #[test]
    fn parses_proxy_addresses() {
        assert_eq!(
            parse_proxy_url("192.168.1.2:7890").expect("bare").as_str(),
            "http://192.168.1.2:7890/"
        );
        assert_eq!(
            parse_proxy_url(" socks5://u:p@proxy.lan:1080/x?y ")
                .expect("socks")
                .as_str(),
            "socks5://proxy.lan:1080"
        );
        assert!(parse_proxy_url("ftp://a:1").is_err());
        assert!(parse_proxy_url("").is_err());
        let url = with_credentials(
            parse_proxy_url("http://h:1").expect("h"),
            "me",
            Some("p@ss"),
        );
        assert_eq!(url.username(), "me");
        assert_eq!(url.password(), Some("p%40ss"));
    }

    #[tokio::test]
    async fn switches_proxy_pools_without_reusing_old_connections() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        async fn proxy(
            body: &'static str,
            requests: usize,
        ) -> (Url, tokio::task::JoinHandle<Vec<String>>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                let (sock, _) = listener.accept().await.expect("accept");
                let mut sock = BufReader::new(sock);
                let mut heads = Vec::new();
                for _ in 0..requests {
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        assert_ne!(sock.read_line(&mut line).await.expect("read"), 0);
                        if line == "\r\n" {
                            break;
                        }
                        head.push_str(&line);
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: keep-alive\r\n\r\n{body}",
                        body.len()
                    );
                    sock.get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .expect("write");
                    heads.push(head);
                }
                // Keep the accepted socket alive across the settings switchover.
                let _ = sock.read_line(&mut String::new()).await;
                heads
            });
            (parse_proxy_url(&addr.to_string()).expect("proxy"), server)
        }

        struct ResetProxy;
        impl Drop for ResetProxy {
            fn drop(&mut self) {
                set_proxy(None);
            }
        }

        let _reset = ResetProxy;
        let (first, first_server) = proxy("first", 2).await;
        let (second, second_server) = proxy("second", 1).await;
        set_proxy(Some(with_credentials(first, "me", Some("secret"))));
        let destination = "http://meridian-proxy-test.example/ping";
        let fetch = || async {
            shared_client()
                .expect("client")
                .get(destination)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .expect("send")
                .text()
                .await
                .expect("body")
        };
        assert_eq!(fetch().await, "first");
        assert_eq!(fetch().await, "first");
        // Holding the older handle keeps its idle connection alive during the next request.
        let previous = shared_client().expect("first pool");
        set_proxy(Some(second));
        assert_eq!(fetch().await, "second");
        drop(previous);
        set_proxy(None);
        let heads = tokio::time::timeout(Duration::from_secs(3), first_server)
            .await
            .expect("first proxy closed")
            .expect("first proxy task");
        assert_eq!(heads.len(), 2);
        for head in heads {
            assert!(
                head.starts_with("GET http://meridian-proxy-test.example/ping HTTP/1.1"),
                "{head}"
            );
            assert!(
                head.to_ascii_lowercase()
                    .contains("proxy-authorization: basic bwu6c2vjcmv0"),
                "{head}"
            );
        }
        let heads = tokio::time::timeout(Duration::from_secs(3), second_server)
            .await
            .expect("second proxy closed")
            .expect("second proxy task");
        assert_eq!(heads.len(), 1);
        assert!(
            !heads[0]
                .to_ascii_lowercase()
                .contains("proxy-authorization")
        );
    }
}
