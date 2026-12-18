//! Request decompression to place after authentication and before an HTTP service.
//! Dictionaries live in bounded memory; neither content nor credentials are logged.
use crate::{
    dict::{self, DictionaryScope, Hash},
    relay::{OutBody, json_response},
};
use bytes::Bytes;
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::Body;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const ERROR_HEADER: &str = "x-portway-decode-error";
pub const CAPABILITIES_PATH: &str = "/__portway/capabilities";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReceiverConfig {
    /// Standalone forwarding policy; embedding users apply it to their forwarder.
    pub origin_compression: crate::origin::OriginCompressionConfig,
    pub dictionary_bytes: usize,
    /// Bodies kept per authentication context, newest first.
    pub dictionaries_per_scope: usize,
    pub dictionary_ttl_seconds: u64,
    pub min_dictionary_bytes: usize,
    pub max_dictionary_bytes: usize,
    pub max_body_bytes: usize,
    pub max_window_bytes: usize,
}
impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            origin_compression: Default::default(),
            // Bounds the total when bodies are large or contexts are many:
            // sixteen 4MB turns fill half of it.
            dictionary_bytes: 128 << 20,
            // A sender names only its own last eight confirmed bodies. Twice
            // that, so the turns it never confirms (aborted, failed) cannot
            // push out one it still holds.
            dictionaries_per_scope: 2 * dict::RING_ENTRIES,
            dictionary_ttl_seconds: 3600,
            min_dictionary_bytes: 32 << 10,
            max_dictionary_bytes: dict::MAX_BASE_BYTES,
            max_body_bytes: 256 << 20,
            max_window_bytes: dict::MAX_WINDOW_BYTES,
        }
    }
}
impl ReceiverConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_body_bytes == 0
            || self.dictionaries_per_scope == 0
            || self.dictionary_ttl_seconds == 0
            || self.min_dictionary_bytes == 0
            || self.min_dictionary_bytes > self.max_dictionary_bytes
            || self.max_dictionary_bytes > self.max_body_bytes
        {
            return Err(
                "receiver body, dictionary and TTL limits must be positive and ordered".into(),
            );
        }
        if !self.max_window_bytes.is_power_of_two()
            || !(1024..=dict::MAX_WINDOW_BYTES).contains(&self.max_window_bytes)
        {
            return Err(format!(
                "max_window_bytes must be a power of two between 1024 and {}",
                dict::MAX_WINDOW_BYTES
            ));
        }
        Ok(())
    }
}
struct Entry {
    scope: DictionaryScope,
    hash: Hash,
    body: Bytes,
    used: Instant,
}
#[derive(Default)]
struct Store {
    entries: VecDeque<Entry>,
    bytes: usize,
}
impl Store {
    fn expire_at(&mut self, now: Instant, ttl: Duration) -> usize {
        let mut removed = 0;
        while self
            .entries
            .front()
            .is_some_and(|e| now.saturating_duration_since(e.used) >= ttl)
        {
            let expired = self.entries.pop_front().expect("front exists");
            self.bytes = self.bytes.saturating_sub(expired.body.len());
            removed += 1;
        }
        removed
    }
    fn expire(&mut self, ttl: Duration) {
        self.expire_at(Instant::now(), ttl);
    }
    fn forget_scope(&mut self, scope: &DictionaryScope) {
        self.entries.retain(|entry| {
            if &entry.scope == scope {
                self.bytes = self.bytes.saturating_sub(entry.body.len());
                false
            } else {
                true
            }
        });
    }
    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
    fn get(&mut self, scope: &DictionaryScope, hash: &Hash, ttl: Duration) -> Option<Bytes> {
        self.expire(ttl);
        let at = self
            .entries
            .iter()
            .position(|e| &e.scope == scope && &e.hash == hash)?;
        let mut entry = self.entries.remove(at)?;
        entry.used = Instant::now();
        let body = entry.body.clone();
        self.entries.push_back(entry);
        Some(body)
    }
    fn put(
        &mut self,
        scope: DictionaryScope,
        body: Bytes,
        config: &ReceiverConfig,
    ) -> Option<Hash> {
        if body.len() < config.min_dictionary_bytes
            || body.len() > config.max_dictionary_bytes
            || body.len() > config.dictionary_bytes
        {
            return None;
        }
        self.expire(Duration::from_secs(config.dictionary_ttl_seconds));
        let hash = dict::sha256(&body);
        if let Some(at) = self
            .entries
            .iter()
            .position(|e| e.scope == scope && e.hash == hash)
        {
            self.bytes -= self.entries.remove(at).expect("entry exists").body.len();
        }
        // Each turn re-sends the whole conversation and is stored whole, so
        // a context's older bodies are dead weight long before they expire.
        while self.entries.iter().filter(|e| e.scope == scope).count()
            >= config.dictionaries_per_scope
        {
            let at = self
                .entries
                .iter()
                .position(|e| e.scope == scope)
                .expect("counted above");
            self.bytes -= self.entries.remove(at).expect("entry exists").body.len();
        }
        while body.len() > config.dictionary_bytes.saturating_sub(self.bytes) {
            self.bytes -= self
                .entries
                .pop_front()
                .expect("nonempty while over budget")
                .body
                .len();
        }
        self.bytes += body.len();
        self.entries.push_back(Entry {
            scope,
            hash,
            body,
            used: Instant::now(),
        });
        Some(hash)
    }
}
#[derive(Default)]
struct Counters {
    decoded: AtomicU64,
    wire: AtomicU64,
    plain: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    stored: AtomicU64,
}
pub struct Receiver {
    config: ReceiverConfig,
    store: Mutex<Store>,
    counters: Counters,
    inflate_slots: Arc<tokio::sync::Semaphore>,
}
/// The uncompressed request and an acknowledgement to attach to its response.
/// `finish` never changes the application's status or body.
pub struct DecodedRequest {
    pub request: Request<Bytes>,
    acknowledgement: Option<Hash>,
}
impl DecodedRequest {
    pub fn into_parts(self) -> (Request<Bytes>, Acknowledgement) {
        (self.request, Acknowledgement(self.acknowledgement))
    }
}
pub struct Acknowledgement(Option<Hash>);
impl Acknowledgement {
    pub fn finish<B>(self, mut response: Response<B>) -> Response<B> {
        // Only the decoder is allowed to signal a retry. Origin headers cannot.
        response.headers_mut().remove(ERROR_HEADER);
        response.headers_mut().remove(dict::MISS_HEADER);
        response.headers_mut().remove(dict::STORED_HEADER);
        if let Some(hash) = self.0 {
            response.headers_mut().insert(
                dict::STORED_HEADER,
                HeaderValue::from_str(&dict::hex(&hash)).expect("hex hash"),
            );
        }
        response
    }
}
impl Receiver {
    pub fn new(config: ReceiverConfig) -> Result<Arc<Self>, String> {
        let slots = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .clamp(2, 16);
        Self::with_slots(config, Arc::new(tokio::sync::Semaphore::new(slots)))
    }

    /// Keep the current dictionaries and counters unless decoder limits change.
    /// In-flight decodes can finish under the old limits, sharing the same
    /// concurrency bound with the replacement.
    pub fn reconfigured(self: &Arc<Self>, mut config: ReceiverConfig) -> Result<Arc<Self>, String> {
        // Only the forwarder uses the origin policy.
        config.origin_compression = self.config.origin_compression.clone();
        if config == self.config {
            return Ok(Arc::clone(self));
        }
        Self::with_slots(config, Arc::clone(&self.inflate_slots))
    }

    fn with_slots(
        config: ReceiverConfig,
        inflate_slots: Arc<tokio::sync::Semaphore>,
    ) -> Result<Arc<Self>, String> {
        config.validate()?;
        Ok(Arc::new(Self {
            config,
            store: Mutex::default(),
            counters: Counters::default(),
            inflate_slots,
        }))
    }
    pub fn capabilities(&self) -> Response<OutBody> {
        let mut response = json_response(
            StatusCode::OK,
            serde_json::json!({"request_encodings":["zstd","gzip"]}),
        );
        response.headers_mut().insert(
            "x-request-encodings",
            HeaderValue::from_static("zstd, gzip"),
        );
        if self.config.dictionary_bytes > 0 {
            response
                .headers_mut()
                .insert(dict::ADVERTISE_HEADER, HeaderValue::from_static("dcz"));
        }
        response
    }
    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    /// Release expired dictionary entries proactively (for example from a
    /// periodic background sweep), returning how many entries were evicted.
    pub fn prune_expired(&self) -> usize {
        self.prune_expired_at(Instant::now())
    }
    /// Deterministic variant of [`Self::prune_expired`] evaluated at `now`.
    pub fn prune_expired_at(&self, now: Instant) -> usize {
        self.lock_store()
            .expire_at(now, Duration::from_secs(self.config.dictionary_ttl_seconds))
    }
    /// Drop all retained dictionaries belonging to `scope`.
    pub fn forget_scope(&self, scope: &DictionaryScope) {
        self.lock_store().forget_scope(scope);
    }
    /// Drop every retained dictionary across all scopes.
    pub fn clear_dictionaries(&self) {
        self.lock_store().clear();
    }
    pub fn snapshot(&self) -> serde_json::Value {
        let counters = &self.counters;
        let store = self.lock_store();
        serde_json::json!({"decoded_requests":counters.decoded.load(Ordering::Relaxed),
            "wire_bytes":counters.wire.load(Ordering::Relaxed),"body_bytes":counters.plain.load(Ordering::Relaxed),
            "dict_hits":counters.hits.load(Ordering::Relaxed),"dict_misses":counters.misses.load(Ordering::Relaxed),
            "dict_stored":counters.stored.load(Ordering::Relaxed),"dictionary_bytes":store.bytes,"dictionary_entries":store.entries.len()})
    }
    /// Call only after your authentication layer has accepted the request.
    /// A DictionaryScope extension overrides the Authorization/Cookie partition.
    pub async fn decode<B>(
        self: &Arc<Self>,
        request: Request<B>,
    ) -> Result<DecodedRequest, DecodeError>
    where
        B: Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let (mut parts, body) = request.into_parts();
        let scope = parts
            .extensions
            .get::<DictionaryScope>()
            .cloned()
            .unwrap_or_else(|| DictionaryScope::from_headers(&parts.headers));
        if parts
            .headers
            .get_all(http::header::CONTENT_ENCODING)
            .iter()
            .count()
            > 1
        {
            return Err(reject(415, "multiple content encodings are unsupported"));
        }
        let coding = parts
            .headers
            .get(http::header::CONTENT_ENCODING)
            .map(|v| v.to_str().unwrap_or("unsupported"))
            .unwrap_or("identity")
            .trim()
            .to_ascii_lowercase();
        let coding = if coding.is_empty() {
            "identity".to_owned()
        } else {
            coding
        };
        if !matches!(
            coding.as_str(),
            "identity" | "zstd" | "gzip" | "x-gzip" | "dcz"
        ) || (coding == "dcz" && self.config.dictionary_bytes == 0)
        {
            return Err(reject(415, "unsupported content encoding"));
        }
        let keep = parts
            .headers
            .get(dict::STORE_HEADER)
            .is_some_and(|v| v == "1");
        let raw = crate::body::collect_raw(body, self.config.max_body_bytes)
            .await
            .map_err(|err| reject(err.status().as_u16(), &err.to_string()))?;
        let wire = raw.len();
        let encoded = coding != "identity";
        let receiver = Arc::clone(self);
        let (body, acknowledgement) = if encoded {
            let permit = Arc::clone(&self.inflate_slots)
                .acquire_owned()
                .await
                .map_err(|_| reject(500, "decompression limiter closed"))?;
            tokio::task::spawn_blocking(move || {
                // Cancelling the caller cannot stop a running blocking task.
                // Keep its slot until inflation itself finishes.
                let _permit = permit;
                receiver.inflate(&coding, raw, scope, keep)
            })
            .await
            .map_err(|_| reject(500, "decompression worker failed"))??
        } else {
            (raw, None)
        };
        if encoded {
            self.counters.decoded.fetch_add(1, Ordering::Relaxed);
            self.counters.wire.fetch_add(wire as u64, Ordering::Relaxed);
            self.counters
                .plain
                .fetch_add(body.len() as u64, Ordering::Relaxed);
        }
        parts.headers.remove(http::header::CONTENT_ENCODING);
        parts.headers.remove(dict::STORE_HEADER);
        parts.headers.remove(dict::STORED_HEADER);
        parts.headers.remove(dict::MISS_HEADER);
        parts.headers.remove(ERROR_HEADER);
        let had_body_framing = parts.headers.contains_key(http::header::CONTENT_LENGTH)
            || parts.headers.contains_key(http::header::TRANSFER_ENCODING);
        parts.headers.remove(http::header::TRANSFER_ENCODING);
        if !body.is_empty() || encoded || had_body_framing {
            parts.headers.insert(
                http::header::CONTENT_LENGTH,
                HeaderValue::from(body.len() as u64),
            );
        } else {
            parts.headers.remove(http::header::CONTENT_LENGTH);
        }
        Ok(DecodedRequest {
            request: Request::from_parts(parts, body),
            acknowledgement,
        })
    }
    /// Minimal middleware adapter for handlers returning Portway's streaming body.
    pub async fn handle<B, F, Fut>(
        self: &Arc<Self>,
        request: Request<B>,
        next: F,
    ) -> Response<OutBody>
    where
        B: Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
        F: FnOnce(Request<Bytes>) -> Fut,
        Fut: std::future::Future<Output = Response<OutBody>>,
    {
        if request.method() == http::Method::GET && request.uri().path() == CAPABILITIES_PATH {
            return self.capabilities();
        }
        let decoded = match self.decode(request).await {
            Ok(d) => d,
            Err(error) => return error.into_response(),
        };
        let (request, ack) = decoded.into_parts();
        ack.finish(next(request).await)
    }
    fn inflate(
        &self,
        coding: &str,
        raw: Bytes,
        scope: DictionaryScope,
        keep: bool,
    ) -> Result<(Bytes, Option<Hash>), DecodeError> {
        let body = match coding {
            "gzip" | "x-gzip" => inflate_gzip(&raw, self.config.max_body_bytes)?,
            "zstd" => inflate_zstd(&raw, None, &self.config)?,
            "dcz" => {
                let Some((hash, payload)) = dict::parse_header(&raw) else {
                    return Err(reject(400, "invalid dcz header"));
                };
                let base = self.lock_store().get(
                    &scope,
                    &hash,
                    Duration::from_secs(self.config.dictionary_ttl_seconds),
                );
                let Some(base) = base else {
                    self.counters.misses.fetch_add(1, Ordering::Relaxed);
                    return Err(reject(412, "dictionary not found"));
                };
                let body = inflate_zstd(payload, Some(&base), &self.config)?;
                self.counters.hits.fetch_add(1, Ordering::Relaxed);
                body
            }
            _ => return Err(reject(415, "unsupported content encoding")),
        };
        let hash = if keep && self.config.dictionary_bytes > 0 {
            self.lock_store().put(scope, body.clone(), &self.config)
        } else {
            None
        };
        if hash.is_some() {
            self.counters.stored.fetch_add(1, Ordering::Relaxed);
        }
        Ok((body, hash))
    }
}
/// A request rejected before the application is invoked.
#[derive(Debug)]
pub struct DecodeError {
    status: StatusCode,
    message: String,
}
impl DecodeError {
    pub fn status(&self) -> StatusCode {
        self.status
    }
    pub fn message(&self) -> &str {
        &self.message
    }
    pub fn is_dict_miss(&self) -> bool {
        self.status == StatusCode::PRECONDITION_FAILED
    }
    pub fn into_response(self) -> Response<OutBody> {
        let mut response = json_response(
            self.status,
            serde_json::json!({"error":{"message":self.message,"type":"request_decoding_error"}}),
        );
        response
            .headers_mut()
            .insert(ERROR_HEADER, HeaderValue::from_static("1"));
        if self.status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            response.headers_mut().insert(
                http::header::ACCEPT_ENCODING,
                HeaderValue::from_static("zstd, gzip"),
            );
        }
        if self.status == StatusCode::PRECONDITION_FAILED {
            response
                .headers_mut()
                .insert(dict::MISS_HEADER, HeaderValue::from_static("1"));
        }
        response
    }
}
impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for DecodeError {}
fn reject(status: u16, message: &str) -> DecodeError {
    DecodeError {
        status: StatusCode::from_u16(status).expect("valid status"),
        message: message.into(),
    }
}
fn inflate_gzip(raw: &[u8], limit: usize) -> Result<Bytes, DecodeError> {
    let mut decoder = flate2::Decompress::new_gzip(15);
    let mut out = Vec::new();
    let mut scratch = [0; 65536];
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder
            .decompress(
                &raw[before_in as usize..],
                &mut scratch,
                flate2::FlushDecompress::None,
            )
            .map_err(|_| reject(400, "invalid gzip stream"))?;
        let written = (decoder.total_out() - before_out) as usize;
        if written > limit.saturating_sub(out.len()) {
            return Err(reject(413, "decoded body exceeds configured limit"));
        }
        out.extend_from_slice(&scratch[..written]);
        if status == flate2::Status::StreamEnd {
            if decoder.total_in() != raw.len() as u64 {
                return Err(reject(400, "trailing gzip data"));
            }
            return Ok(exact(out));
        }
        if decoder.total_in() == before_in && written == 0 {
            return Err(reject(400, "truncated gzip stream"));
        }
    }
}
fn inflate_zstd(
    raw: &[u8],
    base: Option<&[u8]>,
    config: &ReceiverConfig,
) -> Result<Bytes, DecodeError> {
    dict::decompress_zstd(raw, base, config.max_body_bytes, config.max_window_bytes)
        .map(Bytes::from)
        .map_err(|err| {
            let status = match err {
                dict::DecompressError::TooLarge => 413,
                _ => 400,
            };
            reject(status, &err.to_string())
        })
}

/// The decoded body without the spare capacity growth left behind, up to half
/// the allocation: `Bytes` keeps all of it, and a stored body is counted by
/// its length.
fn exact(mut out: Vec<u8>) -> Bytes {
    out.shrink_to_fit();
    out.into()
}

/// Capability documents are small; decoding them has the same bounded codec rules.
#[cfg(feature = "forwarder")]
pub(crate) fn decode_probe(raw: &[u8], encoding: &str) -> Result<Bytes, DecodeError> {
    let config = ReceiverConfig {
        max_body_bytes: 1 << 20,
        ..ReceiverConfig::default()
    };
    match encoding.trim().to_ascii_lowercase().as_str() {
        "identity" | "" => Ok(Bytes::copy_from_slice(raw)),
        "gzip" | "x-gzip" => inflate_gzip(raw, config.max_body_bytes),
        "zstd" => inflate_zstd(raw, None, &config),
        _ => Err(reject(415, "unsupported capability response encoding")),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_preserves_compatible_decoders_and_shares_the_worker_limit() {
        let receiver = Receiver::new(ReceiverConfig::default()).unwrap();
        let mut config = ReceiverConfig::default();
        config.origin_compression.mode = crate::origin::OriginCompressionMode::Auto;
        let same = receiver.reconfigured(config.clone()).unwrap();
        assert!(Arc::ptr_eq(&receiver, &same));

        config.dictionary_bytes = 0;
        let replacement = receiver.reconfigured(config.clone()).unwrap();
        assert!(!Arc::ptr_eq(&receiver, &replacement));
        assert!(Arc::ptr_eq(
            &receiver.inflate_slots,
            &replacement.inflate_slots
        ));
        assert!(
            receiver
                .capabilities()
                .headers()
                .contains_key(dict::ADVERTISE_HEADER)
        );
        assert!(
            !replacement
                .capabilities()
                .headers()
                .contains_key(dict::ADVERTISE_HEADER)
        );
        config.max_body_bytes = 0;
        assert!(receiver.reconfigured(config).is_err());
    }

    #[tokio::test]
    async fn cancelled_decodes_hold_their_slots_until_workers_finish() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let receiver = Receiver::new(ReceiverConfig::default()).unwrap();
        let slots = receiver.inflate_slots.available_permits();
        let request = || {
            let mut raw = dict::DCZ_MAGIC.to_vec();
            raw.extend_from_slice(&[0; 32]);
            Request::builder()
                .header("content-encoding", "dcz")
                .body(http_body_util::Full::new(Bytes::from(raw)))
                .unwrap()
        };
        let mut waiting = Box::pin(receiver.decode(request()));
        {
            // Pause real workers at the dictionary lookup without timing sleeps.
            let _store = receiver.store.lock().unwrap();
            let mut cx = Context::from_waker(Waker::noop());
            for remaining in (0..slots).rev() {
                let mut decode = Box::pin(receiver.decode(request()));
                assert!(decode.as_mut().poll(&mut cx).is_pending());
                drop(decode);
                assert_eq!(receiver.inflate_slots.available_permits(), remaining);
            }
            assert!(waiting.as_mut().poll(&mut cx).is_pending());
        }

        let error = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("a waiting decode resumes after a worker finishes")
            .err()
            .expect("the test dictionary is missing");
        assert_eq!(error.status(), StatusCode::PRECONDITION_FAILED);
        let all_slots = tokio::time::timeout(
            Duration::from_secs(5),
            receiver.inflate_slots.acquire_many(slots as u32),
        )
        .await
        .expect("all cancelled workers finish")
        .unwrap();
        drop(all_slots);
        assert_eq!(receiver.inflate_slots.available_permits(), slots);
    }

    #[test]
    fn dictionary_expiration_and_recent_use_follow_lru_order() {
        let config = ReceiverConfig {
            min_dictionary_bytes: 1,
            max_dictionary_bytes: 8,
            dictionary_bytes: 8,
            ..ReceiverConfig::default()
        };
        let mut store = Store::default();
        let scope = DictionaryScope::default();
        let hash = store
            .put(scope.clone(), Bytes::from_static(b"one"), &config)
            .unwrap();
        store.entries[0].used = Instant::now() - Duration::from_secs(3601);
        assert!(
            store
                .get(&scope, &hash, Duration::from_secs(3600))
                .is_none()
        );
        assert_eq!(store.bytes, 0);
        let first = store
            .put(scope.clone(), Bytes::from_static(b"aaa"), &config)
            .unwrap();
        let second = store
            .put(scope.clone(), Bytes::from_static(b"bbb"), &config)
            .unwrap();
        assert!(
            store
                .get(&scope, &first, Duration::from_secs(3600))
                .is_some()
        );
        store.put(scope.clone(), Bytes::from_static(b"ccc"), &config);
        assert!(
            store
                .get(&scope, &second, Duration::from_secs(3600))
                .is_none()
        );
        assert!(
            store
                .get(&scope, &first, Duration::from_secs(3600))
                .is_some()
        );
    }

    #[tokio::test]
    async fn receiver_supports_proactive_expiry_scope_eviction_and_error_inspection() {
        let config = ReceiverConfig {
            min_dictionary_bytes: 8,
            max_dictionary_bytes: 1024,
            max_body_bytes: 2048,
            dictionary_bytes: 2048,
            dictionary_ttl_seconds: 60,
            ..ReceiverConfig::default()
        };
        let receiver = Receiver::new(config).unwrap();
        let alice = DictionaryScope::new(b"alice");
        let bob = DictionaryScope::new(b"bob");
        let payload = Bytes::from_static(b"hello dictionary store payload");
        let compressed = zstd::bulk::compress(&payload, 3).unwrap();

        for scope in [&alice, &bob] {
            let mut req = Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-encoding", "zstd")
                .header(dict::STORE_HEADER, "1")
                .body(http_body_util::Full::new(Bytes::from(compressed.clone())))
                .unwrap();
            req.extensions_mut().insert(scope.clone());
            receiver.decode(req).await.unwrap();
        }
        assert_eq!(receiver.snapshot()["dictionary_entries"], 2);

        receiver.forget_scope(&alice);
        assert_eq!(receiver.snapshot()["dictionary_entries"], 1);
        assert_eq!(receiver.snapshot()["dictionary_bytes"], payload.len());

        // A missing dictionary reports status 412, is_dict_miss() == true, and message().
        let dcz_wire = dict::compress(
            b"hello dictionary store payload turn 2",
            &dict::Base {
                hash: dict::sha256(&payload),
                body: payload.clone(),
            },
            3,
        )
        .unwrap();
        let mut miss_req = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-encoding", dict::ADVERTISED_AS)
            .body(http_body_util::Full::new(Bytes::from(dcz_wire)))
            .unwrap();
        miss_req.extensions_mut().insert(alice.clone());
        let err = receiver.decode(miss_req).await.err().unwrap();
        assert_eq!(err.status(), StatusCode::PRECONDITION_FAILED);
        assert!(err.is_dict_miss());
        assert_eq!(err.message(), "dictionary not found");

        // Proactive TTL sweep releases Bob's idle entry without another request.
        let future = Instant::now() + Duration::from_secs(60);
        assert_eq!(receiver.prune_expired_at(future), 1);
        assert_eq!(receiver.snapshot()["dictionary_entries"], 0);
        assert_eq!(receiver.snapshot()["dictionary_bytes"], 0);

        // clear_dictionaries empties the store immediately.
        let mut req = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-encoding", "zstd")
            .header(dict::STORE_HEADER, "1")
            .body(http_body_util::Full::new(Bytes::from(compressed)))
            .unwrap();
        req.extensions_mut().insert(bob);
        receiver.decode(req).await.unwrap();
        assert_eq!(receiver.snapshot()["dictionary_entries"], 1);
        receiver.clear_dictionaries();
        assert_eq!(receiver.snapshot()["dictionary_entries"], 0);
        assert_eq!(receiver.snapshot()["dictionary_bytes"], 0);
    }
}
