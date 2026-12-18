//! Streaming the upstream response back to the agent, and the one-line log
//! that describes the request once it is over.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Response, StatusCode};
use http_body::{Body, Frame, SizeHint};

/// Either a buffered JSON answer from the forwarder or receiver, or a live relay.
///
/// The large variant is the hot one, so boxing it would trade a free move for
/// an allocation on every proxied request.
#[non_exhaustive]
#[cfg_attr(feature = "forwarder", allow(clippy::large_enum_variant))]
pub enum OutBody {
    Fixed(Option<Bytes>),
    #[cfg(feature = "forwarder")]
    Relay(RelayBody),
}

impl OutBody {
    pub fn fixed(bytes: Bytes) -> Self {
        OutBody::Fixed(if bytes.is_empty() { None } else { Some(bytes) })
    }
}

impl Body for OutBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let _ = cx;
        match self.get_mut() {
            OutBody::Fixed(slot) => Poll::Ready(slot.take().map(|b| Ok(Frame::data(b)))),
            #[cfg(feature = "forwarder")]
            OutBody::Relay(relay) => Pin::new(relay).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            OutBody::Fixed(slot) => slot.is_none(),
            #[cfg(feature = "forwarder")]
            OutBody::Relay(relay) => relay.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            OutBody::Fixed(None) => SizeHint::with_exact(0),
            OutBody::Fixed(Some(bytes)) => SizeHint::with_exact(bytes.len() as u64),
            #[cfg(feature = "forwarder")]
            OutBody::Relay(_) => SizeHint::default(),
        }
    }
}

pub fn json_response(status: StatusCode, value: serde_json::Value) -> Response<OutBody> {
    let bytes = Bytes::from(serde_json::to_vec(&value).expect("json value serializes"));
    Response::builder()
        .status(status)
        .header(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        )
        .body(OutBody::fixed(bytes))
        .expect("json response is well formed")
}

#[cfg(feature = "forwarder")]
mod stream {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use http::{HeaderMap, Method};
    use http_body::{Body, Frame};
    use http_body_util::BodyExt;
    use hyper::body::Incoming;

    use crate::body::{Decoder, Encoder};
    use crate::clock::PhaseClock;
    use crate::forwarder::{Coding, InFlight, Stats};
    use crate::pool::Lease;
    use crate::telemetry::{Event, RequestRecord, StreamTiming, Telemetry, TokenProgress};
    use crate::time;
    use crate::usage;

    /// One SSE gap may span a whole long prefill.
    pub const READ_TIMEOUT: Duration = Duration::from_secs(600);

    /// How much longer, and how much more, the upstream is read once the agent
    /// has gone. An agent that stops reading at the answer's last event — Codex
    /// closes on `response.completed` — leaves the EOF unread, which would make
    /// a finished answer a cut one: no usage, and a connection that cannot be
    /// pooled. Reading on lets that answer end on its own.
    ///
    /// The two limits tell that answer from one the agent cut short. A finished
    /// answer is quiet until its end, and the end can trail its last event by
    /// more than the event took to arrive: behind a receiver on another
    /// continent it reached the sender up to about a second after the receiver
    /// had it, and a quarter of a second cut one finished Codex turn in seven.
    /// An answer still generating sends more of itself instead, and past a
    /// closing event's worth of it is dropped as before, which is what makes the
    /// engine stop. Only an engine that has gone quiet mid-answer, thinking,
    /// runs out the clock.
    const GRACE: Duration = Duration::from_secs(2);
    /// Decoded bytes: a trailing `data: [DONE]` or usage chunk, not a generation.
    const GRACE_BYTES: u64 = 1 << 10;

    enum StreamFormat {
        Other,
        Streaming,
        /// Codex can omit Content-Type on SSE. Gemini can send a JSON array.
        CheckBody {
            gemini_array: bool,
            prefix: BodyPrefix,
        },
    }

    enum BodyPrefix {
        Start,
        /// A field name or a UTF-8 BOM can cross a decoded chunk boundary.
        Matching {
            name: &'static [u8],
            seen: usize,
        },
        /// Ignore metadata and lines starting with horizontal whitespace.
        SkipLine,
    }

    impl StreamFormat {
        fn from_response(method: &Method, path: &str, status: u16, headers: &HeaderMap) -> Self {
            if *method != Method::POST || !(200..300).contains(&status) {
                return Self::Other;
            }
            let action = crate::router::generate_action(method, path);
            if action == Some("generateContent") {
                return Self::Other;
            }
            let media_type = headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .unwrap_or("")
                .trim();
            if [
                "text/event-stream",
                "application/x-ndjson",
                "application/ndjson",
            ]
            .iter()
            .any(|kind| media_type.eq_ignore_ascii_case(kind))
            {
                Self::Streaming
            } else {
                Self::CheckBody {
                    gemini_array: action == Some("streamGenerateContent"),
                    prefix: BodyPrefix::Start,
                }
            }
        }

        /// Look only at the start of the body. An SSE data field must start a
        /// line, possibly after metadata. A JSON object is decided at its first
        /// brace, so field names or generated text inside it cannot match.
        fn observe(&mut self, data: &[u8]) {
            let Self::CheckBody {
                gemini_array,
                prefix,
            } = self
            else {
                return;
            };
            if *gemini_array && let Some(&first) = data.iter().find(|b| !b.is_ascii_whitespace()) {
                if first == b'[' {
                    *self = Self::Streaming;
                    return;
                }
                *gemini_array = false;
            }
            for &byte in data {
                match prefix {
                    BodyPrefix::Start => {
                        let name: &'static [u8] = match byte {
                            b'\r' | b'\n' => continue,
                            0xef => b"\xef\xbb\xbf",
                            b'd' => b"data:",
                            b'e' => b"event:",
                            b'i' => b"id:",
                            b'r' => b"retry:",
                            b':' | b' ' | b'\t' => {
                                *prefix = BodyPrefix::SkipLine;
                                continue;
                            }
                            _ => {
                                *self = Self::Other;
                                return;
                            }
                        };
                        *prefix = BodyPrefix::Matching { name, seen: 1 };
                    }
                    BodyPrefix::Matching { name, seen } => {
                        if byte != name[*seen] {
                            *self = Self::Other;
                            return;
                        }
                        *seen += 1;
                        if *seen == name.len() {
                            match *name {
                                b"data:" => {
                                    *self = Self::Streaming;
                                    return;
                                }
                                b"\xef\xbb\xbf" => *prefix = BodyPrefix::Start,
                                _ => *prefix = BodyPrefix::SkipLine,
                            }
                        }
                    }
                    BodyPrefix::SkipLine if matches!(byte, b'\r' | b'\n') => {
                        *prefix = BodyPrefix::Start
                    }
                    BodyPrefix::SkipLine => {}
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(crate) enum EndReason {
        ResponseHeadersTimeout,
        UpstreamDisconnect,
        UpstreamError,
        ReadTimeout,
        DecodeError,
        EncodeError,
        ClientDisconnect,
    }

    impl EndReason {
        pub(crate) fn name(self) -> &'static str {
            match self {
                Self::ResponseHeadersTimeout => "response_headers_timeout",
                Self::UpstreamDisconnect => "upstream_disconnect",
                Self::UpstreamError => "upstream_error",
                Self::ReadTimeout => "read_timeout",
                Self::DecodeError => "decode_error",
                Self::EncodeError => "encode_error",
                Self::ClientDisconnect => "client_disconnect",
            }
        }

        pub(crate) fn upstream(error: &hyper::Error) -> Self {
            if error.is_incomplete_message() || error.is_closed() {
                return Self::UpstreamDisconnect;
            }
            // A truncated body is wrapped as hyper's Body error, with the EOF
            // or reset in its source chain rather than IncompleteMessage.
            let mut cause = std::error::Error::source(error);
            while let Some(error) = cause {
                if let Some(io) = error.downcast_ref::<std::io::Error>()
                    && matches!(
                        io.kind(),
                        std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::NotConnected
                    )
                {
                    return Self::UpstreamDisconnect;
                }
                cause = error.source();
            }
            Self::UpstreamError
        }
    }

    /// Everything the one-line request log needs, rendered when the relay ends —
    /// including when the agent disconnects mid-stream.
    pub struct RequestLog {
        end_reason: Option<EndReason>,
        started: Instant,
        telemetry: Arc<Telemetry>,
        upstream: String,
        model: String,
        tier: Option<String>,
        method: Method,
        path: String,
        status: u16,
        clock: Arc<PhaseClock>,
        body_len: u64,
        wire_len: u64,
        coding: Coding,
        ttfb: f64,
        upstream_encoding: String,
        /// The coding the agent gets, when it offered one we can make.
        agent_coding: Option<&'static str>,
        received: u64,
        received_wire: u64,
        agent_bytes: u64,
        first_chunk: Option<Instant>,
        /// When the relay ended for the agent, so a post-disconnect grace drain
        /// does not inflate download or elapsed durations.
        ended_at: Option<Instant>,
        /// Delivery timing frozen at disconnect or EOF, including the final silence.
        delivery: Option<StreamTiming>,
        /// Last decoded upstream chunk, including any read during a grace drain.
        last_chunk: Option<Instant>,
        max_chunk_gap: Duration,
        /// Nonempty decoded upstream chunks, including any read during a grace drain.
        chunks: u32,
        /// Cumulative output-token progress reported by the upstream, measured
        /// from response headers, including any chunk read during a grace drain.
        token_progress: Option<TokenProgress>,
        format: StreamFormat,
        /// False until the upstream body ends on its own: an abort, an upstream
        /// error or a read timeout leaves it false.
        complete: bool,
        /// Scan every decoded chunk, including the grace drain. Only a complete
        /// response can publish its usage.
        usage: usage::Scanner,
        stats: Arc<Stats>,
        /// Kept alive so the request counts as in flight for the whole relay.
        _in_flight: InFlight,
    }

    impl RequestLog {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            upstream: String,
            model: String,
            tier: Option<String>,
            method: Method,
            path: String,
            status: u16,
            clock: Arc<PhaseClock>,
            body_len: u64,
            wire_len: u64,
            coding: Coding,
            ttfb: f64,
            upstream_encoding: String,
            agent_coding: Option<&'static str>,
            stats: Arc<Stats>,
            in_flight: InFlight,
            telemetry: Arc<Telemetry>,
        ) -> Self {
            RequestLog {
                end_reason: None,
                started: Instant::now(),
                telemetry,
                upstream,
                model,
                tier,
                method,
                path,
                status,
                clock,
                body_len,
                wire_len,
                coding,
                ttfb,
                upstream_encoding,
                agent_coding,
                received: 0,
                received_wire: 0,
                agent_bytes: 0,
                first_chunk: None,
                ended_at: None,
                delivery: None,
                last_chunk: None,
                max_chunk_gap: Duration::ZERO,
                chunks: 0,
                token_progress: None,
                format: StreamFormat::Other,
                complete: false,
                usage: usage::Scanner::default(),
                stats,
                _in_flight: in_flight,
            }
        }

        /// The same numbers the log line renders, for an in-process observer.
        fn record(&self) -> RequestRecord {
            let usage = if self.complete {
                self.usage.usage()
            } else {
                None
            };
            RequestRecord {
                stamp: time::stamp(),
                upstream: self.upstream.clone(),
                model: self.model.clone(),
                tier: self.tier.clone(),
                method: self.method.clone(),
                path: self.path.clone(),
                status: self.status,
                dns: self.clock.dns(),
                tcp: self.clock.tcp(),
                tls: self.clock.tls(),
                body_len: self.body_len,
                wire_len: self.wire_len,
                coding: self.coding,
                upload: self.clock.upload_wall(),
                tcp_stats: self.clock.tcp_stats(),
                ttfb: self.ttfb,
                received: self.received,
                received_wire: self.received_wire,
                received_agent: self.agent_bytes,
                upstream_encoding: self.upstream_encoding.clone(),
                agent_encoding: self.agent_coding.map(str::to_owned),
                download: self.delivery.map(|timing| timing.span),
                max_gap: self.delivery.map(|timing| timing.max_gap),
                stream_timing: usage.and_then(|u| self.stream_timing(u.completion)),
                complete: self.complete,
                usage,
                flight: Some(self._in_flight.flight().id()),
            }
        }
    }

    impl RequestLog {
        /// Publish the running totals to the flight registry. What the agent got
        /// is the decoded count until the hop encodes.
        fn report_progress(&self) {
            let agent = if self.agent_coding.is_some() {
                self.agent_bytes
            } else {
                self.received
            };
            self._in_flight
                .flight()
                .progress(self.received, self.received_wire, agent);
        }

        /// Count a nonempty decoded upstream chunk on either side of a disconnect.
        fn received_chunk(&mut self, data: &[u8]) {
            let now = Instant::now();
            self.chunks = self.chunks.saturating_add(1);
            self.first_chunk.get_or_insert(now);
            if let Some(last) = self.last_chunk.replace(now) {
                self.max_chunk_gap = self.max_chunk_gap.max(now.saturating_duration_since(last));
            }
            self.received += data.len() as u64;
            self.stats
                .down_bytes
                .fetch_add(data.len() as u64, Ordering::Relaxed);
            self.format.observe(data);
            self.usage.push(data);
            if matches!(self.format, StreamFormat::Streaming) {
                self.observe_tokens(now);
            }
        }

        /// Use the chunk arrival time for both clocks. Equal counts (including
        /// input-only updates) leave the last increase at its original time.
        fn observe_tokens(&mut self, now: Instant) {
            let Some(n) = self.usage.cumulative_output() else {
                self.token_progress = None;
                return;
            };
            let at = now.duration_since(self.started).as_secs_f64();
            match self.token_progress.as_mut() {
                None => {
                    self.token_progress = Some(TokenProgress {
                        start_at: at,
                        start_tokens: n,
                        end_at: at,
                        end_tokens: n,
                    });
                }
                Some(progress) if n > progress.end_tokens => {
                    progress.end_at = at;
                    progress.end_tokens = n;
                }
                Some(_) => {}
            }
        }

        fn stream_timing(&self, completion: u64) -> Option<StreamTiming> {
            if !matches!(self.format, StreamFormat::Streaming) {
                return None;
            }
            Some(StreamTiming {
                chunks: self.chunks,
                token_progress: self.token_progress.filter(|p| p.is_valid_for(completion)),
                ..self.timing_until(self.last_chunk?)?
            })
        }

        fn timing_until(&self, end: Instant) -> Option<StreamTiming> {
            Some(StreamTiming {
                span: end
                    .saturating_duration_since(self.first_chunk?)
                    .as_secs_f64(),
                max_gap: self
                    .max_chunk_gap
                    .max(end.saturating_duration_since(self.last_chunk?))
                    .as_secs_f64(),
                ..StreamTiming::default()
            })
        }

        /// The relay is over for the agent at `now`, so the wait since its last
        /// chunk is its last gap. Whatever is read after that, the agent never
        /// waited for.
        fn finish_delivery(&mut self) {
            let now = Instant::now();
            self.ended_at = Some(now);
            self.delivery = self.timing_until(now);
        }
    }

    impl Drop for RequestLog {
        fn drop(&mut self) {
            // Out of the registry first: a reader that sees the record must not
            // also still see the request in flight.
            self._in_flight.end();
            if let Some(reason) = self.end_reason {
                // A grace drain can still turn a client disconnect into a complete
                // response or a decoder error. Count only its final outcome.
                match reason {
                    EndReason::ClientDisconnect => {
                        self.stats.client_aborts.fetch_add(1, Ordering::Relaxed);
                    }
                    EndReason::UpstreamDisconnect
                    | EndReason::UpstreamError
                    | EndReason::ReadTimeout
                    | EndReason::DecodeError => {
                        self.stats.upstream_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    // Local encoding failures are not upstream failures. Header
                    // timeouts are already counted before a relay is created.
                    EndReason::EncodeError | EndReason::ResponseHeadersTimeout => {}
                }
                let ended = self.ended_at.unwrap_or_else(Instant::now);
                let message = format!(
                    "{} {} -> {} | upstream={} reason={} phase=response_body elapsed={:.3}s",
                    self.method,
                    self.path.split('?').next().unwrap_or(&self.path),
                    self.status,
                    self.upstream,
                    reason.name(),
                    self.ttfb + ended.saturating_duration_since(self.started).as_secs_f64(),
                );
                if matches!(reason, EndReason::ClientDisconnect) {
                    self.telemetry.info(&message);
                } else {
                    self.telemetry.warn(&message);
                }
            }
            self.telemetry.emit(Event::Request(Arc::new(self.record())));
        }
    }

    /// Streams the upstream response to the agent, decoding as it goes.
    ///
    /// Dropping this — which is what an agent disconnect does — hands the
    /// upstream body to a short grace read (`GRACE`); past that it is dropped,
    /// and hyper then closes that HTTP/1.1 connection. That disconnect is what
    /// makes the engine abort the generation.
    pub struct RelayBody {
        upstream: Option<Incoming>,
        decoder: Decoder,
        /// Set when the agent offered a coding: every decoded chunk is re-encoded
        /// on its way out, so the hop costs the agent less than the answer.
        encoder: Option<Encoder>,
        lease: Option<Lease>,
        log: Option<RequestLog>,
        deadline: Pin<Box<tokio::time::Sleep>>,
    }

    impl RelayBody {
        pub fn new(
            upstream: Incoming,
            decoder: Decoder,
            encoder: Option<Encoder>,
            lease: Lease,
            log: RequestLog,
        ) -> Self {
            RelayBody {
                upstream: Some(upstream),
                decoder,
                encoder,
                lease: Some(lease),
                log: Some(log),
                deadline: Box::pin(tokio::time::sleep(READ_TIMEOUT)),
            }
        }

        /// Observe the response format and Kimi's cache-write lifetime headers.
        pub fn usage_headers(mut self, headers: &HeaderMap) -> Self {
            let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            if let Some(log) = self.log.as_mut() {
                log.usage
                    .header_writes(value(usage::WRITE_5M_HEADER), value(usage::WRITE_1H_HEADER));
                log.format =
                    StreamFormat::from_response(&log.method, &log.path, log.status, headers);
            }
            self
        }

        fn finish(&mut self) {
            if let Some(log) = self.log.as_mut() {
                log.finish_delivery();
            }
            // Only a body read to completion leaves the connection reusable.
            if self.log.as_ref().is_some_and(|log| log.complete)
                && let Some(lease) = self.lease.as_mut()
            {
                lease.release();
            }
            self.upstream = None;
            // An error must stop the driver even if the caller retains this body.
            self.lease = None;
            // End the flight at EOF or failure, independent of the caller's drop.
            self.log = None;
        }

        fn fail(&mut self, reason: EndReason) {
            if let Some(log) = self.log.as_mut() {
                log.end_reason.get_or_insert(reason);
                log.complete = false;
            }
            self.finish();
        }

        /// One frame on its way to the agent, counted only when the hop encodes:
        /// otherwise the payload is the decoded bytes the log already counted.
        fn count_agent(&mut self, len: usize) {
            let Some(log) = self.log.as_mut() else { return };
            if log.agent_coding.is_some() {
                log.agent_bytes += len as u64;
                log.stats
                    .agent_bytes
                    .fetch_add(len as u64, Ordering::Relaxed);
            }
            log.report_progress();
        }
    }

    impl Drop for RelayBody {
        fn drop(&mut self) {
            // `finish` has already taken the body of an answer that ended, failed
            // or timed out; what is left here is an answer the agent walked out on.
            let Some(upstream) = self.upstream.take() else {
                return;
            };
            if let Some(log) = self.log.as_mut() {
                log.finish_delivery();
                log.end_reason.get_or_insert(EndReason::ClientDisconnect);
            }
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            runtime.spawn(drain(
                upstream,
                std::mem::replace(&mut self.decoder, Decoder::identity()),
                self.lease.take(),
                self.log.take(),
            ));
        }
    }

    /// Read the rest of an answer the agent stopped reading, for at most `GRACE`
    /// and `GRACE_BYTES` more of it. An answer that ends within them is recorded
    /// as complete, with the usage its last chunk carried, and its connection is
    /// pooled; one that does not is dropped here, cut, as the agent's disconnect
    /// would have dropped it at once.
    async fn drain(
        mut upstream: Incoming,
        mut decoder: Decoder,
        mut lease: Option<Lease>,
        mut log: Option<RequestLog>,
    ) {
        let rest = async {
            let mut more = 0u64;
            loop {
                let decoded = match decoder.next_chunk() {
                    Ok(Some(decoded)) => decoded,
                    Ok(None) => {
                        let Some(frame) = upstream.frame().await else {
                            break;
                        };
                        let frame = match frame {
                            Ok(frame) => frame,
                            Err(error) => {
                                if let Some(log) = log.as_mut() {
                                    log.end_reason = Some(EndReason::upstream(&error));
                                }
                                return false;
                            }
                        };
                        let Ok(data) = frame.into_data() else {
                            continue;
                        };
                        if let Some(log) = log.as_mut() {
                            log.received_wire += data.len() as u64;
                            log.stats
                                .down_wire_bytes
                                .fetch_add(data.len() as u64, Ordering::Relaxed);
                        }
                        decoder.feed(data);
                        // Even a stream of empty compressed frames must yield to
                        // the grace timer instead of keeping this poll alive.
                        tokio::task::yield_now().await;
                        continue;
                    }
                    Err(_) => {
                        if let Some(log) = log.as_mut() {
                            log.end_reason = Some(EndReason::DecodeError);
                        }
                        return false;
                    }
                };
                if decoded.is_empty() {
                    tokio::task::yield_now().await;
                    continue;
                }
                if let Some(log) = log.as_mut() {
                    log.received_chunk(&decoded);
                }
                // More than a closing event: the engine is still generating.
                more += decoded.len() as u64;
                if more > GRACE_BYTES {
                    return false;
                }
                tokio::task::yield_now().await;
            }
            if decoder.finish().is_err() {
                if let Some(log) = log.as_mut() {
                    log.end_reason = Some(EndReason::DecodeError);
                }
                return false;
            }
            true
        };
        let ended = tokio::time::timeout(GRACE, rest).await.unwrap_or(false);
        if ended {
            if let Some(log) = log.as_mut() {
                log.complete = true;
                log.end_reason = None;
            }
            if let Some(lease) = lease.as_mut() {
                lease.release();
            }
        }
        // The connection goes back, or away, before the record says the request
        // is over; the record is emitted by the log's drop.
        drop(lease);
        drop(upstream);
        drop(log);
    }

    impl Body for RelayBody {
        type Data = Bytes;
        type Error = std::io::Error;

        fn is_end_stream(&self) -> bool {
            self.upstream.is_none()
        }

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            // Bound codec work per poll, including streams of empty members.
            for _ in 0..32 {
                if self.upstream.is_none() {
                    return Poll::Ready(None);
                }
                match self.decoder.next_chunk() {
                    Ok(Some(decoded)) => {
                        if decoded.is_empty() {
                            continue;
                        }
                        if let Some(log) = self.log.as_mut() {
                            log.received_chunk(&decoded);
                        }
                        let payload = match self.encoder.as_mut() {
                            Some(encoder) => match encoder.push(&decoded) {
                                Ok(payload) => payload,
                                Err(err) => {
                                    self.fail(EndReason::EncodeError);
                                    return Poll::Ready(Some(Err(err)));
                                }
                            },
                            None => decoded,
                        };
                        self.count_agent(payload.len());
                        return Poll::Ready(Some(Ok(Frame::data(payload))));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        self.fail(EndReason::DecodeError);
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                let Some(upstream) = self.upstream.as_mut() else {
                    return Poll::Ready(None);
                };
                match Pin::new(upstream).poll_frame(cx) {
                    Poll::Ready(Some(Ok(frame))) => {
                        self.deadline
                            .as_mut()
                            .reset(tokio::time::Instant::now() + READ_TIMEOUT);
                        let Ok(data) = frame.into_data() else {
                            continue; // trailers: nothing to relay on an h1 leg
                        };
                        if let Some(log) = self.log.as_mut() {
                            log.received_wire += data.len() as u64;
                            log.stats
                                .down_wire_bytes
                                .fetch_add(data.len() as u64, Ordering::Relaxed);
                        }
                        self.decoder.feed(data);
                    }
                    Poll::Ready(Some(Err(err))) => {
                        self.fail(EndReason::upstream(&err));
                        return Poll::Ready(Some(Err(std::io::Error::other(err))));
                    }
                    Poll::Ready(None) => {
                        if let Err(err) = self.decoder.finish() {
                            self.fail(EndReason::DecodeError);
                            return Poll::Ready(Some(Err(err)));
                        }
                        // The engine reports the counts in its last chunk, so the
                        // body ending is what makes them this answer's.
                        if let Some(log) = self.log.as_mut() {
                            log.complete = true;
                        }
                        // The codec's epilogue is the agent's last frame: without it
                        // the stream it decodes would be truncated. `finish` takes
                        // the encoder, so this happens exactly once.
                        let tail = match self.encoder.as_mut().map(Encoder::finish) {
                            Some(Ok(tail)) if !tail.is_empty() => {
                                self.count_agent(tail.len());
                                Some(Ok(Frame::data(tail)))
                            }
                            Some(Err(err)) => {
                                self.fail(EndReason::EncodeError);
                                return Poll::Ready(Some(Err(err)));
                            }
                            _ => None,
                        };
                        self.finish();
                        return Poll::Ready(tail);
                    }
                    Poll::Pending => {
                        if self.deadline.as_mut().poll(cx).is_ready() {
                            self.fail(EndReason::ReadTimeout);
                            return Poll::Ready(Some(Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "upstream read timed out",
                            ))));
                        }
                        return Poll::Pending;
                    }
                }
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Mutex;

        use super::*;

        #[test]
        fn headerless_sse_recognition_survives_every_prefix_split() {
            let cases: &[(&[u8], bool)] = &[
            (b"data: {}\n\n", true),
            (
                b"\xef\xbb\xbf: keepalive\r\nid: 7\rretry: 1500\nevent: response.created\r\ndata: {}\r\n\r\n",
                true,
            ),
            (b"event: data: {}\r\n: data: {}\r\nid: data: {}\n\n", false),
            (b" data: {}\n\n", false),
            (b"{\"message\":\"data: streaming\"}", false),
            (b"[{\"data\": 1}, {\"data\": 2}]", false),
        ];
            for &(body, streaming) in cases {
                for split in 0..=body.len() {
                    let mut format = StreamFormat::from_response(
                        &Method::POST,
                        "/responses",
                        200,
                        &HeaderMap::new(),
                    );
                    format.observe(&body[..split]);
                    format.observe(&body[split..]);
                    assert_eq!(
                        matches!(format, StreamFormat::Streaming),
                        streaming,
                        "body={body:?}, split={split}"
                    );
                }
            }
        }

        /// What the sink saw per record: flights still registered, and the id.
        type Seen = Arc<Mutex<Vec<(usize, Option<u64>)>>>;

        /// A reader that sees the record must not still see the request in
        /// flight: the registry is emptied before the sink hears about it, and
        /// the record names the flight it ended.
        #[test]
        fn the_flight_leaves_before_its_record_is_emitted() {
            let seen: Seen = Arc::default();
            let telemetry = Arc::new_cyclic(|weak: &std::sync::Weak<Telemetry>| {
                let weak = weak.clone();
                let seen = Arc::clone(&seen);
                Telemetry::new(move |event| {
                    if let (Event::Request(record), Some(telemetry)) = (event, weak.upgrade()) {
                        let flying = telemetry.flights().len();
                        seen.lock().unwrap().push((flying, record.flight));
                    }
                })
            });
            let stats = Arc::new(Stats::default());
            let in_flight =
                InFlight::new(&stats, &telemetry, "alpha", "", &Method::POST, "/v1/x", 3);
            let id = in_flight.flight().id();
            let log = RequestLog::new(
                "alpha".into(),
                String::new(),
                None,
                Method::POST,
                "/v1/x".into(),
                200,
                Arc::new(PhaseClock::new()),
                3,
                3,
                Coding::None,
                0.1,
                "identity".into(),
                None,
                Arc::clone(&stats),
                in_flight,
                Arc::clone(&telemetry),
            );
            assert_eq!(telemetry.flights().len(), 1);
            assert_eq!(stats.in_flight.load(Ordering::Relaxed), 1);
            drop(log);
            assert_eq!(*seen.lock().unwrap(), vec![(0, Some(id))]);
            assert_eq!(stats.in_flight.load(Ordering::Relaxed), 0);
        }

        #[test]
        fn stream_timing_counts_chunks_and_filters_degenerate_progress() {
            let stats = Arc::new(Stats::default());
            let telemetry = Arc::new(Telemetry::default());
            let in_flight =
                InFlight::new(&stats, &telemetry, "alpha", "", &Method::POST, "/v1/x", 3);
            let mut log = RequestLog::new(
                "alpha".into(),
                String::new(),
                None,
                Method::POST,
                "/v1/x".into(),
                200,
                Arc::new(PhaseClock::new()),
                3,
                3,
                Coding::None,
                0.1,
                "identity".into(),
                None,
                Arc::clone(&stats),
                in_flight,
                Arc::clone(&telemetry),
            );
            log.format = StreamFormat::Streaming;
            log.received_chunk(b"data: one\n\n");
            log.received_chunk(b"data: {\"usage\":{\"input_tokens\":20,\"output_tokens\":12}}\n\n");
            log.finish_delivery();

            let delivery = log.delivery.expect("delivery timing");
            assert_eq!((delivery.chunks, delivery.token_progress), (0, None));
            let cut = log.record();
            assert!(cut.usage.is_none() && cut.stream_timing.is_none());
            log.complete = true;

            log.token_progress = Some(TokenProgress {
                start_at: 1.0,
                start_tokens: 10,
                end_at: 1.0,
                end_tokens: 12,
            });
            let timing = log.record().stream_timing.expect("stream timing");
            assert_eq!(timing.chunks, 2);
            assert_eq!(timing.token_progress, None);

            log.token_progress = Some(TokenProgress {
                start_at: 1.0,
                start_tokens: 12,
                end_at: 1.2,
                end_tokens: 12,
            });
            let timing = log.record().stream_timing.expect("stream timing");
            assert_eq!(timing.token_progress, None);

            let progress = TokenProgress {
                start_at: 1.0,
                start_tokens: 10,
                end_at: 1.2,
                end_tokens: 12,
            };
            log.token_progress = Some(progress);
            let timing = log.record().stream_timing.expect("stream timing");
            assert_eq!(timing.token_progress, Some(progress));
        }
    }
}

#[cfg(feature = "forwarder")]
pub(crate) use stream::EndReason;
#[cfg(feature = "forwarder")]
pub use stream::{READ_TIMEOUT, RelayBody, RequestLog};
