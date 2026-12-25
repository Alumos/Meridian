//! Reads one file in short pieces, a few at once, and hands it out in order. Cloud drives slow down
//! a connection asked for a long stretch (Quark to 0.1 MB/s), far below what a film needs.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::ops::Range;

use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use tokio::task::JoinHandle;

/// Few on purpose: a burst of connections could make a drive suspicious of the account.
const CONNECTIONS: usize = 2;
/// Length of the first piece, read from the answer already open.
pub const HEAD_BYTES: u64 = 1024 * 1024;
/// Parts start small, so the first ones are ready by the time the head is out.
const FIRST_PART: u64 = 256 * 1024;
const LARGEST_PART: u64 = 2 * 1024 * 1024;

/// A download that stops when the player goes away.
struct Part(JoinHandle<io::Result<Bytes>>);

impl Drop for Part {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ReadAhead<S, F> {
    head: Option<S>,
    head_left: u64,
    /// Not requested yet.
    rest: Range<u64>,
    part: u64,
    parts: VecDeque<Part>,
    fetch: F,
}

/// Streams `span` of a file: its start from `head`, the rest from `fetch`, which must return exactly
/// the bytes it is asked for.
pub fn read_ahead<S, F, Fut>(
    head: S,
    span: Range<u64>,
    fetch: F,
) -> impl Stream<Item = io::Result<Bytes>>
where
    S: Stream<Item = io::Result<Bytes>> + Unpin,
    F: Fn(Range<u64>) -> Fut,
    Fut: Future<Output = io::Result<Bytes>> + Send + 'static,
{
    let head_left = HEAD_BYTES.min(span.end.saturating_sub(span.start));
    let state = ReadAhead {
        head: Some(head),
        head_left,
        rest: span.start + head_left..span.end,
        part: FIRST_PART,
        parts: VecDeque::with_capacity(CONNECTIONS),
        fetch,
    };
    stream::try_unfold(state, |mut state| async move {
        let others = CONNECTIONS - usize::from(state.head.is_some());
        while state.parts.len() < others && !state.rest.is_empty() {
            let end = state.rest.end.min(state.rest.start + state.part);
            let job = tokio::spawn((state.fetch)(state.rest.start..end));
            state.parts.push_back(Part(job));
            state.rest.start = end;
            state.part = LARGEST_PART.min(state.part * 2);
        }
        if let Some(head) = &mut state.head {
            let mut chunk = head
                .next()
                .await
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))??;
            chunk.truncate(usize::try_from(state.head_left).unwrap_or(usize::MAX));
            state.head_left -= chunk.len() as u64;
            if state.head_left == 0 {
                state.head = None;
            }
            return Ok(Some((chunk, state)));
        }
        let Some(mut part) = state.parts.pop_front() else {
            return Ok(None);
        };
        let bytes = (&mut part.0).await.map_err(io::Error::other)??;
        Ok(Some((bytes, state)))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::TryStreamExt;

    use super::*;

    fn file(len: usize) -> Vec<u8> {
        (0..=250).cycle().take(len).collect()
    }

    fn slice(data: &[u8], span: &Range<u64>) -> Bytes {
        let at = |n: u64| usize::try_from(n).unwrap();
        Bytes::copy_from_slice(&data[at(span.start)..at(span.end)])
    }

    #[tokio::test]
    async fn parts_arrive_in_order_whatever_their_speed() {
        let data = file(30 * 1024 * 1024 + 7);
        let span = 1_000..data.len() as u64;
        // The open answer runs to the end of the file; only its start is used.
        let head = stream::iter(
            data[1_000..]
                .chunks(300_000)
                .map(|c| Ok(Bytes::copy_from_slice(c))),
        );
        let source = data.clone();
        let got: Vec<Bytes> = read_ahead(head, span, move |part| {
            let bytes = slice(&source, &part);
            async move {
                tokio::time::sleep(Duration::from_millis(part.start % 97)).await;
                Ok(bytes)
            }
        })
        .try_collect()
        .await
        .unwrap();
        assert_eq!(got.concat(), data[1_000..]);
    }

    #[tokio::test]
    async fn a_lost_part_ends_the_stream_with_an_error() {
        let data = file(4 * 1024 * 1024);
        let head = stream::iter([Ok(Bytes::copy_from_slice(&data[..1024 * 1024]))]);
        let got: Vec<_> = read_ahead(head, 0..data.len() as u64, |_| async {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        })
        .collect()
        .await;
        assert_eq!(got.len(), 2);
        assert!(got[0].is_ok() && got[1].is_err());
    }
}
