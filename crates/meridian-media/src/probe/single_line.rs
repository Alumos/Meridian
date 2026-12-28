//! Lets `ffprobe` read a remote file over one steady connection.
//!
//! On its own `ffprobe` asks for everything up to the end of the file, cuts that off, and opens
//! another connection beside the old one for every jump: up to three per file, and 115 resets
//! connections that read one link at the same time. Here it reads from a loopback address, while
//! Meridian fetches short complete ranges one after another over its pooled keep-alive
//! connection, which the next file on the same CDN host goes on using.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::stream;
use meridian_core::outbound::{error_chain, shared_default_client};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use super::{RECONNECT_DELAYS, log_lost_connection};
use crate::mkv_text::hide_large_attachments;

/// Ranges start small, since most files are understood from their first bytes, and grow.
const FIRST_PIECE: u64 = 256 * 1024;
const LARGEST_PIECE: u64 = 2 * 1024 * 1024;
/// Most that one probe may read; `ffprobe` itself stops at about 10 MB of media.
const MAX_BYTES: usize = 48 * 1024 * 1024;
const PIECE_TIMEOUT: Duration = Duration::from_secs(12);

struct Remote {
    url: String,
    user_agent: String,
    /// Held while a range is fetched, so there is never a second connection.
    fetched: Mutex<Fetched>,
    error: StdMutex<Option<String>>,
    /// The probe is over: a read still under way must not connect again.
    closed: AtomicBool,
}

#[derive(Default)]
struct Fetched {
    total: Option<u64>,
    pieces: Vec<(u64, Bytes)>,
    bytes: usize,
    next_len: u64,
    /// Connections opened again so far, over the whole probe.
    reconnects: usize,
    /// See [`hide_large_attachments`].
    next_element: Option<u64>,
}

/// A remote file served on loopback for as long as this lives.
pub(super) struct SingleLine {
    remote: Arc<Remote>,
    server: JoinHandle<()>,
    address: String,
}

impl Drop for SingleLine {
    fn drop(&mut self) {
        self.remote.closed.store(true, Ordering::Relaxed);
        self.server.abort();
    }
}

impl SingleLine {
    pub(super) async fn open(url: &str, user_agent: &str) -> io::Result<Self> {
        let remote = Arc::new(Remote {
            url: url.to_owned(),
            user_agent: user_agent.to_owned(),
            fetched: Mutex::new(Fetched {
                next_len: FIRST_PIECE,
                ..Fetched::default()
            }),
            error: StdMutex::new(None),
            closed: AtomicBool::new(false),
        });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = format!("http://{}/media", listener.local_addr()?);
        let app = axum::Router::new()
            .route("/media", axum::routing::get(serve))
            .with_state(Arc::clone(&remote));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            remote,
            server,
            address,
        })
    }

    pub(super) fn address(&self) -> &str {
        &self.address
    }

    /// Why reading the remote file failed, if it did.
    pub(super) fn error(&self) -> Option<String> {
        self.remote
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn serve(State(remote): State<Arc<Remote>>, headers: HeaderMap) -> Response {
    let start = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .strip_prefix("bytes=")?
                .split('-')
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(0_u64);
    let answer = |status| Response::builder().status(status);
    let first = piece(&remote, start).await;
    let Ok((first, total)) = first else {
        return answer(StatusCode::BAD_GATEWAY)
            .body(Body::empty())
            .unwrap_or_default();
    };
    if start >= total {
        return answer(StatusCode::RANGE_NOT_SATISFIABLE)
            .body(Body::empty())
            .unwrap_or_default();
    }
    let next = start + first.len() as u64;
    let rest = stream::try_unfold((remote, next), move |(remote, at)| async move {
        if at >= total {
            return Ok::<_, io::Error>(None);
        }
        let (bytes, _) = piece(&remote, at).await?;
        let next = at + bytes.len() as u64;
        Ok(Some((bytes, (remote, next))))
    });
    let body = futures_util::StreamExt::chain(stream::iter([Ok(first)]), rest);
    answer(StatusCode::PARTIAL_CONTENT)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total - start)
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{total}", total - 1),
        )
        .body(Body::from_stream(body))
        .unwrap_or_default()
}

/// The bytes from `at` on, as far as one range goes, and the file's length. A range is always
/// read to its end, even when `ffprobe` has moved on: that keeps the connection usable.
async fn piece(remote: &Arc<Remote>, at: u64) -> io::Result<(Bytes, u64)> {
    let remote = Arc::clone(remote);
    tokio::spawn(async move {
        let mut fetched = remote.fetched.lock().await;
        let result = fetched.piece(&remote, at).await;
        if let Err(reason) = &result {
            remote
                .error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| reason.clone());
        }
        result.map_err(io::Error::other)
    })
    .await
    .map_err(io::Error::other)?
}

impl Fetched {
    /// Where the probe read, as (start, length), with ranges that follow on joined.
    fn runs(&self) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for (start, bytes) in &self.pieces {
            let len = bytes.len() as u64;
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == *start => last.1 += len,
                _ => runs.push((*start, len)),
            }
        }
        runs
    }

    async fn piece(&mut self, remote: &Remote, at: u64) -> Result<(Bytes, u64), String> {
        if let Some(total) = self.total {
            if at >= total {
                return Ok((Bytes::new(), total));
            }
            for (start, bytes) in &self.pieces {
                if let Some(skip) = at.checked_sub(*start)
                    && skip < bytes.len() as u64
                {
                    let skip = usize::try_from(skip).map_err(|err| err.to_string())?;
                    return Ok((bytes.slice(skip..), total));
                }
            }
        }
        // Once a read failed, asking on would only add connections.
        if let Some(reason) = remote
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Err(reason);
        }
        if self.bytes >= MAX_BYTES {
            tracing::warn!(reads = ?self.runs(), "a probe read too much without an answer");
            return Err("探测读取的数据超过上限".to_owned());
        }
        let last = self
            .total
            .map_or(u64::MAX, |total| total - 1)
            .min(at + self.next_len - 1);
        let (bytes, total) = loop {
            let reason = match remote.fetch(at, last).await {
                Ok(got) => break got,
                Err(Trouble::Answer(reason)) => return Err(reason),
                Err(Trouble::Connection(reason)) => reason,
            };
            let Some(&delay) = RECONNECT_DELAYS.get(self.reconnects) else {
                return Err(reason);
            };
            self.reconnects += 1;
            log_lost_connection(&remote.url, &reason, self.reconnects);
            tokio::time::sleep(delay).await;
            if remote.closed.load(Ordering::Relaxed) {
                return Err(reason);
            }
        };
        self.total = Some(total);
        self.bytes += bytes.len();
        self.next_element.get_or_insert(at);
        let bytes = hide_large_attachments(bytes, at, &mut self.next_element);
        self.next_len = (self.next_len * 2).min(LARGEST_PIECE);
        self.pieces.push((at, bytes.clone()));
        Ok((bytes, total))
    }
}

/// Texts that [`crate::MediaError::is_transient_link_error`] tells apart.
enum Trouble {
    /// No answer, or one cut short.
    Connection(String),
    Answer(String),
}

impl Remote {
    async fn fetch(&self, first: u64, last: u64) -> Result<(Bytes, u64), Trouble> {
        let broken = |err: reqwest::Error| {
            Trouble::Connection(if err.is_timeout() {
                "timed out".to_owned()
            } else {
                format!("I/O error: {}", error_chain(&err.without_url()))
            })
        };
        let response = shared_default_client()
            .map_err(broken)?
            .get(&self.url)
            .timeout(PIECE_TIMEOUT)
            .header(header::USER_AGENT, &self.user_agent)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, format!("bytes={first}-{last}"))
            .send()
            .await
            .map_err(broken)?;
        let status = response.status();
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(Trouble::Answer(match status.as_u16() {
                401 | 407 | 429 => format!("上游拒绝读取（{}）", status.as_u16()),
                200 => "网盘没有按范围返回数据".to_owned(),
                code if code >= 500 => format!("server returned {code}"),
                _ => status.to_string(),
            }));
        }
        let total = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .strip_prefix(&format!("bytes {first}-"))?
                    .split_once('/')?
                    .1
                    .parse::<u64>()
                    .ok()
            })
            .ok_or_else(|| Trouble::Answer("网盘返回的数据范围不对".to_owned()))?;
        let bytes = response.bytes().await.map_err(broken)?;
        if bytes.len() as u64 != (last + 1).min(total) - first {
            return Err(Trouble::Connection("I/O error: 数据不完整".to_owned()));
        }
        Ok((bytes, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A keep-alive server for `data` that resets its first `resets` connections and counts them.
    async fn cdn(data: Vec<u8>, resets: usize) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/film?sig=secret", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        let data = Arc::new(data);
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                if count.fetch_add(1, Ordering::SeqCst) < resets {
                    continue;
                }
                let data = Arc::clone(&data);
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while let Ok(byte) = socket.read_u8().await {
                        head.push(byte);
                        if !head.ends_with(b"\r\n\r\n") {
                            continue;
                        }
                        let text = String::from_utf8(std::mem::take(&mut head)).unwrap();
                        let text = text.to_ascii_lowercase();
                        let range = text.split("range: bytes=").nth(1).unwrap();
                        let (a, b) = range.lines().next().unwrap().split_once('-').unwrap();
                        let a: usize = a.parse().unwrap();
                        let b = b.parse::<usize>().unwrap().min(data.len() - 1);
                        let answer = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{}\r\n\r\n",
                            b - a + 1,
                            data.len()
                        );
                        socket.write_all(answer.as_bytes()).await.unwrap();
                        socket.write_all(&data[a..=b]).await.unwrap();
                    }
                });
            }
        });
        (url, connections)
    }

    fn sample() -> Vec<u8> {
        (0..=250).cycle().take(5 * 1024 * 1024 + 7).collect()
    }

    async fn read(line: &SingleLine, range: &str) -> reqwest::Result<Bytes> {
        reqwest::Client::new()
            .get(line.address())
            .header("Range", range)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await
    }

    #[tokio::test]
    async fn jumping_around_two_files_takes_one_connection() {
        let data = sample();
        let (url, connections) = cdn(data.clone(), 0).await;
        for _ in 0..2 {
            let line = SingleLine::open(&url, "ua").await.unwrap();
            // Reads a little and leaves, as ffprobe does before it jumps to the tail.
            let head = reqwest::get(line.address()).await.unwrap();
            assert_eq!(head.content_length(), Some(data.len() as u64));
            drop(head);
            let tail = data.len() - 1000;
            let got = read(&line, &format!("bytes={tail}-")).await.unwrap();
            assert_eq!(got, data[tail..]);
            assert_eq!(read(&line, "bytes=48-").await.unwrap(), data[48..]);
            assert!(line.error().is_none());
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn lost_connections_are_opened_again_up_to_a_limit() {
        let data = sample();
        let limit = RECONNECT_DELAYS.len();
        let (url, _) = cdn(data.clone(), limit).await;
        let line = SingleLine::open(&url, "ua").await.unwrap();
        assert_eq!(read(&line, "bytes=0-").await.unwrap(), data);

        let (url, connections) = cdn(data, 99).await;
        let line = SingleLine::open(&url, "ua").await.unwrap();
        assert!(read(&line, "bytes=0-").await.is_err());
        assert!(read(&line, "bytes=9-").await.is_err());
        assert_eq!(connections.load(Ordering::SeqCst), limit + 1);
        let reason = line.error().unwrap();
        assert!(!reason.contains("secret"), "{reason}");
        assert!(crate::MediaError::FfprobeFailed(reason).is_transient_link_error());
    }

    #[tokio::test]
    async fn a_finished_probe_stops_reconnecting() {
        let (url, connections) = cdn(sample(), 99).await;
        let line = SingleLine::open(&url, "ua").await.unwrap();
        let reading = tokio::spawn(reqwest::get(line.address().to_owned()));
        while connections.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(line);
        let _ = reading.await;
        tokio::time::sleep(RECONNECT_DELAYS[0] + RECONNECT_DELAYS[1]).await;
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }
}
