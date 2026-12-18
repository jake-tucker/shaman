//! Linear-time (`O(N)`) Server-Sent Events (SSE) stream parser following the
//! WHATWG HTML EventSource grammar.
//!
//! Unlike `eventsource-stream` 0.2, which rescans the entire accumulated line
//! buffer from byte 0 on every incoming chunk (`O(N² / chunk_size)` on large
//! single-line snapshot events), this parser tracks its scan cursor across
//! chunks so every byte is inspected once.

use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll},
};

use futures_util::Stream;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const COMPACT_THRESHOLD: usize = 64 * 1024;
const RETAIN_BUFFER_LIMIT: usize = 1024 * 1024;

/// A decoded Server-Sent Event.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Event {
    pub event: String,
    pub data: String,
    pub id: String,
}

/// What fails while reading an SSE stream.
#[derive(Debug, PartialEq)]
pub enum EventStreamError<E> {
    /// A line (or trailing fragment) was not valid UTF-8.
    Utf8(std::str::Utf8Error),
    /// The underlying byte stream returned an error.
    Transport(E),
}

impl<E: fmt::Display> fmt::Display for EventStreamError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Utf8(error) => write!(f, "UTF8 error: {error}"),
            Self::Transport(error) => write!(f, "Transport error: {error}"),
        }
    }
}

impl<E: fmt::Display + fmt::Debug + std::error::Error + 'static> std::error::Error
    for EventStreamError<E>
{
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Utf8(error) => Some(error),
            Self::Transport(error) => Some(error),
        }
    }
}

/// Tracks raw non-empty byte chunks received on an SSE byte stream before
/// comment lines (such as 10 s `: keep-alive` heartbeats) are stripped.
#[derive(Clone, Debug)]
pub struct StreamActivity {
    ticks: tokio::sync::watch::Receiver<u64>,
}

impl StreamActivity {
    /// Waits until the next non-empty byte chunk arrives on the stream.
    /// Returns `true` when new bytes were observed, or `false` once the stream
    /// has been dropped.
    pub async fn ticked(&mut self) -> bool {
        self.ticks.changed().await.is_ok()
    }

    /// Marks the latest observed byte chunk as seen so a subsequent
    /// [`Self::ticked`] waits for future bytes.
    pub fn mark_seen(&mut self) {
        let _ = self.ticks.borrow_and_update();
    }
}

/// Extension trait adapting any chunked byte stream into an [`EventStream`].
pub trait Eventsource: Sized {
    fn eventsource(self) -> EventStream<Self>;

    /// Adapts this byte stream into an [`EventStream`] paired with a
    /// [`StreamActivity`] handle that ticks on every non-empty raw byte chunk
    /// before SSE comments are discarded.
    fn eventsource_with_activity(self) -> (EventStream<Self>, StreamActivity);
}

impl<S, B, E> Eventsource for S
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    fn eventsource(self) -> EventStream<Self> {
        EventStream::new(self)
    }

    fn eventsource_with_activity(self) -> (EventStream<Self>, StreamActivity) {
        EventStream::with_activity(self)
    }
}

#[derive(Default)]
struct EventBuilder {
    event: String,
    data: String,
    last_event_id: String,
}

impl EventBuilder {
    fn add_line(&mut self, line: &str) {
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event.clear();
                self.event.push_str(value);
            }
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" if !value.contains('\0') => {
                self.last_event_id.clear();
                self.last_event_id.push_str(value);
            }
            _ => {}
        }
    }

    fn dispatch(&mut self) -> Option<Event> {
        let mut event = std::mem::take(&mut self.event);
        let mut data = std::mem::take(&mut self.data);
        if data.is_empty() {
            return None;
        }
        if data.ends_with('\n') {
            data.pop();
        }
        if event.is_empty() {
            event.push_str("message");
        }
        Some(Event {
            event,
            data,
            id: self.last_event_id.clone(),
        })
    }
}

/// A streaming WHATWG SSE parser over a byte-chunk [`Stream`].
pub struct EventStream<S> {
    stream: Pin<Box<S>>,
    buf: Vec<u8>,
    line_start: usize,
    scan_from: usize,
    skip_leading_lf: bool,
    bom_checked: bool,
    terminated: bool,
    builder: EventBuilder,
    activity: Option<tokio::sync::watch::Sender<u64>>,
    #[cfg(test)]
    scanned_bytes: usize,
}

impl<S> EventStream<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream: Box::pin(stream),
            buf: Vec::new(),
            line_start: 0,
            scan_from: 0,
            skip_leading_lf: false,
            bom_checked: false,
            terminated: false,
            builder: EventBuilder::default(),
            activity: None,
            #[cfg(test)]
            scanned_bytes: 0,
        }
    }

    pub fn with_activity(stream: S) -> (Self, StreamActivity) {
        let (tx, rx) = tokio::sync::watch::channel(0_u64);
        let mut events = Self::new(stream);
        events.activity = Some(tx);
        (events, StreamActivity { ticks: rx })
    }

    fn clear_buffer(&mut self) {
        if self.buf.capacity() > RETAIN_BUFFER_LIMIT {
            self.buf = Vec::new();
        } else {
            self.buf.clear();
        }
        self.line_start = 0;
        self.scan_from = 0;
    }

    fn compact(&mut self) {
        if self.line_start == self.buf.len() {
            self.clear_buffer();
        } else if self.line_start >= COMPACT_THRESHOLD && self.line_start * 2 >= self.buf.len() {
            self.buf.drain(..self.line_start);
            self.scan_from -= self.line_start;
            self.line_start = 0;
        }
    }

    fn next_buffered_event(&mut self) -> Result<Option<Event>, std::str::Utf8Error> {
        if !self.bom_checked {
            let unread = &self.buf[self.line_start..];
            if unread.len() < UTF8_BOM.len() && UTF8_BOM.starts_with(unread) {
                if !self.terminated {
                    return Ok(None);
                }
                self.bom_checked = true;
            } else {
                self.bom_checked = true;
                if unread.starts_with(UTF8_BOM) {
                    self.line_start += UTF8_BOM.len();
                    self.scan_from = self.scan_from.max(self.line_start);
                }
            }
        }

        while self.scan_from < self.buf.len() {
            if self.skip_leading_lf {
                self.skip_leading_lf = false;
                if self.buf[self.scan_from] == b'\n' {
                    #[cfg(test)]
                    {
                        self.scanned_bytes += 1;
                    }
                    self.line_start += 1;
                    self.scan_from += 1;
                    continue;
                }
            }

            let unscanned = &self.buf[self.scan_from..];
            let Some(rel) = unscanned
                .iter()
                .position(|&byte| byte == b'\n' || byte == b'\r')
            else {
                #[cfg(test)]
                {
                    self.scanned_bytes += unscanned.len();
                }
                self.scan_from = self.buf.len();
                break;
            };

            let eol = self.scan_from + rel;
            let delim = self.buf[eol];
            let next_start = if delim == b'\r' {
                if eol + 1 < self.buf.len() && self.buf[eol + 1] == b'\n' {
                    eol + 2
                } else {
                    if eol + 1 == self.buf.len() {
                        self.skip_leading_lf = true;
                    }
                    eol + 1
                }
            } else {
                eol + 1
            };
            #[cfg(test)]
            {
                self.scanned_bytes += next_start - self.scan_from;
            }

            let line_start = self.line_start;
            self.line_start = next_start;
            self.scan_from = next_start;

            let line = match std::str::from_utf8(&self.buf[line_start..eol]) {
                Ok(line) => line,
                Err(error) => {
                    self.terminated = true;
                    self.clear_buffer();
                    return Err(error);
                }
            };

            if line.is_empty() {
                self.compact();
                if let Some(event) = self.builder.dispatch() {
                    return Ok(Some(event));
                }
            } else {
                self.builder.add_line(line);
            }
        }

        self.compact();

        if self.terminated && self.line_start < self.buf.len() {
            let tail = &self.buf[self.line_start..];
            let check = std::str::from_utf8(tail).map(|_| ());
            self.clear_buffer();
            check?;
        }

        Ok(None)
    }

    fn take_buffered<E>(&mut self) -> Option<Result<Event, EventStreamError<E>>> {
        match self.next_buffered_event() {
            Ok(Some(event)) => Some(Ok(event)),
            Err(error) => Some(Err(EventStreamError::Utf8(error))),
            Ok(None) => None,
        }
    }
}

impl<S, B, E> Stream for EventStream<S>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
{
    type Item = Result<Event, EventStreamError<E>>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if let Some(item) = this.take_buffered() {
            return Poll::Ready(Some(item));
        }

        if this.terminated {
            return Poll::Ready(None);
        }

        loop {
            match this.stream.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    let bytes = chunk.as_ref();
                    if bytes.is_empty() {
                        continue;
                    }
                    if let Some(activity) = &this.activity {
                        activity.send_modify(|ticks| *ticks = ticks.wrapping_add(1));
                    }
                    this.buf.extend_from_slice(bytes);
                    if let Some(item) = this.take_buffered() {
                        return Poll::Ready(Some(item));
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    return Poll::Ready(Some(Err(EventStreamError::Transport(error))));
                }
                Poll::Ready(None) => {
                    this.terminated = true;
                    return Poll::Ready(this.take_buffered());
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{StreamExt, TryStreamExt, stream};

    use super::*;

    async fn collect_ok(chunks: &[&[u8]]) -> Vec<Event> {
        stream::iter(chunks.iter().map(|chunk| Ok::<_, &str>(*chunk)))
            .eventsource()
            .try_collect()
            .await
            .expect("valid SSE stream")
    }

    #[tokio::test]
    async fn parses_named_event_multiline_data_sticky_id_and_comments() {
        let raw = concat!(
            ": keep-alive\n",
            "event: session_snapshot\n",
            "id: 42\n",
            "retry: 1500\n",
            "data: line 1\n",
            "data:line 2\n",
            "data:  leading space kept\n",
            "ignored: value\n",
            "barefield\n",
            "\n",
            ": another comment\n",
            "\n",
            "data: second event\n",
            "\n",
            "id: bad\0id\n",
            "data:\n",
            "\n",
        );
        let events = collect_ok(&[raw.as_bytes()]).await;
        assert_eq!(
            events,
            vec![
                Event {
                    event: "session_snapshot".to_owned(),
                    data: "line 1\nline 2\n leading space kept".to_owned(),
                    id: "42".to_owned(),
                },
                Event {
                    event: "message".to_owned(),
                    data: "second event".to_owned(),
                    id: "42".to_owned(),
                },
                Event {
                    event: "message".to_owned(),
                    data: String::new(),
                    id: "42".to_owned(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn handles_crlf_cr_bom_and_multibyte_utf8_across_arbitrary_splits() {
        // UTF-8 BOM + multi-byte emoji & Japanese + mixed \r\n, \r, \n endings.
        let mut raw = Vec::from("\u{feff}");
        raw.extend_from_slice(
            "event: snapshot\r\nid: 7\r\ndata: こんにちは 🦀\r\n\r\ndata: after-cr\r\rdata: trailing-unterminated"
                .as_bytes(),
        );
        for chunk_size in [1usize, 2, 3, 5, 13, raw.len()] {
            let slices: Vec<&[u8]> = raw.chunks(chunk_size).collect();
            let events = collect_ok(&slices).await;
            assert_eq!(
                events,
                vec![
                    Event {
                        event: "snapshot".to_owned(),
                        data: "こんにちは 🦀".to_owned(),
                        id: "7".to_owned(),
                    },
                    Event {
                        event: "message".to_owned(),
                        data: "after-cr".to_owned(),
                        id: "7".to_owned(),
                    },
                ],
                "chunk_size={chunk_size}"
            );
        }
    }

    #[tokio::test]
    async fn reports_invalid_utf8_and_transport_errors() {
        // After a UTF-8 error, already-buffered trailing events must not leak out.
        let bad_utf8: Vec<Result<&[u8], &str>> = vec![Ok(b"data: \xff\xfe\n\ndata: after-bad\n\n")];
        let mut s = stream::iter(bad_utf8).eventsource();
        assert!(matches!(
            s.next().await,
            Some(Err(EventStreamError::Utf8(_)))
        ));
        assert!(s.next().await.is_none());

        let bad_eof_utf8: Vec<Result<&[u8], &str>> = vec![Ok(b"data: \xff")];
        let mut s = stream::iter(bad_eof_utf8).eventsource();
        assert!(matches!(
            s.next().await,
            Some(Err(EventStreamError::Utf8(_)))
        ));
        assert!(s.next().await.is_none());

        let transport: Vec<Result<&[u8], &str>> = vec![Ok(b"data: ok\n\n"), Err("boom")];
        let mut s = stream::iter(transport).eventsource();
        assert_eq!(s.next().await.unwrap().unwrap().data, "ok");
        assert_eq!(
            s.next().await,
            Some(Err(EventStreamError::Transport("boom")))
        );
    }

    #[tokio::test]
    async fn large_single_line_event_across_many_chunks_scans_each_byte_once() {
        // 2 MiB single-line snapshot split into 1 KiB chunks (2,048 chunks):
        // structurally verify that every byte is scanned exactly once (O(N)),
        // avoiding any wall-clock flakiness on loaded CI runners.
        let payload = "x".repeat(2 * 1024 * 1024);
        let full = format!("event: session_snapshot\nid: 1\ndata: {payload}\n\n");
        let chunks: Vec<Result<&[u8], std::convert::Infallible>> =
            full.as_bytes().chunks(1024).map(Ok).collect();
        let mut events = stream::iter(chunks).eventsource();
        let event = events
            .next()
            .await
            .expect("one snapshot event")
            .expect("valid UTF-8");
        assert!(events.next().await.is_none());
        assert_eq!(event.event, "session_snapshot");
        assert_eq!(event.id, "1");
        assert_eq!(event.data.len(), payload.len());
        assert_eq!(events.scanned_bytes, full.len());
    }

    #[tokio::test]
    async fn empty_event_resets_event_name_and_live_stream_delivers_before_eof() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<&'static [u8], &str>>();
        let mut s = stream::poll_fn(move |cx| rx.poll_recv(cx)).eventsource();

        // An event block with an event name but no data line must not leak its
        // event name into the following event, and must yield without waiting for EOF.
        tx.send(Ok(b"event: ignored\n\ndata: hello\r")).unwrap();
        tx.send(Ok(b"\n\r")).unwrap();
        let first = s.next().await.unwrap().unwrap();
        assert_eq!(first.event, "message");
        assert_eq!(first.data, "hello");

        // Follow-up LF from the previous \r\n must not emit an extra empty line,
        // and the next event arrives live before the channel closes.
        tx.send(Ok(b"\nevent: update\ndata: world\n\n")).unwrap();
        let second = s.next().await.unwrap().unwrap();
        assert_eq!(second.event, "update");
        assert_eq!(second.data, "world");

        drop(tx);
        assert!(s.next().await.is_none());
    }

    #[tokio::test]
    async fn truncated_bom_at_eof_is_reported_as_invalid_utf8() {
        let bad: Vec<Result<&[u8], &str>> = vec![Ok(&[0xEF, 0xBB])];
        let mut s = stream::iter(bad).eventsource();
        assert!(matches!(
            s.next().await,
            Some(Err(EventStreamError::Utf8(_)))
        ));
    }

    #[tokio::test]
    async fn keepalive_comments_tick_activity_while_empty_chunks_do_not() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<&'static [u8], &str>>();
        let (mut s, mut activity) =
            stream::poll_fn(move |cx| rx.poll_recv(cx)).eventsource_with_activity();

        // Empty chunks must not tick activity.
        tx.send(Ok(b"")).unwrap();
        let next_fut = s.next();
        tokio::pin!(next_fut);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut next_fut)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), activity.ticked())
                .await
                .is_err(),
            "empty chunks must not count as stream liveness"
        );

        // A `: keep-alive` SSE comment yields no Event, yet MUST tick activity.
        tx.send(Ok(b": keep-alive\n\n")).unwrap();
        tokio::select! {
            biased;
            ticked = activity.ticked() => assert!(ticked, "keep-alive comment ticked activity"),
            _ = &mut next_fut => panic!("keep-alive comment must not yield an SSE event"),
        }

        // Real data ticks activity and yields the decoded event.
        tx.send(Ok(b"data: alive\n\n")).unwrap();
        let event = next_fut.await.expect("event").expect("ok");
        assert_eq!(event.data, "alive");
    }
}
