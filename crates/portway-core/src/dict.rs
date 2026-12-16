//! Previous-body dictionaries: an agent re-uploads its whole conversation
//! every turn, so the body just sent is a near-perfect zstd dictionary for the
//! next one. Only changes need to be represented when the previous body is shared.
//!
//! The upstream keeps what it was asked to keep (`X-Dict-Store`) under the body's
//! SHA-256 and says so (`X-Dict-Stored`); the next request names that hash in
//! the RFC 9842 `dcz` header. Nothing here identifies a user or a session:
//! the hash is the address. Protocol: `docs/protocol.md`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use zstd::zstd_safe::{CCtx, CParameter, Strategy, compress_bound};

pub const ADVERTISED_AS: &str = "dcz";
pub const ADVERTISE_HEADER: &str = "x-request-dictionary";
pub const STORE_HEADER: &str = "x-dict-store";
pub const STORED_HEADER: &str = "x-dict-stored";
pub const MISS_HEADER: &str = "x-dict-miss";

/// RFC 9842 section 5: a zstd skippable-frame header announcing 32 bytes.
pub const DCZ_MAGIC: [u8; 8] = [0x5e, 0x2a, 0x4d, 0x18, 0x20, 0x00, 0x00, 0x00];
/// Confirmed bases kept per route. One conversation needs one; the rest cover
/// sub-agents and conversations that interleave.
pub(crate) const RING_ENTRIES: usize = 8;
const RING_BYTES: usize = 64 << 20;
/// Sender base limit and default receiver per-entry storage limit.
pub const MAX_BASE_BYTES: usize = 32 << 20;
/// Sender base-plus-body limit and default receiver decoder window limit.
pub const MAX_WINDOW_BYTES: usize = 128 << 20;

/// A first sighting of a multi-megabyte upload should not evict a useful base.
const LARGE_BODY_BYTES: usize = 2 << 20;
const RECENT_FINGERPRINTS: usize = 32;
const FINGERPRINT_TTL: Duration = Duration::from_secs(10 * 60);

/// Require at least a third of the new body's bytes to match one previous body.
fn minimum_shared_bytes(body_len: usize) -> usize {
    body_len.div_ceil(3)
}

fn fits_dictionary_window(body_len: usize) -> bool {
    let required = minimum_shared_bytes(body_len);
    required <= MAX_BASE_BYTES && body_len.saturating_add(required) <= MAX_WINDOW_BYTES
}

pub type Hash = [u8; 32];

pub fn sha256(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

pub fn hex(hash: &Hash) -> String {
    use std::fmt::Write;
    hash.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[derive(Clone)]
pub struct Base {
    pub hash: Hash,
    pub body: Bytes,
}

/// Count bytes by content-defined block. An insertion before an image changes
/// nearby block boundaries, but the chunker synchronizes again inside the image.
struct Fingerprint {
    len: usize,
    blocks: HashMap<Hash, usize>,
}

impl Fingerprint {
    fn new(body: &[u8]) -> Self {
        let mut blocks = HashMap::new();
        for chunk in fastcdc::v2020::FastCDC::new(body, 16 << 10, 64 << 10, 256 << 10) {
            let hash = sha256(&body[chunk.offset..chunk.offset + chunk.length]);
            *blocks.entry(hash).or_default() += chunk.length;
        }
        Self {
            len: body.len(),
            blocks,
        }
    }

    fn for_matching(body: &[u8]) -> Option<Arc<Self>> {
        // Smaller bases cannot cover a third of even the smallest large request.
        (body.len() >= minimum_shared_bytes(LARGE_BODY_BYTES)).then(|| Arc::new(Self::new(body)))
    }

    fn reuse_score(&self, previous: &Self) -> Option<usize> {
        let required = minimum_shared_bytes(self.len);
        if previous.len < required {
            return None;
        }
        // Count repeated blocks only as many times as both bodies contain them.
        let shared = self
            .blocks
            .iter()
            .filter_map(|(hash, bytes)| previous.blocks.get(hash).map(|other| bytes.min(other)))
            .sum::<usize>();
        (shared >= required).then_some(shared)
    }
}

/// Carry the precomputed fingerprint through the receiver acknowledgement.
pub(crate) struct StoreRequest {
    pub hash: Hash,
    fingerprint: Option<Arc<Fingerprint>>,
}

#[derive(Clone)]
struct Confirmed {
    scope: DictionaryScope,
    base: Base,
    fingerprint: Option<Arc<Fingerprint>>,
}

struct Observation {
    scope: DictionaryScope,
    fingerprint: Arc<Fingerprint>,
    at: Instant,
}

#[derive(Default)]
struct History {
    confirmed: VecDeque<Confirmed>,
    // First sightings retain block hashes only. A second similar request can
    // ask for storage, even while the first is still in flight.
    recent: VecDeque<Observation>,
}

/// Bounded, credential-scoped history for a single route.
#[derive(Default)]
pub struct Ring(Mutex<History>);

impl Ring {
    /// Pick a confirmed base by shared prefix for small bodies, or by shared
    /// block coverage for large ones. Looking up a base does not seed the history.
    pub fn pick(&self, body: &[u8]) -> Option<Base> {
        self.pick_scoped(body, &DictionaryScope::default())
    }
    pub fn pick_scoped(&self, body: &[u8], scope: &DictionaryScope) -> Option<Base> {
        if !fits_dictionary_window(body.len()) {
            return None;
        }
        let fingerprint = (body.len() >= LARGE_BODY_BYTES).then(|| Fingerprint::new(body));
        self.select(body, scope, fingerprint.as_ref())
    }

    fn select(
        &self,
        body: &[u8],
        scope: &DictionaryScope,
        fingerprint: Option<&Fingerprint>,
    ) -> Option<Base> {
        let candidates: Vec<_> = self
            .0
            .lock()
            .expect("ring lock")
            .confirmed
            .iter()
            .filter(|entry| {
                &entry.scope == scope
                    && entry.base.body.len().saturating_add(body.len()) <= MAX_WINDOW_BYTES
            })
            .cloned()
            .collect();
        candidates
            .into_iter()
            .filter_map(|entry| {
                let score = match fingerprint {
                    Some(current) => current.reuse_score(entry.fingerprint.as_deref()?)?,
                    None => common_prefix(&entry.base.body, body),
                };
                Some((score, entry.base))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, base)| base)
    }

    pub(crate) fn prepare(
        &self,
        body: &[u8],
        scope: &DictionaryScope,
    ) -> (Option<Base>, Option<StoreRequest>) {
        if !fits_dictionary_window(body.len()) {
            return (None, None);
        }
        let fingerprint = Fingerprint::for_matching(body);
        let large = fingerprint
            .as_ref()
            .filter(|_| body.len() >= LARGE_BODY_BYTES);
        let base = self.select(body, scope, large.map(Arc::as_ref));
        let store = body.len() <= MAX_BASE_BYTES
            && large.is_none_or(|current| base.is_some() || self.observe(scope, current));
        (
            base,
            store.then(|| StoreRequest {
                hash: sha256(body),
                fingerprint,
            }),
        )
    }

    fn observe(&self, scope: &DictionaryScope, current: &Arc<Fingerprint>) -> bool {
        let previous: Vec<_> = {
            let mut history = self.0.lock().expect("ring lock");
            let now = Instant::now();
            history
                .recent
                .retain(|entry| now.duration_since(entry.at) < FINGERPRINT_TTL);
            let previous = history
                .recent
                .iter()
                .rev()
                .filter(|entry| &entry.scope == scope)
                .map(|entry| Arc::clone(&entry.fingerprint))
                .collect();
            history.recent.push_back(Observation {
                scope: scope.clone(),
                fingerprint: Arc::clone(current),
                at: now,
            });
            if history.recent.len() > RECENT_FINGERPRINTS {
                history.recent.pop_front();
            }
            previous
        };
        previous
            .iter()
            .any(|candidate| current.reuse_score(candidate).is_some())
    }

    pub fn confirm(&self, hash: Hash, body: Bytes) {
        self.confirm_scoped(hash, body, DictionaryScope::default());
    }
    pub fn confirm_scoped(&self, hash: Hash, body: Bytes, scope: DictionaryScope) {
        if body.len() > MAX_BASE_BYTES {
            return;
        }
        let fingerprint = Fingerprint::for_matching(&body);
        self.confirm_store(StoreRequest { hash, fingerprint }, body, scope);
    }

    pub(crate) fn confirm_store(&self, store: StoreRequest, body: Bytes, scope: DictionaryScope) {
        let mut history = self.0.lock().expect("ring lock");
        let ring = &mut history.confirmed;
        ring.retain(|entry| entry.scope != scope || entry.base.hash != store.hash);
        ring.push_back(Confirmed {
            scope,
            base: Base {
                hash: store.hash,
                body,
            },
            fingerprint: store.fingerprint,
        });
        while ring.len() > RING_ENTRIES
            || ring
                .iter()
                .map(|entry| entry.base.body.len())
                .sum::<usize>()
                > RING_BYTES
        {
            ring.pop_front();
        }
    }

    pub fn forget(&self, hash: &Hash) {
        self.0
            .lock()
            .expect("ring lock")
            .confirmed
            .retain(|entry| &entry.base.hash != hash);
    }

    pub fn forget_scoped(&self, hash: &Hash, scope: &DictionaryScope) {
        self.0
            .lock()
            .expect("ring lock")
            .confirmed
            .retain(|entry| &entry.scope != scope || &entry.base.hash != hash);
    }

    pub fn clear(&self) {
        *self.0.lock().expect("ring lock") = History::default();
    }

    pub fn len(&self) -> usize {
        self.0.lock().expect("ring lock").confirmed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const STRIDE: usize = 4096;
    let mut at = 0;
    for (x, y) in a.chunks(STRIDE).zip(b.chunks(STRIDE)) {
        if x != y {
            return at + x.iter().zip(y).take_while(|(p, q)| p == q).count();
        }
        at += x.len().min(y.len());
    }
    at
}

/// First level at which zstd's tables (`clevels.h`, zstd 1.6) select a
/// binary-tree strategy for some input size. From here up, every row is
/// `lazy2` or one of the tree strategies; below, none is.
const TREE_STRATEGY_LEVELS_FROM: i32 = 9;

/// The match finder a `dcz` frame is held to, when the level alone would pick
/// a slower one.
///
/// `ref_prefix` makes zstd index the whole base again on every call, and the
/// strategy decides what that costs. The binary-tree strategies sort every
/// position of the base into a tree, which takes several times longer than
/// compressing the body. At the default level 11 zstd selects one whenever
/// base and body together fit in 256 KiB: an 80 KB body then took 3.5ms
/// against 0.3ms for `lazy2`, and on source code and prose the frames came
/// out within 2% of each other in total. At level 19 a 580 KB body took 60ms
/// against 2ms, for a 3 KB frame about 9% smaller.
///
/// The level still sets the table sizes and the search depth.
fn prefix_strategy(level: i32) -> Option<Strategy> {
    (level >= TREE_STRATEGY_LEVELS_FROM).then_some(Strategy::ZSTD_lazy2)
}

/// `body` as a `dcz` stream against `base`. The frame carries a checksum: a
/// raw-content dictionary has ID 0, so the frame alone cannot tell the decoder
/// it was handed the wrong one.
pub fn compress(body: &[u8], base: &Base, level: i32) -> std::io::Result<Vec<u8>> {
    let frame = frame(body, &base.body, level, prefix_strategy(level))?;
    let mut out = Vec::with_capacity(40 + frame.len());
    out.extend_from_slice(&DCZ_MAGIC);
    out.extend_from_slice(&base.hash);
    out.extend_from_slice(&frame);
    Ok(out)
}

/// One zstd frame of `body` with `prefix` as its raw-content dictionary.
/// `strategy` overrides the one `level` selects.
fn frame(
    body: &[u8],
    prefix: &[u8],
    level: i32,
    strategy: Option<Strategy>,
) -> std::io::Result<Vec<u8>> {
    // `ref_prefix` borrows the base for the context's lifetime, so this cannot
    // share the thread-local context plain zstd reuses. Creating one costs
    // well under the ~1ms the whole call takes on a 500KB body.
    let mut cctx = CCtx::create();
    let zstd_error = |code| std::io::Error::other(zstd::zstd_safe::get_error_name(code));
    cctx.set_parameter(CParameter::CompressionLevel(level))
        .map_err(zstd_error)?;
    cctx.set_parameter(CParameter::ChecksumFlag(true))
        .map_err(zstd_error)?;
    // `ref_prefix` only *allows* a base this large; the match finder still
    // searches no further back than `windowLog` (20 = 1 MiB at level 11), so
    // past ~4 MiB the far end of the base stops matching and the frame swells
    // to the size of the body. LDM is what reaches it, and it works with a
    // prefix — unlike `loadDictionary`/`CDict`, which silently disables it.
    const MIN_WINDOW_LOG: u32 = 10;
    let needed = prefix.len().saturating_add(body.len());
    let window_log = (needed.max(1).ilog2() + 1).clamp(MIN_WINDOW_LOG, MAX_WINDOW_BYTES.ilog2());
    cctx.set_parameter(CParameter::WindowLog(window_log))
        .map_err(zstd_error)?;
    cctx.set_parameter(CParameter::EnableLongDistanceMatching(true))
        .map_err(zstd_error)?;
    if let Some(strategy) = strategy {
        cctx.set_parameter(CParameter::Strategy(strategy))
            .map_err(zstd_error)?;
    }
    cctx.ref_prefix(prefix).map_err(zstd_error)?;

    let mut frame = Vec::with_capacity(compress_bound(body.len()));
    cctx.compress2(&mut frame, body).map_err(zstd_error)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_of(body: &[u8]) -> Base {
        Base {
            hash: sha256(body),
            body: Bytes::copy_from_slice(body),
        }
    }

    /// Incompressible on its own, so only the dictionary can shrink it.
    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 56) as u8
            })
            .collect()
    }

    /// zstd indexes the whole base again on every call. A binary-tree
    /// strategy makes that the slowest part of the request, so the levels that
    /// would select one search with `lazy2` instead.
    #[test]
    fn levels_that_select_a_tree_strategy_search_the_base_with_lazy2() {
        // Real source text: what a strategy gains depends on what it reads.
        const TEXT: &[u8] = include_bytes!("forwarder.rs");
        let turn = |context: usize, added: usize| {
            let previous = TEXT[..context].to_vec();
            (base_of(&previous), TEXT[..context + added].to_vec())
        };

        // Level 11 selects a tree strategy for 84 KB of base and body. If
        // zstd's tables stop doing that, these two frames are the same and
        // `prefix_strategy` has nothing left to cap.
        let (base, body) = turn(40_000, 4_000);
        let tree = frame(&body, &base.body, 11, None).unwrap();
        let lazy2 = frame(&body, &base.body, 11, Some(Strategy::ZSTD_lazy2)).unwrap();
        assert_ne!(tree, lazy2, "level 11 no longer selects a tree strategy");
        assert_eq!(compress(&body, &base, 11).unwrap()[40..], lazy2);
        // The tree bought a percent or two on text like this.
        assert!(
            lazy2.len() * 100 <= tree.len() * 110,
            "lazy2 took {} bytes against the tree's {}",
            lazy2.len(),
            tree.len()
        );
        let mut decoder = zstd::bulk::Decompressor::with_dictionary(&base.body).unwrap();
        assert_eq!(decoder.decompress(&lazy2, body.len()).unwrap(), body);

        // The cap starts where the tables first select a tree: level 9, for a
        // base and body within 16 KiB. One level down, the level's own
        // strategy stands.
        let (base, body) = turn(6_000, 1_000);
        let tree = frame(&body, &base.body, 9, None).unwrap();
        let lazy2 = frame(&body, &base.body, 9, Some(Strategy::ZSTD_lazy2)).unwrap();
        assert_ne!(tree, lazy2, "level 9 no longer selects a tree strategy");
        assert_eq!(compress(&body, &base, 9).unwrap()[40..], lazy2);
        assert_eq!(
            compress(&body, &base, 8).unwrap()[40..],
            frame(&body, &base.body, 8, None).unwrap()
        );
    }

    #[test]
    fn stream_is_the_rfc_header_then_a_frame_only_the_base_can_open() {
        let previous = noise(3 << 20, 1);
        let mut body = previous.clone();
        body.extend_from_slice(b"one more turn");
        let base = base_of(&previous);

        let wire = compress(&body, &base, 11).unwrap();
        assert_eq!(wire[..8], DCZ_MAGIC);
        assert_eq!(wire[8..40], base.hash);
        // 3MB of noise plus a tail: the far end of the base is still in reach.
        assert!(wire.len() < 2048, "{} bytes", wire.len());

        let mut decoder = zstd::bulk::Decompressor::with_dictionary(&previous).unwrap();
        assert_eq!(decoder.decompress(&wire[40..], body.len()).unwrap(), body);
        let mut wrong = zstd::bulk::Decompressor::with_dictionary(&noise(3 << 20, 2)).unwrap();
        assert!(wrong.decompress(&wire[40..], body.len()).is_err());
        assert!(zstd::bulk::decompress(&wire[40..], body.len()).is_err());
    }

    /// A base past `windowLog`'s default (level 11 uses 20, i.e. 1 MiB) puts its
    /// far end out of the match finder's reach, and the frame grows to roughly
    /// the size of the body. `ref_prefix` accepts a large base either way, so
    /// nothing else fails: only the ratio collapses.
    #[test]
    fn far_matches_stay_reachable_past_the_default_window() {
        for mb in [3, 6] {
            let previous = noise(mb << 20, 1);
            let mut body = previous.clone();
            body.extend_from_slice(b"one more turn");
            let wire = compress(&body, &base_of(&previous), 11).unwrap();
            assert!(
                wire.len() < 4096,
                "{mb} MiB base: {} bytes — far matches unreachable (windowLog unset?)",
                wire.len()
            );
        }
    }

    #[test]
    fn ring_prefers_the_longest_shared_prefix_and_stays_bounded() {
        let ring = Ring::default();
        assert!(ring.pick(b"anything").is_none());
        ring.confirm(
            sha256(b"conversation A turn 1"),
            "conversation A turn 1".into(),
        );
        ring.confirm(
            sha256(b"conversation B turn 1"),
            "conversation B turn 1".into(),
        );
        let picked = ring.pick(b"conversation A turn 1, then turn 2").unwrap();
        assert_eq!(picked.hash, sha256(b"conversation A turn 1"));

        ring.forget(&picked.hash);
        let fallback = ring.pick(b"conversation A turn 1, then turn 2").unwrap();
        assert_eq!(fallback.hash, sha256(b"conversation B turn 1"));

        for turn in 0..20u8 {
            ring.confirm(sha256(&[turn]), Bytes::from(vec![turn; 16]));
        }
        assert_eq!(ring.len(), RING_ENTRIES);
        ring.confirm(sha256(b"huge"), Bytes::from(vec![0; MAX_BASE_BYTES + 1]));
        assert_eq!(ring.len(), RING_ENTRIES);
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn common_prefix_counts_bytes_across_strides() {
        let a = vec![7u8; 10_000];
        let mut b = a.clone();
        assert_eq!(common_prefix(&a, &b), 10_000);
        b[9_000] = 0;
        assert_eq!(common_prefix(&a, &b), 9_000);
        assert_eq!(common_prefix(&a, &a[..5_000]), 5_000);
        assert_eq!(common_prefix(b"", &a), 0);
    }

    #[test]
    fn large_requests_pick_the_most_shared_content_even_after_a_prefix_edit() {
        let ring = Ring::default();
        let related = Bytes::from(noise(LARGE_BODY_BYTES, 1));
        let mut incoming = b"changed envelope".to_vec();
        incoming.extend_from_slice(&related);
        let mut decoy = incoming[..LARGE_BODY_BYTES / 2].to_vec();
        decoy.extend(noise(LARGE_BODY_BYTES / 2, 2));
        let expected = sha256(&related);
        ring.confirm(expected, related);
        ring.confirm(sha256(&decoy), Bytes::from(decoy));
        assert_eq!(ring.pick(&incoming).unwrap().hash, expected);
    }

    #[test]
    fn a_confirmed_smaller_base_still_works_when_the_next_body_crosses_two_mib() {
        let ring = Ring::default();
        let scope = DictionaryScope::default();
        let image = Bytes::from(noise(LARGE_BODY_BYTES * 3 / 4, 1));
        let (_, store) = ring.prepare(&image, &scope);
        let expected = sha256(&image);
        ring.confirm_store(store.unwrap(), image.clone(), scope.clone());
        let mut body = noise(LARGE_BODY_BYTES / 2, 2);
        body.extend_from_slice(&image);
        let (base, store) = ring.prepare(&body, &scope);
        assert_eq!(base.unwrap().hash, expected);
        assert!(store.is_some());
    }

    #[test]
    fn recent_fingerprints_expire_and_are_bounded_even_across_scopes() {
        let ring = Ring::default();
        let alice = DictionaryScope::new(b"alice");
        let bob = DictionaryScope::new(b"bob");
        let fingerprint = Arc::new(Fingerprint::new(b"first upload"));
        assert!(!ring.observe(&alice, &fingerprint));
        ring.0.lock().unwrap().recent[0].at -= FINGERPRINT_TTL;
        assert!(!ring.observe(&alice, &fingerprint));
        for _ in 0..RECENT_FINGERPRINTS {
            ring.observe(&bob, &fingerprint);
        }
        assert!(!ring.observe(&alice, &fingerprint));
        assert!(ring.observe(&alice, &fingerprint));
        ring.clear();
        assert!(!ring.observe(&alice, &fingerprint));
    }

    #[test]
    fn compress_handles_empty_and_tiny_inputs_with_exact_capacity() {
        for (base_bytes, body_bytes) in [(&b""[..], &b""[..]), (&b"short"[..], &b"short tail"[..])]
        {
            let base = base_of(base_bytes);
            let wire = compress(body_bytes, &base, 3).unwrap();
            assert_eq!(wire[..8], DCZ_MAGIC);
            assert_eq!(wire[8..40], base.hash);
            assert_eq!(wire.capacity(), wire.len());
            let mut decoder = zstd::bulk::Decompressor::with_dictionary(base_bytes).unwrap();
            assert_eq!(
                decoder.decompress(&wire[40..], body_bytes.len()).unwrap(),
                body_bytes
            );
        }
    }

    #[test]
    fn forget_scoped_only_evicts_the_matching_scope() {
        let ring = Ring::default();
        let body = Bytes::from_static(b"shared payload");
        let hash = sha256(&body);
        let alice = DictionaryScope::new(b"alice");
        let bob = DictionaryScope::new(b"bob");
        ring.confirm_scoped(hash, body.clone(), alice.clone());
        ring.confirm_scoped(hash, body.clone(), bob.clone());
        ring.forget_scoped(&hash, &alice);
        assert!(ring.pick_scoped(&body, &alice).is_none());
        assert!(ring.pick_scoped(&body, &bob).is_some());
    }
}

/// Local dictionary partition, never serialized onto the wire.
/// Applications with their own identity model can set this request extension.
#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct DictionaryScope(pub Hash);
impl DictionaryScope {
    pub fn new(context: &[u8]) -> Self {
        Self(sha256(context))
    }
    pub fn from_headers(headers: &http::HeaderMap) -> Self {
        let mut hash = Sha256::new();
        for name in ["authorization", "cookie", "x-api-key", "x-goog-api-key"] {
            for value in headers.get_all(name) {
                hash.update((value.as_bytes().len() as u64).to_le_bytes());
                hash.update(value.as_bytes());
            }
            hash.update([0xff]);
        }
        Self(hash.finalize().into())
    }
}
