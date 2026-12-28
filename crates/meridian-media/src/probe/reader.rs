//! Bounded random access for native probing; no signed URL in errors.

use std::collections::VecDeque;
use std::io::SeekFrom;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use meridian_core::outbound::{error_chain, shared_default_client};
use reqwest::{StatusCode, Url, header};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::{RECONNECT_DELAYS, log_lost_connection};

const BLOCK: usize = 128 * 1024;
const CACHE_BLOCKS: usize = 4;
const MAX_READS: usize = 6;
const MAX_BYTES: usize = 1024 * 1024;
/// Disc images: many small structures scattered over the first megabytes, so smaller blocks,
/// more of them, and a larger total.
pub(super) const DISC_BUDGET: Budget = Budget {
    block: 64 * 1024,
    cache_blocks: 32,
    max_reads: 48,
    max_bytes: 3 * 1024 * 1024,
};
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const UPSTREAM_DENIED: &str = "upstream denied the ranged request";
/// Dropped again after every reconnect.
pub(super) const CONNECTION_LOST: &str = "range connection lost";

/// How much one reader may fetch: block size, cached blocks, requests and total bytes.
#[derive(Clone, Copy)]
pub(super) struct Budget {
    block: usize,
    cache_blocks: usize,
    max_reads: usize,
    max_bytes: usize,
}

const DEFAULT_BUDGET: Budget = Budget {
    block: BLOCK,
    cache_blocks: CACHE_BLOCKS,
    max_reads: MAX_READS,
    max_bytes: MAX_BYTES,
};

pub(super) struct AsyncRangeReader {
    source: Source,
    len: u64,
    budget: Budget,
    blocks: VecDeque<(u64, Bytes)>,
    reads: usize,
    bytes_left: usize,
    reconnects: usize,
}

enum Source {
    Local(tokio::fs::File),
    Http {
        url: Url,
        user_agent: String,
    },
    #[cfg(test)]
    Memory(Bytes),
}

impl AsyncRangeReader {
    fn new(source: Source, len: u64) -> Self {
        Self {
            source,
            len,
            budget: DEFAULT_BUDGET,
            blocks: VecDeque::new(),
            reads: 0,
            bytes_left: MAX_BYTES,
            reconnects: 0,
        }
    }

    /// Replaces the default budget; call before the first read.
    pub(super) fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self.bytes_left = budget.max_bytes;
        self
    }

    pub(super) async fn local(path: &str) -> Result<Self, &'static str> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "cannot open local media")?;
        let metadata = file
            .metadata()
            .await
            .map_err(|_| "cannot stat local media")?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("not a nonempty local file");
        }
        Ok(Self::new(Source::Local(file), metadata.len()))
    }

    pub(super) fn http(url: &str, user_agent: &str, len: u64) -> Result<Self, &'static str> {
        let url = Url::parse(url).map_err(|_| "invalid media URL")?;
        if !matches!(url.scheme(), "http" | "https") || len == 0 {
            return Err("unsupported URL or unknown media size");
        }
        Ok(Self::new(
            Source::Http {
                url,
                user_agent: user_agent.to_owned(),
            },
            len,
        ))
    }

    #[cfg(test)]
    pub(super) fn memory(data: Vec<u8>) -> Self {
        let len = data.len() as u64;
        Self::new(Source::Memory(Bytes::from(data)), len)
    }

    pub(super) const fn len(&self) -> u64 {
        self.len
    }

    pub(super) async fn read(&mut self, offset: u64, count: usize) -> Result<Bytes, &'static str> {
        let end = offset.checked_add(count as u64).ok_or("invalid range")?;
        if end > self.len || count > self.budget.max_bytes {
            return Err("range outside byte budget or file");
        }
        if count == 0 {
            return Ok(Bytes::new());
        }
        let block = self.budget.block as u64;
        let mut position = offset;
        let mut output = BytesMut::new();
        while position < end {
            let start = position / block * block;
            let data = self.block(start).await?;
            let from = usize::try_from(position - start).map_err(|_| "invalid range")?;
            let take = usize::try_from(end - position)
                .map_err(|_| "invalid range")?
                .min(data.len() - from);
            if position == offset && take == count {
                return Ok(data.slice(from..from + take));
            }
            output.extend_from_slice(&data[from..from + take]);
            position += take as u64;
        }
        Ok(output.freeze())
    }

    async fn block(&mut self, start: u64) -> Result<Bytes, &'static str> {
        if let Some(index) = self.blocks.iter().position(|(key, _)| *key == start)
            && let Some(entry) = self.blocks.remove(index)
        {
            let data = entry.1.clone();
            self.blocks.push_back(entry);
            return Ok(data);
        }
        let size = usize::try_from((self.len - start).min(self.budget.block as u64))
            .map_err(|_| "invalid range")?;
        if self.reads >= self.budget.max_reads || size > self.bytes_left {
            return Err("range read budget exceeded");
        }
        self.reads += 1;
        self.bytes_left -= size;
        let data = match &mut self.source {
            Source::Local(file) => {
                file.seek(SeekFrom::Start(start))
                    .await
                    .map_err(|_| "local seek failed")?;
                let mut data = vec![0; size];
                file.read_exact(&mut data)
                    .await
                    .map_err(|_| "local read failed")?;
                Bytes::from(data)
            }
            Source::Http { url, user_agent } => loop {
                let reason = match http_block(url, user_agent, self.len, start, size).await {
                    Ok(data) => break data,
                    Err(Trouble::Answer(reason)) => return Err(reason),
                    Err(Trouble::Connection(reason)) => reason,
                };
                let Some(&delay) = RECONNECT_DELAYS.get(self.reconnects) else {
                    return Err(CONNECTION_LOST);
                };
                self.reconnects += 1;
                log_lost_connection(url.as_str(), &reason, self.reconnects);
                tokio::time::sleep(delay).await;
            },
            #[cfg(test)]
            Source::Memory(data) => {
                let from = usize::try_from(start).map_err(|_| "invalid range")?;
                data.slice(from..from + size)
            }
        };
        if self.blocks.len() >= self.budget.cache_blocks {
            self.blocks.pop_front();
        }
        self.blocks.push_back((start, data.clone()));
        Ok(data)
    }
}

enum Trouble {
    /// No answer, or one cut short; worth another connection.
    Connection(String),
    Answer(&'static str),
}

impl From<&'static str> for Trouble {
    fn from(reason: &'static str) -> Self {
        Self::Answer(reason)
    }
}

async fn http_block(
    url: &Url,
    ua: &str,
    total: u64,
    start: u64,
    size: usize,
) -> Result<Bytes, Trouble> {
    let lost = |err: reqwest::Error| Trouble::Connection(error_chain(&err.without_url()));
    let end = start + size as u64 - 1;
    let mut res = shared_default_client()
        .map_err(|_| "HTTP client unavailable")?
        .get(url.clone())
        .timeout(REQUEST_TIMEOUT)
        .header(header::USER_AGENT, ua)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::RANGE, format!("bytes={start}-{end}"))
        .send()
        .await
        .map_err(lost)?;
    if matches!(
        res.status(),
        StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::PROXY_AUTHENTICATION_REQUIRED
    ) {
        return Err(UPSTREAM_DENIED.into());
    }
    if res.status() != StatusCode::PARTIAL_CONTENT {
        return Err("server did not return partial content".into());
    }
    if res
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err("unexpected content encoding".into());
    }
    let expected = format!("bytes {start}-{end}/{total}");
    if res
        .headers()
        .get(header::CONTENT_RANGE)
        .is_none_or(|actual| actual.as_bytes() != expected.as_bytes())
    {
        return Err("unexpected Content-Range".into());
    }
    if res
        .content_length()
        .is_some_and(|content_length| content_length != size as u64)
    {
        return Err("unexpected range length".into());
    }
    let mut data = BytesMut::with_capacity(size);
    while let Some(chunk) = res.chunk().await.map_err(lost)? {
        if chunk.len() > size - data.len() {
            return Err("range body exceeded declared size".into());
        }
        data.extend_from_slice(&chunk);
    }
    if data.len() != size {
        return Err(Trouble::Connection("数据不完整".to_owned()));
    }
    Ok(data.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    #[tokio::test]
    async fn validates_ranged_response_and_reuses_blocks() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video.mp4"))
            .and(header("Range", "bytes=0-11"))
            .and(header("User-Agent", "Pinned-UA"))
            .and(header("Accept-Encoding", "identity"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 0-11/12")
                    .set_body_bytes(b"abcdefghijkl"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut reader =
            AsyncRangeReader::http(&format!("{}/video.mp4", server.uri()), "Pinned-UA", 12)
                .unwrap();
        assert_eq!(&reader.read(2, 4).await.unwrap()[..], b"cdef");
        assert_eq!(&reader.read(9, 3).await.unwrap()[..], b"jkl");
        assert!(reader.read(11, 2).await.is_err());
        assert!(reader.read(u64::MAX, 2).await.is_err());
    }

    #[tokio::test]
    async fn rejects_full_responses_bad_ranges_and_nonidentity_encoding() {
        let server = MockServer::start().await;
        for (index, response, error) in [
            (
                1,
                ResponseTemplate::new(200),
                "server did not return partial content",
            ),
            (
                2,
                ResponseTemplate::new(206).insert_header("Content-Range", "bytes 0-11/13"),
                "unexpected Content-Range",
            ),
            (
                3,
                ResponseTemplate::new(206).insert_header("Content-Encoding", "gzip"),
                "unexpected content encoding",
            ),
            (4, ResponseTemplate::new(429), UPSTREAM_DENIED),
        ] {
            let name = format!("/{index}");
            Mock::given(path(name.as_str()))
                .respond_with(response)
                .mount(&server)
                .await;
            let mut reader =
                AsyncRangeReader::http(&format!("{}{name}", server.uri()), "Pinned-UA", 12)
                    .unwrap();
            assert_eq!(reader.read(0, 1).await.unwrap_err(), error);
        }
    }

    #[tokio::test]
    async fn dropped_connections_are_told_apart_from_refusals() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..=RECONNECT_DELAYS.len() {
                drop(listener.accept().await.unwrap());
            }
        });
        let mut reader = AsyncRangeReader::http(&url, "Pinned-UA", 12).unwrap();
        assert_eq!(reader.read(0, 1).await.unwrap_err(), CONNECTION_LOST);
        // Every allowed connection was used.
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_read_over_budget_without_network() {
        let mut reader =
            AsyncRangeReader::http("http://127.0.0.1:1/x", "Pinned-UA", u64::MAX).unwrap();
        assert!(reader.read(0, MAX_BYTES + 1).await.is_err());
        reader.reads = MAX_READS;
        assert_eq!(
            reader.read(0, 1).await.unwrap_err(),
            "range read budget exceeded"
        );
        reader.reads = 0;
        reader.bytes_left = BLOCK - 1;
        assert_eq!(
            reader.read(0, 1).await.unwrap_err(),
            "range read budget exceeded"
        );
    }
}
