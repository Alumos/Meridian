//! Official "Torznab 搜索" plugin: searches a Prowlarr or Jackett Torznab endpoint and turns
//! results into magnet links Meridian can hand to a downloader.

wit_bindgen::generate!({
    world: "search-plugin",
    path: "../../crates/meridian-plugin-sdk/wit",
});

use exports::meridian::plugin::search::Guest as Search;
use exports::meridian::plugin::ui_actions::Guest as UiActions;
use meridian::plugin::host_config::get_config;
use meridian::plugin::host_http::{self, HttpRequest, HttpResponse};
use meridian::plugin::host_secrets::get_secret;
use meridian::plugin::types::{MediaKind, PluginError, SearchCandidate, SearchQuery};
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::{Value, json};

struct Torznab;

const RESULT_LIMIT: usize = 100;

fn err(code: &str, message: impl Into<String>, retryable: bool) -> PluginError {
    PluginError {
        code: code.to_owned(),
        message: message.into(),
        retryable,
    }
}

fn config() -> Value {
    serde_json::from_str(&get_config()).unwrap_or(Value::Null)
}

fn config_str(cfg: &Value, key: &str) -> Option<String> {
    cfg.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `…/api` endpoint from what Prowlarr ("Torznab Url") or Jackett ("Copy Torznab Feed") shows.
fn endpoint(cfg: &Value) -> Result<String, PluginError> {
    let base = config_str(cfg, "base_url")
        .ok_or_else(|| err("NOT_CONFIGURED", "请先填写 Torznab 地址", false))?;
    let base = base.split(['?', '#']).next().unwrap_or_default().to_owned();
    Ok(if base.ends_with("/api") {
        base
    } else if base.ends_with('/') {
        format!("{base}api")
    } else {
        format!("{base}/api")
    })
}

fn get(url: &str) -> Result<HttpResponse, PluginError> {
    host_http::send(&HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: vec![("accept".to_owned(), "application/rss+xml, application/xml, */*".to_owned())],
        body: None,
        timeout_ms: Some(15_000),
    })
}

fn api_get(params: &[(&str, String)]) -> Result<Vec<u8>, PluginError> {
    let cfg = config();
    let mut url = endpoint(&cfg)?;
    url.push('?');
    let mut first = true;
    let key = get_secret("api_key")?.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
    let mut all: Vec<(&str, String)> = params.to_vec();
    if let Some(key) = key {
        all.push(("apikey", key));
    }
    for (k, v) in all {
        if !first {
            url.push('&');
        }
        first = false;
        url.push_str(k);
        url.push('=');
        url.push_str(&encode(&v));
    }
    let resp = get(&url)?;
    match resp.status {
        200..=299 => Ok(resp.body),
        401 | 403 => Err(err("AUTH_FAILED", "API Key 不正确", false)),
        s => Err(err(
            "UPSTREAM_ERROR",
            format!("Torznab 服务返回 {s}"),
            s == 429 || s >= 500,
        )),
    }
}

#[derive(Default)]
struct Item {
    title: String,
    guid: String,
    link: String,
    enclosure: String,
    size: Option<u64>,
    indexer: String,
    published: String,
    magnet: String,
    info_hash: String,
    seeders: Option<u64>,
    peers: Option<u64>,
}

#[derive(Clone, Copy)]
enum Field {
    Title,
    Guid,
    Link,
    Size,
    Indexer,
    Published,
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

fn torznab_error(e: &BytesStart<'_>) -> PluginError {
    let code = attr(e, "code").unwrap_or_default();
    let desc = attr(e, "description").unwrap_or_else(|| "未知错误".to_owned());
    match code.as_str() {
        "100" | "101" | "102" => err("AUTH_FAILED", format!("API Key 不正确：{desc}"), false),
        _ => err("UPSTREAM_ERROR", format!("Torznab 返回错误：{desc}"), false),
    }
}

fn parse_items(xml: &[u8]) -> Result<Vec<Item>, PluginError> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut items = Vec::new();
    let mut cur: Option<Item> = None;
    let mut field: Option<Field> = None;
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| err("BAD_RESPONSE", format!("无法解析 Torznab 结果：{e}"), false))?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let local = e.local_name();
                let name = local.as_ref();
                if name == "error" {
                    return Err(torznab_error(e));
                }
                if name == "item" {
                    cur = Some(Item::default());
                    continue;
                }
                let Some(item) = cur.as_mut() else { continue };
                match name {
                    "enclosure" => item.enclosure = attr(e, "url").unwrap_or_default(),
                    "attr" => {
                        let (Some(k), Some(v)) = (attr(e, "name"), attr(e, "value")) else {
                            continue;
                        };
                        match k.as_str() {
                            "magneturl" => item.magnet = v,
                            "infohash" => item.info_hash = v.to_ascii_lowercase(),
                            "seeders" => item.seeders = v.trim().parse().ok(),
                            "peers" => item.peers = v.trim().parse().ok(),
                            "size" if item.size.is_none() => item.size = v.trim().parse().ok(),
                            _ => {}
                        }
                    }
                    _ if matches!(event, Event::Start(_)) => {
                        field = match name {
                            "title" => Some(Field::Title),
                            "guid" => Some(Field::Guid),
                            "link" => Some(Field::Link),
                            "size" => Some(Field::Size),
                            "pubDate" => Some(Field::Published),
                            "jackettindexer" | "prowlarrindexer" | "indexer" => {
                                Some(Field::Indexer)
                            }
                            _ => None,
                        };
                    }
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let (Some(item), Some(f)) = (cur.as_mut(), field) {
                    set_field(item, f, &t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let (Some(item), Some(f)) = (cur.as_mut(), field) {
                    let resolved = match r.resolve_char_ref() {
                        Ok(Some(c)) => c.to_string(),
                        _ => resolve_predefined_entity(&r.xml10_content())
                            .unwrap_or_default()
                            .to_owned(),
                    };
                    set_field(item, f, &resolved);
                }
            }
            Event::CData(t) => {
                if let (Some(item), Some(f)) = (cur.as_mut(), field) {
                    set_field(item, f, &t.xml10_content());
                }
            }
            Event::End(e) => {
                field = None;
                if e.local_name().as_ref() == "item"
                    && let Some(item) = cur.take()
                {
                    items.push(item);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(items)
}

fn set_field(item: &mut Item, field: Field, text: &str) {
    let slot = match field {
        Field::Title => &mut item.title,
        Field::Guid => &mut item.guid,
        Field::Link => &mut item.link,
        Field::Indexer => &mut item.indexer,
        Field::Published => &mut item.published,
        Field::Size => {
            if let Ok(size) = text.trim().parse() {
                item.size = Some(size);
            }
            return;
        }
    };
    // Text arrives in pieces around entity references; fields are trimmed once in `candidate`.
    slot.push_str(text);
}

fn magnet_from_hash(hash: &str, title: &str) -> String {
    format!("magnet:?xt=urn:btih:{hash}&dn={}", encode(title))
}

fn candidate(mut item: Item) -> Option<SearchCandidate> {
    for f in [&mut item.guid, &mut item.link, &mut item.indexer, &mut item.published] {
        *f = f.trim().to_owned();
    }
    let title = item.title.trim().to_owned();
    if title.is_empty() {
        return None;
    }
    let download = if item.enclosure.is_empty() {
        item.link.clone()
    } else {
        item.enclosure.clone()
    };
    let target = if item.magnet.starts_with("magnet:") {
        item.magnet.clone()
    } else if download.starts_with("magnet:") {
        download.clone()
    } else if !item.info_hash.is_empty() {
        magnet_from_hash(&item.info_hash, &title)
    } else {
        download.clone()
    };
    if target.is_empty() {
        return None;
    }
    let id = if item.info_hash.is_empty() {
        if item.guid.is_empty() { target.clone() } else { item.guid.clone() }
    } else {
        item.info_hash.clone()
    };
    Some(SearchCandidate {
        candidate_id: id,
        title,
        size_bytes: item.size,
        resolution: None,
        source_tag: Some(item.indexer).filter(|s| !s.is_empty()),
        subtitle_tag: None,
        magnet_or_url: Some(target),
        share_code: None,
        extra_json: Some(
            json!({
                "seeders": item.seeders,
                "peers": item.peers,
                "info_hash": Some(item.info_hash).filter(|s| !s.is_empty()),
                "published": Some(item.published).filter(|s| !s.is_empty()),
            })
            .to_string(),
        ),
    })
}

fn search(q: &SearchQuery) -> Result<Vec<SearchCandidate>, PluginError> {
    let cfg = config();
    let keyword = q.keyword.trim().to_owned();
    let (mode, default_cats) = match q.kind {
        Some(MediaKind::Movie) => ("movie", "2000"),
        Some(MediaKind::Tv) => ("tvsearch", "5000"),
        Some(MediaKind::Anime) => ("tvsearch", "5070,5000"),
        None => ("search", ""),
    };
    let cats = config_str(&cfg, "categories").unwrap_or_else(|| default_cats.to_owned());
    let mut params: Vec<(&str, String)> = vec![("t", mode.to_owned()), ("limit", RESULT_LIMIT.to_string())];
    if !keyword.is_empty() {
        params.push(("q", keyword));
    }
    if !cats.is_empty() {
        params.push(("cat", cats));
    }
    if mode != "search" {
        if let Some(id) = q.tmdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("tmdbid", id.to_owned()));
        }
        if mode == "movie"
            && let Some(id) = q.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            params.push(("imdbid", id.trim_start_matches("tt").to_owned()));
        }
    }
    if mode == "tvsearch" {
        if let Some(s) = q.season {
            params.push(("season", s.to_string()));
        }
        if let Some(e) = q.episode {
            params.push(("ep", e.to_string()));
        }
    }
    let body = api_get(&params)?;
    let mut out: Vec<SearchCandidate> = parse_items(&body)?
        .into_iter()
        .filter_map(candidate)
        .collect();
    out.truncate(RESULT_LIMIT);
    Ok(out)
}

/// End offset (exclusive) of the bencoded value starting at `i`.
fn bencode_skip(b: &[u8], i: usize, depth: u8) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    match *b.get(i)? {
        b'i' => Some(i + b[i..].iter().position(|&c| c == b'e')? + 1),
        b'l' | b'd' => {
            let mut j = i + 1;
            while *b.get(j)? != b'e' {
                j = bencode_skip(b, j, depth + 1)?;
            }
            Some(j + 1)
        }
        b'0'..=b'9' => {
            let colon = i + b[i..].iter().position(|&c| c == b':')?;
            let len: usize = std::str::from_utf8(&b[i..colon]).ok()?.parse().ok()?;
            let end = colon.checked_add(1)?.checked_add(len)?;
            (end <= b.len()).then_some(end)
        }
        _ => None,
    }
}

/// SHA-1 of the raw `info` dictionary of a `.torrent` file.
fn torrent_info_hash(b: &[u8]) -> Option<String> {
    if b.first() != Some(&b'd') {
        return None;
    }
    let mut j = 1;
    while *b.get(j)? != b'e' {
        let key_end = bencode_skip(b, j, 1)?;
        let colon = j + b[j..key_end].iter().position(|&c| c == b':')?;
        let key = &b[colon + 1..key_end];
        let val_end = bencode_skip(b, key_end, 1)?;
        if key == b"info" {
            return Some(sha1_smol::Sha1::from(&b[key_end..val_end]).digest().to_string());
        }
        j = val_end;
    }
    None
}

/// Turns a Torznab download link into a magnet: follows a same-host redirect to a magnet,
/// or hashes the `.torrent` file it serves.
fn resolve(payload: &Value) -> Result<String, PluginError> {
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("BAD_INPUT", "缺少下载链接", false))?;
    if url.starts_with("magnet:") {
        return Ok(url.to_owned());
    }
    let title = payload.get("title").and_then(Value::as_str).unwrap_or_default();
    let resp = get(url)?;
    if (300..400).contains(&resp.status) {
        let location = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default();
        if location.starts_with("magnet:") {
            return Ok(location);
        }
        return Err(err("UNRESOLVABLE", "下载链接跳转到了其他站点，无法取得磁力链接", false));
    }
    if !(200..300).contains(&resp.status) {
        return Err(err(
            "UPSTREAM_ERROR",
            format!("下载链接返回 {}", resp.status),
            resp.status >= 500,
        ));
    }
    let hash = torrent_info_hash(&resp.body)
        .ok_or_else(|| err("UNRESOLVABLE", "下载链接返回的不是种子文件", false))?;
    Ok(magnet_from_hash(&hash, title))
}

impl Search for Torznab {
    fn search_resources(q: SearchQuery) -> Result<Vec<SearchCandidate>, PluginError> {
        search(&q)
    }
}

impl UiActions for Torznab {
    fn handle_action(action_id: String, payload_json: String) -> Result<String, PluginError> {
        match action_id.as_str() {
            "test" => {
                let body = api_get(&[("t", "caps".to_owned())])?;
                let text = String::from_utf8_lossy(&body);
                if text.contains("<caps") {
                    Ok("连接正常".to_owned())
                } else {
                    Err(err("BAD_RESPONSE", "地址可以访问，但返回的不是 Torznab 接口", false))
                }
            }
            "resolve" => {
                let payload: Value = serde_json::from_str(&payload_json).unwrap_or(Value::Null);
                resolve(&payload)
            }
            other => Err(err("UNKNOWN_ACTION", format!("不支持的操作：{other}"), false)),
        }
    }
}

export!(Torznab);

