//! Tells whether a request comes from the home network, also behind a reverse proxy, a forwarded
//! port or a dynamic DNS name.
//!
//! Every address a request passed through must be a local one. Proxies append the address they
//! saw, so claiming a local address in a header cannot hide a public one. Where the real address
//! is lost (a proxy that does not pass it on, Docker's gateway), the name in the browser's address
//! bar decides, and a public name counts as outside.
//!
//! At home, a device using the public name often shows up with the home's public address. That
//! name also tells which address this is, so both are compared.
//!
//! The answer only decides whether a viewer is asked before converting; it guards nothing.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use serde::Serialize;
use tokio::sync::Mutex;

/// How long the addresses of a home domain are trusted; dynamic DNS changes them now and then.
const LOOKUP_TTL: Duration = Duration::from_mins(2);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_LOOKUPS: usize = 64;
const LOCAL_SUFFIXES: [&str; 7] = [
    ".local",
    ".lan",
    ".home",
    ".internal",
    ".localdomain",
    ".localhost",
    ".home.arpa",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Local,
    Remote,
    /// The real address is hidden and the page was opened through a public name.
    Unknown,
}

/// Where a viewer is, and the address that decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Viewer {
    pub place: Place,
    pub address: Option<IpAddr>,
}

impl Viewer {
    #[must_use]
    pub fn is_local(self) -> bool {
        self.place == Place::Local
    }
}

/// What a request reveals about its sender.
#[derive(Debug, Clone, Default)]
pub struct Connection {
    peer: Option<IpAddr>,
    /// Addresses from the proxies' headers, the client's first; `None` for an unreadable one.
    forwarded: Vec<Option<IpAddr>>,
    /// Hosts the page was opened with.
    names: Vec<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for Connection {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Infallible> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let mut found = Self::new(peer, &parts.headers);
        found.names.extend(parts.uri.host().map(str::to_owned));
        Ok(found)
    }
}

impl Connection {
    fn new(peer: Option<IpAddr>, headers: &HeaderMap) -> Self {
        let values = |name: &str| {
            headers
                .get_all(name)
                .iter()
                .map(|value| value.to_str().unwrap_or("?").to_owned())
                .collect::<Vec<_>>()
        };
        let mut forwarded = Vec::new();
        for line in values("x-forwarded-for") {
            forwarded.extend(line.split(',').map(parse_address));
        }
        for line in values("forwarded") {
            forwarded.extend(line.split([',', ';']).filter_map(|part| {
                let (key, value) = part.trim().split_once('=')?;
                key.eq_ignore_ascii_case("for")
                    .then(|| parse_address(value))
            }));
        }
        for name in ["x-real-ip", "cf-connecting-ip", "true-client-ip"] {
            forwarded.extend(values(name).iter().map(|value| parse_address(value)));
        }

        let mut names = Vec::new();
        for name in ["host", "x-forwarded-host"] {
            for line in values(name) {
                names.extend(line.split(',').map(|host| host_of(host).to_owned()));
            }
        }
        // A proxy may rewrite `Host`, but it leaves what the browser says about the page. Plain
        // GETs carry no `Origin`.
        let page = headers
            .get(header::ORIGIN)
            .or_else(|| headers.get(header::REFERER))
            .and_then(|value| value.to_str().ok());
        names.extend(
            page.filter(|page| *page != "null")
                .map(|page| host_of(page).to_owned()),
        );

        Self {
            peer: peer.map(|ip| ip.to_canonical()),
            forwarded,
            names,
        }
    }

    /// The viewer's address as the proxies report it, else the peer's. For display only.
    #[must_use]
    pub fn client_ip(&self) -> Option<IpAddr> {
        self.forwarded
            .first()
            .copied()
            .flatten()
            .or(self.peer)
            .map(|ip| ip.to_canonical())
    }

    fn judge(&self, home: &[Network]) -> Viewer {
        let at_home = |ip: IpAddr| home.iter().any(|network| network.contains(ip));
        let outside = |address| Viewer {
            place: Place::Remote,
            address,
        };
        let Some(peer) = self.peer else {
            return outside(None);
        };
        for hop in self.forwarded.iter().copied().chain([Some(peer)]) {
            match hop {
                Some(ip) if is_private(ip) || at_home(ip) => {}
                _ => return outside(hop),
            }
        }
        let client = self.forwarded.first().copied().flatten().unwrap_or(peer);
        let hidden = self.forwarded.is_empty() || is_gateway(client);
        let place = if !at_home(client) && hidden && self.names.iter().any(|n| is_public_name(n)) {
            Place::Unknown
        } else {
            Place::Local
        };
        Viewer {
            place,
            address: Some(client),
        }
    }

    fn has_public_hop(&self) -> bool {
        self.forwarded
            .iter()
            .flatten()
            .chain(&self.peer)
            .any(|ip| !is_private(*ip))
    }
}

/// Recognises the home's public addresses by the names pages are opened with.
#[derive(Default)]
pub struct HomeNetworks {
    resolved: Mutex<HashMap<String, Lookup>>,
}

struct Lookup {
    at: Instant,
    addresses: Vec<IpAddr>,
}

impl HomeNetworks {
    pub async fn locate(&self, connection: &Connection) -> Viewer {
        let mut home = Vec::new();
        if connection.has_public_hop() {
            for name in connection.names.iter().filter(|name| is_public_name(name)) {
                home.extend(match name.parse::<IpAddr>() {
                    Ok(ip) => home_addresses(&[ip]),
                    Err(_) => home_addresses(&self.lookup(name).await),
                });
            }
        }
        connection.judge(&home)
    }

    async fn lookup(&self, domain: &str) -> Vec<IpAddr> {
        let mut resolved = self.resolved.lock().await;
        if let Some(known) = resolved.get(domain)
            && known.at.elapsed() < LOOKUP_TTL
        {
            return known.addresses.clone();
        }
        let answer = tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((domain, 0)))
            .await
            .ok()
            .and_then(Result::ok)
            .map(|found| found.map(|address| address.ip()).collect::<Vec<_>>());
        // A failed lookup keeps the last answer.
        let addresses = answer
            .or_else(|| resolved.get(domain).map(|old| old.addresses.clone()))
            .unwrap_or_default();
        // Names come from requests, so keep only a few.
        if resolved.len() >= MAX_LOOKUPS {
            resolved.clear();
        }
        resolved.insert(
            domain.to_owned(),
            Lookup {
                at: Instant::now(),
                addresses: addresses.clone(),
            },
        );
        addresses
    }
}

/// The public addresses a home domain stands for. Devices at home share its IPv4 address and the
/// first half of its IPv6 address. Private answers are left out: one may be the proxy itself.
fn home_addresses(addresses: &[IpAddr]) -> Vec<Network> {
    addresses
        .iter()
        .map(IpAddr::to_canonical)
        .filter(|ip| !is_private(*ip))
        .map(|address| Network {
            address,
            prefix: if address.is_ipv4() { 32 } else { 64 },
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Network {
    address: IpAddr,
    prefix: u32,
}

impl Network {
    fn contains(self, ip: IpAddr) -> bool {
        match (self.address, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let differing = u32::from(a) ^ u32::from(b);
                differing.leading_zeros() >= self.prefix
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let differing = u128::from(a) ^ u128::from(b);
                differing.leading_zeros() >= self.prefix
            }
            _ => false,
        }
    }
}

/// Carrier-grade NAT (`100.64.0.0/10`, also Tailscale) is not home.
fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

/// Routers and Docker's bridges sit at the edge of their network. Nobody watches films there: the
/// address stands for someone else.
fn is_gateway(ip: IpAddr) -> bool {
    ip.is_loopback()
        || match ip {
            IpAddr::V4(ip) => matches!(ip.octets()[3], 1 | 254),
            IpAddr::V6(ip) => ip.segments()[4..] == [0, 0, 0, 1],
        }
}

/// Whether a name (or address) is how one reaches the server from outside.
fn is_public_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return !is_private(ip.to_canonical());
    }
    host.contains('.') && !LOCAL_SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
}

/// `1.2.3.4`, `1.2.3.4:5678`, `[2001:db8::1]:5678`, with quotes or an interface name.
fn parse_address(text: &str) -> Option<IpAddr> {
    let host = host_of(text.trim().trim_matches('"'));
    let host = host.split_once('%').map_or(host, |(ip, _)| ip);
    host.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
}

/// The host in a URL, a `host:port` or an address.
fn host_of(text: &str) -> &str {
    let text = text.trim();
    let text = text.split_once("://").map_or(text, |(_, rest)| rest);
    let text = text.split(['/', '?', '#']).next().unwrap_or(text);
    if let Some(rest) = text.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match text.split_once(':') {
        // More than one colon is a bare IPv6 address.
        Some((host, port)) if !port.contains(':') => host,
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};

    fn place(peer: &str, headers: &[(&str, &str)], home: &[&str]) -> Place {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        let home: Vec<_> = home.iter().map(|ip| ip.parse().unwrap()).collect();
        let home = home_addresses(&home);
        Connection::new(Some(peer.parse().unwrap()), &map)
            .judge(&home)
            .place
    }

    #[test]
    fn direct_connections() {
        let lan = [("host", "192.168.1.10:8080")];
        assert_eq!(place("192.168.1.20", &lan, &[]), Place::Local);
        assert_eq!(place("::ffff:192.168.1.20", &lan, &[]), Place::Local);
        assert_eq!(
            place("192.168.1.20", &[("host", "nas:8080")], &[]),
            Place::Local
        );
        assert_eq!(
            place("192.168.1.20", &[("host", "nas.lan")], &[]),
            Place::Local
        );
        // Docker hides the viewer behind its gateway; the address bar shows they are at home.
        assert_eq!(place("172.17.0.1", &lan, &[]), Place::Local);
        assert_eq!(place("203.0.113.9", &lan, &[]), Place::Remote);
        assert_eq!(place("100.64.3.4", &lan, &[]), Place::Remote);
    }

    #[test]
    fn forwarded_ports() {
        let ddns = [("host", "home.example.com:18443")];
        assert_eq!(place("203.0.113.9", &ddns, &[]), Place::Remote);
        assert_eq!(place("172.17.0.1", &ddns, &[]), Place::Unknown);
        assert_eq!(place("192.168.1.1", &ddns, &[]), Place::Unknown);
        assert_eq!(
            place("172.17.0.1", &[("host", "198.51.100.7:9000")], &[]),
            Place::Unknown
        );
        // Back in through the router, the viewer shows up with the home's own address.
        let own = ["198.51.100.7"];
        assert_eq!(place("198.51.100.7", &ddns, &own), Place::Local);
        assert_eq!(place("203.0.113.9", &ddns, &own), Place::Remote);
    }

    #[test]
    fn reverse_proxies() {
        let via =
            |client: &'static str| [("host", "movies.example.com"), ("x-forwarded-for", client)];
        assert_eq!(place("172.18.0.1", &via("192.168.1.20"), &[]), Place::Local);
        assert_eq!(place("172.18.0.1", &via("203.0.113.9"), &[]), Place::Remote);
        assert_eq!(
            place("172.18.0.1", &via("192.168.1.20, 172.19.0.2"), &[]),
            Place::Local
        );
        // A forged entry stays next to the address the proxy saw.
        assert_eq!(
            place("172.18.0.1", &via("192.168.1.20, 203.0.113.9"), &[]),
            Place::Remote
        );
        assert_eq!(place("172.18.0.1", &via("unknown"), &[]), Place::Remote);
        // The proxy itself only saw a gateway.
        assert_eq!(place("172.18.0.1", &via("172.17.0.1"), &[]), Place::Unknown);
        assert_eq!(
            place(
                "172.18.0.1",
                &[("forwarded", "for=\"[2001:db8::7]:4711\";proto=https")],
                &[]
            ),
            Place::Remote
        );
        assert_eq!(
            place(
                "172.18.0.1",
                &[("x-real-ip", "192.168.1.20"), ("host", "a.example.com")],
                &[]
            ),
            Place::Local
        );
        assert_eq!(
            place(
                "172.18.0.1",
                &[
                    ("x-forwarded-for", "192.168.1.2"),
                    ("cf-connecting-ip", "203.0.113.9")
                ],
                &[]
            ),
            Place::Remote
        );
    }

    #[test]
    fn proxies_that_tell_nothing() {
        assert_eq!(
            place("192.168.1.5", &[("host", "movies.example.com")], &[]),
            Place::Unknown
        );
        // nginx rewrites `Host` by default; the browser still names the page.
        let rewritten = [
            ("host", "192.168.1.10:8080"),
            ("origin", "https://movies.example.com:8443"),
        ];
        assert_eq!(place("192.168.1.5", &rewritten, &[]), Place::Unknown);
        let get = [
            ("host", "192.168.1.10:8080"),
            ("referer", "https://movies.example.com/cinema"),
        ];
        assert_eq!(place("192.168.1.5", &get, &[]), Place::Unknown);
        let local = [
            ("host", "192.168.1.10:8080"),
            ("origin", "http://192.168.1.10:8080"),
        ];
        assert_eq!(place("192.168.1.5", &local, &[]), Place::Local);
    }

    #[test]
    fn home_domain_matches_devices_behind_it() {
        let answers =
            ["198.51.100.7", "2001:db8:1:2::10", "192.168.1.10"].map(|a| a.parse().unwrap());
        let home = home_addresses(&answers);
        let holds = |ip: &str| home.iter().any(|n| n.contains(ip.parse().unwrap()));
        assert!(holds("198.51.100.7"));
        assert!(!holds("198.51.100.8"));
        assert!(holds("2001:db8:1:2:aaaa::1"));
        assert!(!holds("2001:db8:1:3::1"));
        assert!(!holds("192.168.1.10"));
    }
}
