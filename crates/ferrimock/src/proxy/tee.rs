//! Bodies that stream frame by frame while capturing a copy for recording.

use crate::recorder::RecordedSseEvent;
use crate::streaming::SseFrameParser;
use bytes::{Bytes, BytesMut};
use http_body::{Body, Frame, SizeHint};
use pin_project_lite::pin_project;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

/// What a completed body hands to whoever asked for a copy of it.
pub type OnComplete = Box<dyn FnOnce(Bytes) + Send + 'static>;

/// What a completed (or client-disconnected with >= 1 captured event) SSE
/// stream hands to the recorder: parsed events plus raw wire bytes (empty if
/// the stream exceeded the raw capture cap).
pub type OnSseComplete = Box<dyn FnOnce(Vec<RecordedSseEvent>, Bytes) + Send + 'static>;

/// Hard upper bound on captured SSE events per stream to keep memory bounded
/// on infinite event feeds.
const MAX_RECORDED_SSE_EVENTS: usize = 10_000;

pin_project! {
    /// Wraps a body, forwarding every frame while accumulating a copy.
    ///
    /// Recording a response by collecting it first would turn every recorded
    /// event stream into a request that never answers. Teeing keeps the
    /// browser's copy flowing and hands the recorder a complete body once the
    /// last frame has gone out.
    ///
    /// `captured` goes to `None` once the response outgrows `cap`: a recording
    /// is a convenience and a 4GB download is not going into memory for one.
    pub struct TeeBody {
        #[pin]
        inner: axum::body::Body,
        captured: Option<BytesMut>,
        cap: usize,
        on_complete: Option<OnComplete>,
    }

    impl PinnedDrop for TeeBody {
        fn drop(this: Pin<&mut Self>) {
            // A body whose length was known is finished as soon as that many
            // bytes have been written, and hyper stops polling there rather
            // than asking once more for the `None` that would have committed
            // the recording. What separates that from a client that
            // disconnected half way, whose partial capture must not be recorded
            // as a complete response, is that nothing is left of the body. An
            // HTTP/2 server says that it ends in a frame after the last bytes,
            // which nobody waits for, so what is left of the length counts too.
            let this = this.project();
            let inner = &*this.inner;
            let is_whole = Body::is_end_stream(inner)
                || Body::size_hint(inner).exact() == Some(0);
            if !is_whole {
                return;
            }
            if let (Some(on_complete), Some(captured)) =
                (this.on_complete.take(), this.captured.take())
            {
                on_complete(captured.freeze());
            }
        }
    }
}

impl TeeBody {
    /// Tee `inner`, calling `on_complete` with the whole body once it ends.
    pub fn new(inner: axum::body::Body, cap: usize, on_complete: OnComplete) -> Self {
        Self {
            inner,
            captured: Some(BytesMut::new()),
            cap,
            on_complete: Some(on_complete),
        }
    }
}

impl Body for TeeBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.project();
        let polled = std::task::ready!(this.inner.poll_frame(cx));

        match polled {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref()
                    && let Some(captured) = this.captured.as_mut()
                {
                    if captured.len() + data.len() > *this.cap {
                        tracing::warn!("an answer of more than {} bytes is not recorded", this.cap);
                        *this.captured = None;
                    } else {
                        captured.extend_from_slice(data);
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Some(Err(error)) => {
                // A body that failed part way through is not a recording of
                // anything, so the callback is dropped rather than handed a
                // truncated response that would later replay as complete.
                this.on_complete.take();
                Poll::Ready(Some(Err(error)))
            }
            None => {
                if let (Some(on_complete), Some(captured)) =
                    (this.on_complete.take(), this.captured.take())
                {
                    on_complete(captured.freeze());
                }
                Poll::Ready(None)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> SizeHint {
        Body::size_hint(&self.inner)
    }
}

pin_project! {
    /// Wraps a `text/event-stream` response body, forwarding every chunk with
    /// zero added streaming latency while incrementally parsing SSE frames via
    /// [`SseFrameParser`].
    ///
    /// Commits captured events on BOTH clean EOF (`Poll::Ready(None)`) AND
    /// early client disconnect (`PinnedDrop`) as long as at least one event
    /// was observed, so long-lived event feeds still record what the client
    /// actually saw.
    pub struct SseTeeBody {
        #[pin]
        inner: axum::body::Body,
        parser: SseFrameParser,
        events: Vec<RecordedSseEvent>,
        raw: Option<BytesMut>,
        cap: usize,
        last_event_at: Instant,
        utf8_tail: [u8; 4],
        utf8_tail_len: usize,
        on_complete: Option<OnSseComplete>,
    }

    impl PinnedDrop for SseTeeBody {
        fn drop(this: Pin<&mut Self>) {
            let this = this.project();
            if !this.events.is_empty()
                && let Some(on_complete) = this.on_complete.take()
            {
                let events = std::mem::take(this.events);
                let raw = this.raw.take().map_or_default(BytesMut::freeze);
                on_complete(events, raw);
            }
        }
    }
}

impl SseTeeBody {
    /// Tee an SSE body, invoking `on_complete` with captured events and raw
    /// wire bytes when the stream finishes or disconnects after >= 1 event.
    pub fn new(inner: axum::body::Body, cap: usize, on_complete: OnSseComplete) -> Self {
        Self {
            inner,
            parser: SseFrameParser::default(),
            events: Vec::new(),
            raw: Some(BytesMut::new()),
            cap,
            last_event_at: Instant::now(),
            utf8_tail: [0u8; 4],
            utf8_tail_len: 0,
            on_complete: Some(on_complete),
        }
    }
}

/// Decode a chunk of bytes into UTF-8 while preserving any trailing incomplete
/// multi-byte sequence (up to 3 bytes) across chunk boundaries.
fn decode_utf8_chunk(tail: &mut [u8; 4], tail_len: &mut usize, incoming: &[u8]) -> String {
    let mut combined = Vec::with_capacity(*tail_len + incoming.len());
    if let Some(prev) = tail.get(..*tail_len) {
        combined.extend_from_slice(prev);
    }
    combined.extend_from_slice(incoming);
    *tail_len = 0;

    let mut out = String::new();
    let mut slice: &[u8] = &combined;
    while !slice.is_empty() {
        match std::str::from_utf8(slice) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if let Some(valid_bytes) = slice.get(..valid_len)
                    && let Ok(valid_str) = std::str::from_utf8(valid_bytes)
                {
                    out.push_str(valid_str);
                }
                match err.error_len() {
                    None => {
                        // Incomplete multi-byte sequence at end of chunk: save for next frame.
                        if let Some(rem) = slice.get(valid_len..)
                            && rem.len() <= tail.len()
                            && let Some(dst) = tail.get_mut(..rem.len())
                        {
                            dst.copy_from_slice(rem);
                            *tail_len = rem.len();
                        }
                        break;
                    }
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        slice = slice.get(valid_len + bad_len..).unwrap_or_default();
                    }
                }
            }
        }
    }
    out
}

impl Body for SseTeeBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.project();
        let polled = std::task::ready!(this.inner.poll_frame(cx));

        match polled {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    if let Some(raw) = this.raw.as_mut() {
                        if raw.len() + data.len() > *this.cap {
                            *this.raw = None;
                        } else {
                            raw.extend_from_slice(data);
                        }
                    }

                    if this.events.len() < MAX_RECORDED_SSE_EVENTS {
                        let text = decode_utf8_chunk(this.utf8_tail, this.utf8_tail_len, data);
                        if !text.is_empty() {
                            let parsed = this.parser.push(&text);
                            if !parsed.is_empty() {
                                let now = Instant::now();
                                for msg in parsed {
                                    if this.events.len() >= MAX_RECORDED_SSE_EVENTS {
                                        break;
                                    }
                                    let delay_ms = u64::try_from(
                                        now.saturating_duration_since(*this.last_event_at)
                                            .as_millis(),
                                    )
                                    .unwrap_or(u64::MAX);
                                    *this.last_event_at = now;
                                    this.events.push(RecordedSseEvent {
                                        event: msg.event,
                                        id: msg.id,
                                        retry: msg.retry,
                                        data: msg.data,
                                        delay_ms,
                                    });
                                }
                            }
                        }
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Some(Err(error)) => {
                if this.events.is_empty() {
                    this.on_complete.take();
                }
                Poll::Ready(Some(Err(error)))
            }
            None => {
                if !this.events.is_empty()
                    && let Some(on_complete) = this.on_complete.take()
                {
                    let events = std::mem::take(this.events);
                    let raw = this.raw.take().map_or_default(BytesMut::freeze);
                    on_complete(events, raw);
                } else {
                    this.on_complete.take();
                }
                Poll::Ready(None)
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> SizeHint {
        Body::size_hint(&self.inner)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn every_frame_reaches_both_the_client_and_the_recorder() {
        let captured: Arc<Mutex<Option<Bytes>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&captured);

        let tee = TeeBody::new(
            axum::body::Body::from("hello world"),
            1024,
            Box::new(move |bytes| *sink.lock().unwrap() = Some(bytes)),
        );

        let forwarded = tee.collect().await.unwrap().to_bytes();
        assert_eq!(forwarded, Bytes::from_static(b"hello world"));
        assert_eq!(
            captured.lock().unwrap().clone(),
            Some(Bytes::from_static(b"hello world"))
        );
    }

    #[tokio::test]
    async fn a_body_past_the_cap_still_forwards_but_is_not_recorded() {
        let captured: Arc<Mutex<Option<Bytes>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&captured);

        let tee = TeeBody::new(
            axum::body::Body::from("x".repeat(100)),
            10,
            Box::new(move |bytes| *sink.lock().unwrap() = Some(bytes)),
        );

        let forwarded = tee.collect().await.unwrap().to_bytes();
        assert_eq!(forwarded.len(), 100, "the client still gets the whole body");
        assert!(
            captured.lock().unwrap().is_none(),
            "nothing over the cap should have been kept"
        );
    }

    /// The bytes of an HTTP/2 answer: the frame that ends it comes on its own.
    struct EndsLater(Option<Bytes>);

    impl Body for EndsLater {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            match self.0.take() {
                Some(bytes) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                None => Poll::Pending,
            }
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.0.as_ref().map_or(0, |bytes| bytes.len() as u64))
        }
    }

    #[tokio::test]
    async fn a_body_is_whole_when_all_its_bytes_have_come() {
        for (reads, recorded) in [(true, true), (false, false)] {
            let captured: Arc<Mutex<Option<Bytes>>> = Arc::new(Mutex::new(None));
            let sink = Arc::clone(&captured);
            let body = axum::body::Body::new(EndsLater(Some(Bytes::from_static(b"{}"))));
            let done: OnComplete = Box::new(move |bytes| *sink.lock().unwrap() = Some(bytes));
            let mut tee = TeeBody::new(body, 1024, done);
            if reads {
                tee.frame().await.unwrap().unwrap();
            }
            drop(tee);
            assert_eq!(captured.lock().unwrap().is_some(), recorded);
        }
    }

    #[tokio::test]
    async fn sse_tee_captures_events_on_clean_eof() {
        type CapturedSse = Arc<Mutex<Option<(Vec<RecordedSseEvent>, Bytes)>>>;
        let captured: CapturedSse = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&captured);

        let chunks = vec![
            Ok::<_, std::io::Error>(Bytes::from("event: token\nid: 1\ndata: hel")),
            Ok(Bytes::from("lo\n\ndata: world\n\n")),
        ];
        let body = axum::body::Body::from_stream(futures_util::stream::iter(chunks));
        let tee = SseTeeBody::new(
            body,
            4096,
            Box::new(move |events, raw| *sink.lock().unwrap() = Some((events, raw))),
        );

        let forwarded = tee.collect().await.unwrap().to_bytes();
        assert_eq!(
            forwarded,
            Bytes::from_static(b"event: token\nid: 1\ndata: hello\n\ndata: world\n\n")
        );

        let (events, raw) = captured.lock().unwrap().clone().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("token"));
        assert_eq!(events[0].id.as_deref(), Some("1"));
        assert_eq!(events[0].data, "hello");
        assert_eq!(events[1].event, None);
        assert_eq!(events[1].data, "world");
        assert_eq!(raw, forwarded);
    }

    #[tokio::test]
    async fn sse_tee_commits_on_early_client_disconnect_when_at_least_one_event_captured() {
        let captured: Arc<Mutex<Option<Vec<RecordedSseEvent>>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&captured);

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        tx.send(Ok(Bytes::from("id: e1\ndata: first\n\n")))
            .await
            .unwrap();
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        let mut tee = SseTeeBody::new(
            axum::body::Body::from_stream(stream),
            4096,
            Box::new(move |events, _raw| *sink.lock().unwrap() = Some(events)),
        );

        // Read just the first chunk, then drop before EOF (simulating early disconnect).
        let first = tee.frame().await.unwrap().unwrap();
        assert_eq!(
            first.into_data().unwrap(),
            Bytes::from_static(b"id: e1\ndata: first\n\n")
        );
        drop(tee);
        drop(tx);

        let events = captured.lock().unwrap().clone().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id.as_deref(), Some("e1"));
        assert_eq!(events[0].data, "first");
    }
}
