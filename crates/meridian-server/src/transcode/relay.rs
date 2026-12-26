//! Meridian's own transcoder reads cloud files through here instead of following the redirect.
//! `ffmpeg` opens a new connection before it closes the old one whenever it seeks (Matroska
//! reads its index at the end of the file first), and 115 resets connections that read one link
//! at the same time. Here a file has a single upstream connection: a new request ends the one
//! before it, and waits until it is gone.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use futures_util::{Stream, StreamExt as _};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use uuid::Uuid;

/// Longest wait for the previous connection of a file to close.
const HANDOVER: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Short backoff to absorb 115's teardown window after aborting the previous connection.
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(150),
    Duration::from_millis(300),
    Duration::from_millis(600),
    Duration::from_secs(1),
];
const CHANNEL_CAPACITY: usize = 4;
const SUPERSEDED: &str = "已被新的读取请求取代";
/// Headers of the upstream answer worth passing on.
const PASSED: [header::HeaderName; 5] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_RANGE,
    header::ACCEPT_RANGES,
    header::LAST_MODIFIED,
];

/// The connection of one file: its number, and a permit held while it is open.
struct Line {
    current: watch::Sender<u64>,
    open: Arc<Semaphore>,
}

static LINES: LazyLock<StdMutex<HashMap<Uuid, Line>>> = LazyLock::new(StdMutex::default);

/// Streams `url` (a direct link bound to `user_agent`) to the transcoder, passing its `Range`.
///
/// # Errors
/// User-facing text when the upstream cannot be reached or the request is superseded.
pub async fn relay(
    file: Uuid,
    url: &str,
    user_agent: &str,
    headers: &HeaderMap,
    is_head: bool,
) -> Result<Response, String> {
    let (number, ended, open) = {
        let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
        let line = lines.entry(file).or_insert_with(|| Line {
            current: watch::channel(0).0,
            open: Arc::new(Semaphore::new(1)),
        });
        // Tells the connection before this one to stop.
        let number = *line.current.borrow() + 1;
        line.current.send_replace(number);
        (number, line.current.subscribe(), Arc::clone(&line.open))
    };
    let permit = tokio::time::timeout(HANDOVER, open.acquire_owned())
        .await
        .ok()
        .and_then(Result::ok);
    if permit.is_none() {
        tracing::warn!(%file, "previous transcoder connection did not close in time");
    }
    if *ended.borrow() != number {
        return Err(SUPERSEDED.to_owned());
    }
    let client = meridian_core::outbound::shared_default_client()
        .map_err(|_| "无法创建下载客户端".to_owned())?;
    let upstream = connect_upstream(
        file,
        &client,
        url,
        user_agent,
        headers.get(header::RANGE),
        &ended,
        number,
    )
    .await?;

    let mut response = Response::builder().status(upstream.status());
    for name in PASSED {
        if let Some(value) = upstream.headers().get(&name) {
            response = response.header(&name, value);
        }
    }
    let body = if is_head {
        drop(upstream);
        drop(permit);
        Body::empty()
    } else {
        Body::from_stream(pump(upstream, ended, number, permit))
    };
    response
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
        .body(body)
        .map_err(|_| "无法转发网盘应答".to_owned())
}

async fn connect_upstream(
    file: Uuid,
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
    range: Option<&HeaderValue>,
    ended: &watch::Receiver<u64>,
    number: u64,
) -> Result<reqwest::Response, String> {
    let total = RETRY_DELAYS.len() + 1;
    for attempt in 1..=total {
        let mut request = client
            .get(url)
            .header(header::USER_AGENT, user_agent)
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        let result = tokio::select! {
            biased;
            () = superseded(ended.clone(), number) => return Err(SUPERSEDED.to_owned()),
            res = tokio::time::timeout(CONNECT_TIMEOUT, request.send()) => res,
        };
        let (reason, user_error) = match result {
            Ok(Ok(resp)) if !resp.status().is_server_error() => {
                if attempt > 1 {
                    tracing::info!(%file, attempt, "transcode relay connected after retry");
                }
                return Ok(resp);
            }
            Ok(Ok(resp)) => {
                let reason = format!("HTTP {}", resp.status().as_u16());
                drop(resp);
                (reason.clone(), format!("连接网盘失败：{reason}"))
            }
            Ok(Err(err)) => {
                let reason = meridian_core::outbound::error_chain(&err.without_url());
                (reason.clone(), format!("连接网盘失败：{reason}"))
            }
            Err(_) => ("timeout".to_owned(), "连接网盘超时".to_owned()),
        };
        let Some(&delay) = RETRY_DELAYS.get(attempt - 1) else {
            tracing::warn!(%file, attempts = attempt, %reason, "transcode relay upstream failed");
            return Err(user_error);
        };
        tracing::debug!(%file, attempt, %reason, "transcode relay upstream failed, retrying");
        tokio::select! {
            biased;
            () = superseded(ended.clone(), number) => return Err(SUPERSEDED.to_owned()),
            () = tokio::time::sleep(delay) => {}
        }
    }
    Err("连接网盘失败".to_owned())
}

/// Drives the upstream body in its own task so a newer request or closed client tears down the
/// 115 socket immediately, even when the downstream loopback buffer stops being polled.
fn pump(
    upstream: reqwest::Response,
    ended: watch::Receiver<u64>,
    number: u64,
    permit: Option<OwnedSemaphorePermit>,
) -> ChannelStream {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let _permit = permit;
        let mut chunks = upstream.bytes_stream();
        let mut stop = std::pin::pin!(superseded(ended, number));
        loop {
            tokio::select! {
                biased;
                () = &mut stop => break,
                () = tx.closed() => break,
                next = chunks.next() => match next {
                    Some(Ok(chunk)) => {
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            res = tx.send(Ok(chunk)) => {
                                if res.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Err(err)) => {
                        let reason = meridian_core::outbound::error_chain(&err.without_url());
                        let _ = tx.try_send(Err(std::io::Error::other(reason)));
                        break;
                    }
                    None => break,
                }
            }
        }
        // Close the upstream socket before releasing the semaphore permit.
        drop(chunks);
    });
    ChannelStream(rx)
}

/// Resolves once a newer connection to the same file has started.
async fn superseded(mut current: watch::Receiver<u64>, number: u64) {
    while *current.borrow_and_update() == number {
        if current.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

struct ChannelStream(mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>);

impl Stream for ChannelStream {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A server that sends a little forever and counts its open answers.
    async fn endless() -> (String, Arc<AtomicUsize>) {
        let open = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&open);
        let app = axum::Router::new().route(
            "/film.mkv",
            axum::routing::get(move || {
                let counter = Arc::clone(&counter);
                async move {
                    struct Count(Arc<AtomicUsize>);
                    impl Drop for Count {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    counter.fetch_add(1, Ordering::SeqCst);
                    let count = Count(counter);
                    let chunks = futures_util::stream::unfold(count, |count| async move {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        Some((
                            Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"data")),
                            count,
                        ))
                    });
                    Body::from_stream(chunks)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/film.mkv", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, open)
    }

    #[tokio::test]
    async fn a_new_request_ends_the_one_before_even_when_unpolled() {
        let (url, open) = endless().await;
        let file = Uuid::now_v7();
        let first = relay(file, &url, "ua", &HeaderMap::new(), false)
            .await
            .unwrap();
        // Hold `first` without polling it, mirroring ffmpeg's full loopback buffer during a seek.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(open.load(Ordering::SeqCst), 1);

        let second = tokio::time::timeout(
            Duration::from_secs(2),
            relay(file, &url, "ua", &HeaderMap::new(), false),
        )
        .await
        .unwrap()
        .unwrap();
        let mut second = second.into_body().into_data_stream();
        assert!(second.next().await.is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(open.load(Ordering::SeqCst), 1);
        drop(first);
    }

    #[tokio::test]
    async fn retries_transient_upstream_failure_and_succeeds() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let app = axum::Router::new().route(
            "/flaky.mkv",
            axum::routing::get(move || {
                let counter = Arc::clone(&counter);
                async move {
                    if counter.fetch_add(1, Ordering::SeqCst) < 2 {
                        Response::builder()
                            .status(axum::http::StatusCode::BAD_GATEWAY)
                            .body(Body::empty())
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(axum::http::StatusCode::PARTIAL_CONTENT)
                            .body(Body::from("ok"))
                            .unwrap()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/flaky.mkv", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let resp = relay(Uuid::now_v7(), &url, "ua", &HeaderMap::new(), false)
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::PARTIAL_CONTENT);
        let body = axum::body::to_bytes(resp.into_body(), 16).await.unwrap();
        assert_eq!(&body[..], b"ok");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn superseded_retry_cancels_immediately() {
        let app = axum::Router::new()
            .route(
                "/bad.mkv",
                axum::routing::get(|| async { axum::http::StatusCode::BAD_GATEWAY }),
            )
            .route("/good.mkv", axum::routing::get(|| async { "ready" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let file = Uuid::now_v7();
        let first = tokio::spawn(async move {
            relay(
                file,
                &format!("http://{addr}/bad.mkv"),
                "ua",
                &HeaderMap::new(),
                false,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let second = tokio::time::timeout(
            Duration::from_secs(1),
            relay(
                file,
                &format!("http://{addr}/good.mkv"),
                "ua",
                &HeaderMap::new(),
                false,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(first.await.unwrap().unwrap_err(), SUPERSEDED);
        let body = axum::body::to_bytes(second.into_body(), 16).await.unwrap();
        assert_eq!(&body[..], b"ready");
    }
}
