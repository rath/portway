//! Previous-body dictionaries: an agent re-uploads its whole conversation
//! every turn, so the body just sent is a near-perfect zstd dictionary for the
//! next one. Only changes need to be represented when the previous body is shared.
//!
//! The upstream keeps what it was asked to keep (`X-Dict-Store`) under the body's
//! SHA-256 and says so (`X-Dict-Stored`); the next request names that hash in
//! the RFC 9842 `dcz` header. Nothing here identifies a user or a session:
//! the hash is the address. Protocol: `docs/protocol.md`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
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
/// Total length of the RFC 9842 `dcz` prefix: 8-byte magic plus 32-byte SHA-256.
pub const DCZ_HEADER_BYTES: usize = DCZ_MAGIC.len() + 32;
/// Confirmed bases kept per route by default. One conversation needs one; the
/// rest cover sub-agents and conversations that interleave.
pub(crate) const RING_ENTRIES: usize = 8;
const RING_BYTES: usize = 64 << 20;
/// Sender base limit and default receiver per-entry storage limit.
pub const MAX_BASE_BYTES: usize = 32 << 20;
/// Sender base-plus-body limit and default receiver decoder window limit.
pub const MAX_WINDOW_BYTES: usize = 128 << 20;

/// A first sighting of a multi-megabyte upload should not evict a useful base.
const LARGE_BODY_BYTES: usize = 2 << 20;
#[cfg(any(feature = "forwarder", test))]
const RECENT_FINGERPRINTS: usize = 32;
#[cfg(any(feature = "forwarder", test))]
const FINGERPRINT_TTL: Duration = Duration::from_secs(10 * 60);

/// Require at least a third of the new body's bytes to match one previous body.
fn minimum_shared_bytes(body_len: usize) -> usize {
    body_len.div_ceil(3)
}

fn fits_hybrid_window(body_len: usize, max_base_bytes: usize, max_window_bytes: usize) -> bool {
    let required = minimum_shared_bytes(body_len);
    required <= max_base_bytes && body_len.saturating_add(required) <= max_window_bytes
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

/// Parse an exact 64-character ASCII hexadecimal SHA-256 digest (case-insensitive).
pub fn parse_hex(value: &str) -> Option<Hash> {
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    let mut hash = [0u8; 32];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in hash.iter_mut().zip(pairs) {
        *slot = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(hash)
}

/// Parse the 40-byte RFC 9842 `dcz` header (`DCZ_MAGIC` + 32-byte SHA-256),
/// returning the named dictionary hash and the zstd frame payload that follows.
pub fn parse_header(wire: &[u8]) -> Option<(Hash, &[u8])> {
    let (header, payload) = wire.split_at_checked(DCZ_HEADER_BYTES)?;
    if header[..DCZ_MAGIC.len()] != DCZ_MAGIC {
        return None;
    }
    let hash: Hash = header[DCZ_MAGIC.len()..].try_into().ok()?;
    Some((hash, payload))
}

#[derive(Clone)]
pub struct Base {
    pub hash: Hash,
    pub body: Bytes,
}

/// A confirmed base ranked against an incoming request body.
#[derive(Clone)]
pub struct Candidate {
    pub base: Base,
    /// Bytes shared with the incoming body under the ring's [`MatchStrategy`]
    /// (exact common prefix length under [`MatchStrategy::Prefix`], or below 2 MiB).
    pub shared_bytes: usize,
}

/// How a dictionary ring scores confirmed bases against an incoming body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatchStrategy {
    /// Longest common prefix below 2 MiB; FastCDC block overlap at 2 MiB and
    /// above (requiring at least one third of the incoming body to match).
    #[default]
    Hybrid,
    /// Longest common prefix at every size. Avoids computing block fingerprints
    /// on confirmation, keeping `confirm` O(1) when called on an async worker.
    Prefix,
}

/// Capacity, retention and matching policy for [`ScopedRing`] and [`Ring`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RingConfig {
    /// Maximum confirmed bases retained across all scopes, or `None` for no
    /// global count cap (still bounded by `max_bytes` and `max_entries_per_scope`).
    pub max_entries: Option<usize>,
    /// Maximum confirmed bases retained per scope, or `None` for no per-scope cap.
    pub max_entries_per_scope: Option<usize>,
    /// Total byte budget across all retained bases; `0` disables retention.
    pub max_bytes: usize,
    /// Shortest body accepted into the ring.
    pub min_base_bytes: usize,
    /// Longest body accepted into the ring (at most [`MAX_BASE_BYTES`]).
    pub max_base_bytes: usize,
    /// Maximum `base.len() + body.len()` eligible for dictionary matching
    /// (at most [`MAX_WINDOW_BYTES`]).
    pub max_window_bytes: usize,
    /// Maximum age of a confirmed base before it expires, or `None` for no TTL.
    pub ttl: Option<Duration>,
    /// How candidates are scored against incoming bodies.
    pub matching: MatchStrategy,
}

impl Default for RingConfig {
    fn default() -> Self {
        Self {
            max_entries: Some(RING_ENTRIES),
            max_entries_per_scope: None,
            max_bytes: RING_BYTES,
            min_base_bytes: 0,
            max_base_bytes: MAX_BASE_BYTES,
            max_window_bytes: MAX_WINDOW_BYTES,
            ttl: None,
            matching: MatchStrategy::Hybrid,
        }
    }
}

impl RingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_entries == Some(0) || self.max_entries_per_scope == Some(0) {
            return Err("ring entry limits must be positive when set".into());
        }
        if self.min_base_bytes > self.max_base_bytes || self.max_base_bytes > MAX_BASE_BYTES {
            return Err(format!(
                "ring base limits must be ordered and at most {MAX_BASE_BYTES}"
            ));
        }
        if self.max_window_bytes == 0 || self.max_window_bytes > MAX_WINDOW_BYTES {
            return Err(format!(
                "ring max_window_bytes must be between 1 and {MAX_WINDOW_BYTES}"
            ));
        }
        if self.ttl == Some(Duration::ZERO) {
            return Err("ring ttl must be positive when set".into());
        }
        Ok(())
    }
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

/// What a sender does beyond selecting a base when it prepares a request.
///
/// These are the forwarder's choices, not the ring's: `pick` and `ranked`
/// never change the history, so neither belongs in [`RingConfig`].
#[cfg(any(feature = "forwarder", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreparePolicy {
    /// Ask for a large body to be stored the first time it is seen, rather
    /// than once similar content has recurred.
    pub seed_large_first_turn: bool,
}

/// Carry the precomputed fingerprint through the receiver acknowledgement.
#[cfg(any(feature = "forwarder", test))]
pub(crate) struct StoreRequest {
    pub hash: Hash,
    fingerprint: Option<Arc<Fingerprint>>,
}

struct Confirmed<S> {
    scope: S,
    base: Base,
    fingerprint: Option<Arc<Fingerprint>>,
    confirmed_at: Instant,
}

#[cfg(any(feature = "forwarder", test))]
struct Observation<S> {
    scope: S,
    fingerprint: Arc<Fingerprint>,
    at: Instant,
}

struct History<S> {
    confirmed: VecDeque<Confirmed<S>>,
    bytes: usize,
    // First sightings retain block hashes only. A second similar request can
    // ask for storage, even while the first is still in flight.
    #[cfg(any(feature = "forwarder", test))]
    recent: VecDeque<Observation<S>>,
}

impl<S> Default for History<S> {
    fn default() -> Self {
        Self {
            confirmed: VecDeque::new(),
            bytes: 0,
            #[cfg(any(feature = "forwarder", test))]
            recent: VecDeque::new(),
        }
    }
}

impl<S> History<S> {
    fn prune_at(&mut self, now: Instant, ttl: Option<Duration>) -> usize {
        let mut removed = 0;
        if let Some(ttl) = ttl {
            while let Some(front) = self.confirmed.front() {
                if now.saturating_duration_since(front.confirmed_at) < ttl {
                    break;
                }
                let expired = self.confirmed.pop_front().expect("front exists");
                self.bytes = self.bytes.saturating_sub(expired.base.body.len());
                removed += 1;
            }
        }
        #[cfg(any(feature = "forwarder", test))]
        self.recent
            .retain(|entry| now.saturating_duration_since(entry.at) < FINGERPRINT_TTL);
        removed
    }

    fn remove_confirmed(&mut self, predicate: impl FnMut(&Confirmed<S>) -> bool) {
        let doomed = positions(&self.confirmed, predicate);
        self.remove_confirmed_at(doomed);
    }

    fn remove_confirmed_at(&mut self, doomed: Vec<usize>) {
        let mut freed = 0;
        remove_positions(&mut self.confirmed, doomed, |entry| {
            freed += entry.base.body.len();
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    fn pop_oldest(&mut self) -> Option<Confirmed<S>> {
        let removed = self.confirmed.pop_front()?;
        self.bytes = self.bytes.saturating_sub(removed.base.body.len());
        Some(removed)
    }

    fn remove_at(&mut self, index: usize) -> Option<Confirmed<S>> {
        let removed = self.confirmed.remove(index)?;
        self.bytes = self.bytes.saturating_sub(removed.base.body.len());
        Some(removed)
    }
}

/// Ascending positions of the entries `predicate` selects.
///
/// A caller's predicate, or its scope's `Eq`, may panic, and the ring outlives
/// a poisoned lock. Deciding before removing leaves the entries, their order
/// and the byte count as they were when it does.
fn positions<T>(entries: &VecDeque<T>, mut predicate: impl FnMut(&T) -> bool) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(at, entry)| predicate(entry).then_some(at))
        .collect()
}

/// Remove the entries at the ascending positions `doomed`, reporting each one.
fn remove_positions<T>(entries: &mut VecDeque<T>, doomed: Vec<usize>, mut removed: impl FnMut(&T)) {
    if doomed.is_empty() {
        return;
    }
    let mut doomed = doomed.into_iter().peekable();
    let mut at = 0;
    entries.retain(|entry| {
        let remove = doomed.next_if_eq(&at).is_some();
        at += 1;
        if remove {
            removed(entry);
        }
        !remove
    });
}

/// Bounded, scope-partitioned dictionary history keyed by an application scope `S`.
pub struct ScopedRing<S> {
    config: RingConfig,
    history: Mutex<History<S>>,
}

impl<S> Default for ScopedRing<S> {
    fn default() -> Self {
        Self::new(RingConfig::default()).expect("default ring config is valid")
    }
}

impl<S> ScopedRing<S> {
    pub fn new(config: RingConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            config,
            history: Mutex::new(History::default()),
        })
    }

    pub fn config(&self) -> &RingConfig {
        &self.config
    }

    fn lock(&self) -> MutexGuard<'_, History<S>> {
        self.history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Drop expired confirmed bases (and stale observations), returning how
    /// many confirmed bases were evicted.
    pub fn prune_expired(&self) -> usize {
        self.prune_expired_at(Instant::now())
    }

    /// Deterministic variant of [`Self::prune_expired`] evaluated at `now`.
    pub fn prune_expired_at(&self, now: Instant) -> usize {
        self.lock().prune_at(now, self.config.ttl)
    }

    /// Drop `hash` from every scope.
    pub fn forget_hash(&self, hash: &Hash) {
        self.lock()
            .remove_confirmed(|entry| &entry.base.hash == hash);
    }

    /// Drop every confirmed base (and recent observation) whose scope matches `predicate`.
    pub fn forget_scopes_where(&self, mut predicate: impl FnMut(&S) -> bool) {
        let mut history = self.lock();
        let confirmed = positions(&history.confirmed, |entry| predicate(&entry.scope));
        #[cfg(any(feature = "forwarder", test))]
        let recent = positions(&history.recent, |entry| predicate(&entry.scope));
        history.remove_confirmed_at(confirmed);
        #[cfg(any(feature = "forwarder", test))]
        remove_positions(&mut history.recent, recent, |_| {});
    }

    pub fn clear(&self) {
        *self.lock() = History::default();
    }

    pub fn len(&self) -> usize {
        self.lock().confirmed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total bytes across all currently retained confirmed bases.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }
}

impl<S: Clone + Eq> ScopedRing<S> {
    /// Pick the highest-scoring confirmed base in `scope`, or `None` when none
    /// qualifies. Looking up a base does not seed the history.
    pub fn pick(&self, body: &[u8], scope: &S) -> Option<Base> {
        self.pick_at(body, scope, Instant::now())
    }

    /// Every eligible confirmed base in `scope`, ordered by shared bytes
    /// descending and most recently confirmed first on ties.
    pub fn ranked(&self, body: &[u8], scope: &S) -> Vec<Candidate> {
        self.ranked_at(body, scope, Instant::now())
    }

    /// Deterministic variant of [`Self::ranked`] evaluated at `now`.
    pub fn ranked_at(&self, body: &[u8], scope: &S, now: Instant) -> Vec<Candidate> {
        let mut scored = self.scored(body, scope, now);
        scored.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
        scored
            .into_iter()
            .map(|(shared_bytes, _, base)| Candidate { base, shared_bytes })
            .collect()
    }

    fn pick_at(&self, body: &[u8], scope: &S, now: Instant) -> Option<Base> {
        best(self.scored(body, scope, now))
    }

    /// How a body of `body_len` bytes is matched: `None` when no base can
    /// serve it, otherwise whether block fingerprints score the candidates
    /// rather than the common prefix.
    fn matching_for(&self, body_len: usize) -> Option<bool> {
        let by_fingerprint =
            self.config.matching == MatchStrategy::Hybrid && body_len >= LARGE_BODY_BYTES;
        let fits = body_len <= self.config.max_window_bytes
            && (!by_fingerprint
                || fits_hybrid_window(
                    body_len,
                    self.config.max_base_bytes,
                    self.config.max_window_bytes,
                ));
        fits.then_some(by_fingerprint)
    }

    /// Every base in `scope` that can serve `body`, scored. The body is
    /// fingerprinted only when there is a base to compare it with.
    fn scored(&self, body: &[u8], scope: &S, now: Instant) -> Vec<Scored> {
        let Some(by_fingerprint) = self.matching_for(body.len()) else {
            return Vec::new();
        };
        let candidates = self.snapshot_scope(body.len(), scope, now);
        if candidates.is_empty() {
            return Vec::new();
        }
        let fingerprint = by_fingerprint.then(|| Fingerprint::new(body));
        score(candidates, body, fingerprint.as_ref())
    }

    fn snapshot_scope(
        &self,
        body_len: usize,
        scope: &S,
        now: Instant,
    ) -> Vec<(Base, Option<Arc<Fingerprint>>)> {
        let mut history = self.lock();
        if self.config.ttl.is_some() {
            history.prune_at(now, self.config.ttl);
        }
        history
            .confirmed
            .iter()
            .filter(|entry| {
                &entry.scope == scope
                    && entry.base.body.len().saturating_add(body_len)
                        <= self.config.max_window_bytes
            })
            .map(|entry| (entry.base.clone(), entry.fingerprint.clone()))
            .collect()
    }

    /// Retain a confirmed base in `scope`.
    pub fn confirm(&self, hash: Hash, body: Bytes, scope: S) {
        self.confirm_replacing(hash, body, scope, None);
    }

    /// Retain a confirmed base in `scope`, optionally replacing `superseded`
    /// (for example, an ancestor turn that this confirmed turn strictly extends)
    /// so an active conversation keeps one slot instead of crowding out siblings.
    pub fn confirm_replacing(&self, hash: Hash, body: Bytes, scope: S, superseded: Option<&Hash>) {
        let len = body.len();
        if self.config.max_bytes == 0
            || len < self.config.min_base_bytes
            || len > self.config.max_base_bytes
            || len > self.config.max_bytes
        {
            return;
        }
        let fingerprint = match self.config.matching {
            MatchStrategy::Hybrid => Fingerprint::for_matching(&body),
            MatchStrategy::Prefix => None,
        };
        self.insert_confirmed(hash, body, fingerprint, scope, superseded);
    }

    fn insert_confirmed(
        &self,
        hash: Hash,
        body: Bytes,
        fingerprint: Option<Arc<Fingerprint>>,
        scope: S,
        superseded: Option<&Hash>,
    ) {
        let len = body.len();
        if self.config.max_bytes == 0
            || len < self.config.min_base_bytes
            || len > self.config.max_base_bytes
            || len > self.config.max_bytes
        {
            return;
        }
        let mut history = self.lock();
        let now = Instant::now();
        if self.config.ttl.is_some() {
            history.prune_at(now, self.config.ttl);
        }
        if let Some(parent) = superseded.filter(|parent| **parent != hash) {
            history.remove_confirmed(|entry| entry.scope == scope && &entry.base.hash == parent);
        }
        history.remove_confirmed(|entry| entry.scope == scope && entry.base.hash == hash);
        history.bytes += len;
        history.confirmed.push_back(Confirmed {
            scope: scope.clone(),
            base: Base { hash, body },
            fingerprint,
            confirmed_at: now,
        });
        if let Some(limit) = self.config.max_entries_per_scope {
            while history
                .confirmed
                .iter()
                .filter(|entry| entry.scope == scope)
                .count()
                > limit
            {
                let Some(pos) = history
                    .confirmed
                    .iter()
                    .position(|entry| entry.scope == scope)
                else {
                    break;
                };
                history.remove_at(pos);
            }
        }
        while self
            .config
            .max_entries
            .is_some_and(|limit| history.confirmed.len() > limit)
            || history.bytes > self.config.max_bytes
        {
            if history.pop_oldest().is_none() {
                break;
            }
        }
    }

    /// Drop one `(scope, hash)` entry.
    pub fn forget(&self, hash: &Hash, scope: &S) {
        self.lock()
            .remove_confirmed(|entry| &entry.scope == scope && &entry.base.hash == hash);
    }

    /// Drop every confirmed base (and recent observation) for `scope`.
    pub fn forget_scope(&self, scope: &S) {
        self.forget_scopes_where(|existing| existing == scope);
    }

    /// Select a base for `body` and decide whether to ask for `body` itself
    /// to be stored. Candidates are copied out under the lock and scored
    /// without it: scoring reads whole bodies, and every request on the route
    /// shares this lock.
    #[cfg(any(feature = "forwarder", test))]
    pub(crate) fn prepare(
        &self,
        body: &[u8],
        scope: &S,
        policy: PreparePolicy,
    ) -> (Option<Base>, Option<StoreRequest>) {
        let Some(by_fingerprint) = self.matching_for(body.len()) else {
            return (None, None);
        };
        // A body below the large threshold is still fingerprinted when it is
        // big enough to serve a large one later, and that travels with the
        // store request.
        let fingerprint = match self.config.matching {
            MatchStrategy::Hybrid => Fingerprint::for_matching(body),
            MatchStrategy::Prefix => None,
        };
        let large = fingerprint.as_ref().filter(|_| by_fingerprint);
        let candidates = self.snapshot_scope(body.len(), scope, Instant::now());
        let base = best(score(candidates, body, large.map(Arc::as_ref)));
        let store = self.config.max_bytes > 0
            && body.len() >= self.config.min_base_bytes
            && body.len() <= self.config.max_base_bytes
            && body.len() <= self.config.max_bytes
            && large.is_none_or(|current| {
                base.is_some() || policy.seed_large_first_turn || self.observe(scope, current)
            });
        (
            base,
            store.then(|| StoreRequest {
                hash: sha256(body),
                fingerprint,
            }),
        )
    }

    #[cfg(any(feature = "forwarder", test))]
    fn observe(&self, scope: &S, current: &Arc<Fingerprint>) -> bool {
        let previous: Vec<_> = {
            let mut history = self.lock();
            let now = Instant::now();
            history
                .recent
                .retain(|entry| now.saturating_duration_since(entry.at) < FINGERPRINT_TTL);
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

    #[cfg(any(feature = "forwarder", test))]
    pub(crate) fn confirm_store(&self, store: StoreRequest, body: Bytes, scope: S) {
        self.insert_confirmed(store.hash, body, store.fingerprint, scope, None);
    }
}

/// Shared bytes, confirmation order, and the base they describe.
type Scored = (usize, usize, Base);

/// Score each candidate against `body`: by block overlap with `fingerprint`
/// when there is one, which drops candidates that share too little or were
/// never fingerprinted, and otherwise by common prefix.
fn score(
    candidates: Vec<(Base, Option<Arc<Fingerprint>>)>,
    body: &[u8],
    fingerprint: Option<&Fingerprint>,
) -> Vec<Scored> {
    candidates
        .into_iter()
        .enumerate()
        .filter_map(|(order, (base, confirmed))| {
            let shared = match fingerprint {
                Some(current) => current.reuse_score(confirmed.as_deref()?)?,
                None => common_prefix_len(&base.body, body),
            };
            Some((shared, order, base))
        })
        .collect()
}

/// The base sharing the most bytes, the most recently confirmed on a tie.
fn best(scored: Vec<Scored>) -> Option<Base> {
    scored
        .into_iter()
        .max_by_key(|(shared, order, _)| (*shared, *order))
        .map(|(_, _, base)| base)
}

/// Bounded, credential-scoped history for a single route.
#[derive(Default)]
pub struct Ring(ScopedRing<DictionaryScope>);

impl Ring {
    pub fn new(config: RingConfig) -> Result<Self, String> {
        Ok(Self(ScopedRing::new(config)?))
    }

    pub fn config(&self) -> &RingConfig {
        self.0.config()
    }

    /// Pick a confirmed base by shared prefix for small bodies, or by shared
    /// block coverage for large ones. Looking up a base does not seed the history.
    pub fn pick(&self, body: &[u8]) -> Option<Base> {
        self.pick_scoped(body, &DictionaryScope::default())
    }

    pub fn pick_scoped(&self, body: &[u8], scope: &DictionaryScope) -> Option<Base> {
        self.0.pick(body, scope)
    }

    /// Rank confirmed bases in the default scope by shared bytes descending.
    pub fn ranked(&self, body: &[u8]) -> Vec<Candidate> {
        self.ranked_scoped(body, &DictionaryScope::default())
    }

    /// Rank confirmed bases in `scope` by shared bytes descending, breaking ties
    /// in favor of the most recently confirmed base.
    pub fn ranked_scoped(&self, body: &[u8], scope: &DictionaryScope) -> Vec<Candidate> {
        self.0.ranked(body, scope)
    }

    #[cfg(any(feature = "forwarder", test))]
    pub(crate) fn prepare(
        &self,
        body: &[u8],
        scope: &DictionaryScope,
        policy: PreparePolicy,
    ) -> (Option<Base>, Option<StoreRequest>) {
        self.0.prepare(body, scope, policy)
    }

    pub fn confirm(&self, hash: Hash, body: Bytes) {
        self.confirm_scoped(hash, body, DictionaryScope::default());
    }

    pub fn confirm_scoped(&self, hash: Hash, body: Bytes, scope: DictionaryScope) {
        self.0.confirm(hash, body, scope);
    }

    pub fn confirm_replacing(
        &self,
        hash: Hash,
        body: Bytes,
        scope: DictionaryScope,
        superseded: Option<&Hash>,
    ) {
        self.0.confirm_replacing(hash, body, scope, superseded);
    }

    #[cfg(any(feature = "forwarder", test))]
    pub(crate) fn confirm_store(&self, store: StoreRequest, body: Bytes, scope: DictionaryScope) {
        self.0.confirm_store(store, body, scope);
    }

    pub fn forget(&self, hash: &Hash) {
        self.0.forget_hash(hash);
    }

    pub fn forget_scoped(&self, hash: &Hash, scope: &DictionaryScope) {
        self.0.forget(hash, scope);
    }

    pub fn forget_scope(&self, scope: &DictionaryScope) {
        self.0.forget_scope(scope);
    }

    pub fn prune_expired(&self) -> usize {
        self.0.prune_expired()
    }

    pub fn prune_expired_at(&self, now: Instant) -> usize {
        self.0.prune_expired_at(now)
    }

    pub fn clear(&self) {
        self.0.clear();
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.0.bytes()
    }
}

/// Length of the common prefix shared by `a` and `b`.
pub fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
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
    compress_with_hash(body, &base.body, &base.hash, level)
}

/// `body` as a `dcz` stream against a raw `base` slice and its precomputed
/// SHA-256 `base_hash`, without requiring a `Bytes` wrapper.
pub fn compress_with_hash(
    body: &[u8],
    base: &[u8],
    base_hash: &Hash,
    level: i32,
) -> std::io::Result<Vec<u8>> {
    let frame = frame(body, base, level, prefix_strategy(level))?;
    let mut out = Vec::with_capacity(DCZ_HEADER_BYTES + frame.len());
    out.extend_from_slice(&DCZ_MAGIC);
    out.extend_from_slice(base_hash);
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

/// Why a zstd or `dcz` frame could not be decoded.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecompressError {
    InvalidDczHeader,
    InvalidFrame,
    MissingChecksum,
    InvalidWindowLimit,
    InvalidDictionary,
    InvalidStream,
    TrailingData,
    Truncated,
    TooLarge,
}

impl fmt::Display for DecompressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidDczHeader => "invalid dcz header",
            Self::InvalidFrame => "invalid zstd frame",
            Self::MissingChecksum => "dcz requires a content checksum",
            Self::InvalidWindowLimit => "invalid zstd window limit",
            Self::InvalidDictionary => "invalid dictionary",
            Self::InvalidStream => "invalid zstd stream",
            Self::TrailingData => "trailing zstd data",
            Self::Truncated => "truncated zstd stream",
            Self::TooLarge => "decoded body exceeds configured limit",
        })
    }
}

impl std::error::Error for DecompressError {}

/// Restore a `dcz` wire body against `base`, enforcing a content checksum,
/// `max_window_bytes` (a power of two in `1024..=MAX_WINDOW_BYTES`), and
/// `max_body_bytes`.
///
/// The hash the header names is not compared with `base`: hashing a base on
/// every request would cost more than the decode. Look the base up by the hash
/// [`parse_header`] returns. A base other than the one the sender used fails
/// the frame's checksum and is reported as [`DecompressError::InvalidStream`].
pub fn decompress(
    wire: &[u8],
    base: &[u8],
    max_body_bytes: usize,
    max_window_bytes: usize,
) -> Result<Vec<u8>, DecompressError> {
    let (_, payload) = parse_header(wire).ok_or(DecompressError::InvalidDczHeader)?;
    decompress_zstd(payload, Some(base), max_body_bytes, max_window_bytes)
}

/// Restore one zstd frame, optionally against a raw-content prefix `base`.
/// When `base` is `Some`, the frame must carry a content checksum so a wrong
/// dictionary cannot silently decode into corrupt bytes.
pub fn decompress_zstd(
    raw: &[u8],
    base: Option<&[u8]>,
    max_body_bytes: usize,
    max_window_bytes: usize,
) -> Result<Vec<u8>, DecompressError> {
    use zstd::zstd_safe::{DCtx, DParameter, InBuffer, OutBuffer};
    if !max_window_bytes.is_power_of_two() || !(1024..=MAX_WINDOW_BYTES).contains(&max_window_bytes)
    {
        return Err(DecompressError::InvalidWindowLimit);
    }
    if raw.len() < 5 || raw[..4] != [0x28, 0xb5, 0x2f, 0xfd] {
        return Err(DecompressError::InvalidFrame);
    }
    if base.is_some() && raw[4] & 4 == 0 {
        return Err(DecompressError::MissingChecksum);
    }
    let mut decoder = DCtx::create();
    decoder
        .set_parameter(DParameter::WindowLogMax(max_window_bytes.ilog2()))
        .map_err(|_| DecompressError::InvalidWindowLimit)?;
    if let Some(base) = base {
        decoder
            .ref_prefix(base)
            .map_err(|_| DecompressError::InvalidDictionary)?;
    }
    let mut input = InBuffer::around(raw);
    let mut out = Vec::new();
    let mut scratch = [0; 65536];
    loop {
        let before = input.pos();
        let mut output = OutBuffer::around(&mut scratch);
        let remaining = decoder
            .decompress_stream(&mut output, &mut input)
            .map_err(|_| DecompressError::InvalidStream)?;
        let written = output.pos();
        if written > max_body_bytes.saturating_sub(out.len()) {
            return Err(DecompressError::TooLarge);
        }
        out.extend_from_slice(&scratch[..written]);
        if remaining == 0 {
            if input.pos() != raw.len() {
                return Err(DecompressError::TrailingData);
            }
            out.shrink_to_fit();
            return Ok(out);
        }
        if input.pos() == before && written == 0 {
            return Err(DecompressError::Truncated);
        }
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

    #[test]
    fn parse_hex_round_trips_and_rejects_malformed_digests() {
        let hash = sha256(b"body");
        let lower = hex(&hash);
        assert_eq!(parse_hex(&lower), Some(hash));
        assert_eq!(parse_hex(&lower.to_ascii_uppercase()), Some(hash));
        assert_eq!(parse_hex("not-a-digest"), None);
        assert_eq!(parse_hex(&lower[..62]), None);
        assert_eq!(parse_hex(&format!("{lower}00")), None);
        assert_eq!(parse_hex(&format!(" {lower}")), None);
        assert_eq!(parse_hex(&format!("{}g", &lower[..63])), None);
    }

    #[test]
    fn parse_header_and_decompress_enforce_dcz_contract() {
        let base_bytes = b"shared conversation prefix for round-trip verification";
        let body_bytes = b"shared conversation prefix for round-trip verification + new turn";
        let base_hash = sha256(base_bytes);
        let wire = compress_with_hash(body_bytes, base_bytes, &base_hash, 3).unwrap();

        let (parsed_hash, payload) = parse_header(&wire).expect("valid header");
        assert_eq!(parsed_hash, base_hash);
        assert_eq!(payload, &wire[DCZ_HEADER_BYTES..]);

        assert_eq!(
            decompress(&wire, base_bytes, body_bytes.len(), MAX_WINDOW_BYTES).unwrap(),
            body_bytes
        );
        assert_eq!(
            decompress(&wire, base_bytes, body_bytes.len() - 1, MAX_WINDOW_BYTES),
            Err(DecompressError::TooLarge)
        );
        assert_eq!(
            decompress(&wire, b"wrong base", body_bytes.len(), MAX_WINDOW_BYTES),
            Err(DecompressError::InvalidStream)
        );
        assert_eq!(
            decompress(&wire, base_bytes, body_bytes.len(), 0),
            Err(DecompressError::InvalidWindowLimit)
        );
        assert_eq!(
            decompress(&wire[..39], base_bytes, body_bytes.len(), MAX_WINDOW_BYTES),
            Err(DecompressError::InvalidDczHeader)
        );

        let mut trailing = wire.clone();
        trailing.push(0);
        assert_eq!(
            decompress(
                &trailing,
                base_bytes,
                body_bytes.len() + 16,
                MAX_WINDOW_BYTES
            ),
            Err(DecompressError::TrailingData)
        );
        assert_eq!(
            decompress(
                &wire[..wire.len() - 1],
                base_bytes,
                body_bytes.len(),
                MAX_WINDOW_BYTES
            ),
            Err(DecompressError::Truncated)
        );

        // A frame built without a content checksum must be refused for dcz.
        let mut no_checksum = DCZ_MAGIC.to_vec();
        no_checksum.extend_from_slice(&base_hash);
        no_checksum.extend_from_slice(&zstd::bulk::compress(body_bytes, 3).unwrap());
        assert_eq!(
            decompress(&no_checksum, base_bytes, body_bytes.len(), MAX_WINDOW_BYTES),
            Err(DecompressError::MissingChecksum)
        );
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

        assert_eq!(
            decompress(&wire, &previous, body.len(), MAX_WINDOW_BYTES).unwrap(),
            body
        );
        assert!(decompress(&wire, &noise(3 << 20, 2), body.len(), MAX_WINDOW_BYTES).is_err());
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
        assert_eq!(ring.bytes(), RING_ENTRIES * 16);
        ring.confirm(sha256(b"huge"), Bytes::from(vec![0; MAX_BASE_BYTES + 1]));
        assert_eq!(ring.len(), RING_ENTRIES);
        ring.clear();
        assert!(ring.is_empty());
        assert_eq!(ring.bytes(), 0);
    }

    #[test]
    fn common_prefix_counts_bytes_across_strides() {
        let a = vec![7u8; 10_000];
        let mut b = a.clone();
        assert_eq!(common_prefix_len(&a, &b), 10_000);
        b[9_000] = 0;
        assert_eq!(common_prefix_len(&a, &b), 9_000);
        assert_eq!(common_prefix_len(&a, &a[..5_000]), 5_000);
        assert_eq!(common_prefix_len(b"", &a), 0);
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
        let (_, store) = ring.prepare(&image, &scope, PreparePolicy::default());
        let expected = sha256(&image);
        ring.confirm_store(store.unwrap(), image.clone(), scope.clone());
        let mut body = noise(LARGE_BODY_BYTES / 2, 2);
        body.extend_from_slice(&image);
        let (base, store) = ring.prepare(&body, &scope, PreparePolicy::default());
        assert_eq!(base.unwrap().hash, expected);
        assert!(store.is_some());
    }

    #[test]
    fn recent_fingerprints_expire_and_are_bounded_even_across_scopes() {
        let ring = Ring::default();
        let alice = DictionaryScope::new(b"alice");
        let bob = DictionaryScope::new(b"bob");
        let fingerprint = Arc::new(Fingerprint::new(b"first upload"));
        assert!(!ring.0.observe(&alice, &fingerprint));
        ring.0.lock().recent[0].at -= FINGERPRINT_TTL;
        assert!(!ring.0.observe(&alice, &fingerprint));
        for _ in 0..RECENT_FINGERPRINTS {
            ring.0.observe(&bob, &fingerprint);
        }
        assert!(!ring.0.observe(&alice, &fingerprint));
        assert!(ring.0.observe(&alice, &fingerprint));
        ring.clear();
        assert!(!ring.0.observe(&alice, &fingerprint));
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

    #[test]
    fn ring_config_validates_bounds() {
        assert!(RingConfig::default().validate().is_ok());
        assert!(
            RingConfig {
                max_entries: Some(0),
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                max_entries_per_scope: Some(0),
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                min_base_bytes: 20,
                max_base_bytes: 10,
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                max_base_bytes: MAX_BASE_BYTES + 1,
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                max_window_bytes: 0,
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                max_window_bytes: MAX_WINDOW_BYTES + 1,
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            RingConfig {
                ttl: Some(Duration::ZERO),
                ..RingConfig::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn scoped_ring_supports_per_scope_limits_parent_replacement_and_predicate_eviction() {
        #[derive(Clone, PartialEq, Eq)]
        struct Scope {
            upstream: &'static str,
            caller: u32,
        }

        let ring = ScopedRing::<Scope>::new(RingConfig {
            max_entries: None,
            max_entries_per_scope: Some(2),
            max_bytes: 512,
            min_base_bytes: 16,
            max_base_bytes: 256,
            max_window_bytes: MAX_WINDOW_BYTES,
            ttl: Some(Duration::from_secs(600)),
            matching: MatchStrategy::Prefix,
        })
        .unwrap();

        let pod_a_alice = Scope {
            upstream: "pod-a",
            caller: 1,
        };
        let pod_a_bob = Scope {
            upstream: "pod-a",
            caller: 2,
        };
        let pod_b_alice = Scope {
            upstream: "pod-b",
            caller: 1,
        };

        // Below min_base_bytes is ignored.
        ring.confirm(
            sha256(b"short"),
            Bytes::from_static(b"short"),
            pod_a_alice.clone(),
        );
        assert!(ring.is_empty());

        let turn1 = Bytes::from_static(b"scaffold-aaaaaaaa-turn-1");
        let sibling = Bytes::from_static(b"scaffold-bbbbbbbb-turn-1");
        let turn2 = Bytes::from_static(b"scaffold-aaaaaaaa-turn-1-plus-turn-2");
        let h1 = sha256(&turn1);
        let h_sib = sha256(&sibling);
        let h2 = sha256(&turn2);

        ring.confirm(h1, turn1.clone(), pod_a_alice.clone());
        ring.confirm(h_sib, sibling.clone(), pod_a_alice.clone());
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.bytes(), turn1.len() + sibling.len());

        // Replacing turn1 keeps sibling intact and stays within per-scope cap 2.
        ring.confirm_replacing(h2, turn2.clone(), pod_a_alice.clone(), Some(&h1));
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.bytes(), turn2.len() + sibling.len());

        let ranked = ring.ranked(b"scaffold-aaaaaaaa-turn-1-plus-turn-2-next", &pod_a_alice);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].base.hash, h2);
        assert_eq!(ranked[0].shared_bytes, turn2.len());
        assert_eq!(ranked[1].base.hash, h_sib);
        assert_eq!(ranked[1].shared_bytes, b"scaffold-".len());

        // Equal-prefix tie breaks in favor of the most recently confirmed base.
        let tie_probe = b"scaffold-";
        let tie_ranked = ring.ranked(tie_probe, &pod_a_alice);
        assert_eq!(tie_ranked[0].base.hash, h2);
        assert_eq!(tie_ranked[1].base.hash, h_sib);

        // Other scopes stay isolated and predicate eviction drops only one upstream.
        let bob_body = Bytes::from_static(b"bob-session-payload-bytes");
        let pod_b_body = Bytes::from_static(b"pod-b-alice-payload-bytes");
        ring.confirm(sha256(&bob_body), bob_body.clone(), pod_a_bob.clone());
        ring.confirm(sha256(&pod_b_body), pod_b_body.clone(), pod_b_alice.clone());
        assert_eq!(ring.len(), 4);

        ring.forget_scopes_where(|s| s.upstream == "pod-a");
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.bytes(), pod_b_body.len());
        assert!(ring.ranked(&turn2, &pod_a_alice).is_empty());
        assert!(ring.ranked(&bob_body, &pod_a_bob).is_empty());
        assert_eq!(ring.ranked(&pod_b_body, &pod_b_alice).len(), 1);

        // TTL expiry releases idle entries deterministically via prune_expired_at.
        let future = Instant::now() + Duration::from_secs(600);
        assert_eq!(ring.prune_expired_at(future), 1);
        assert!(ring.is_empty());
        assert_eq!(ring.bytes(), 0);
    }

    /// The ring recovers a poisoned lock, so a predicate that panics halfway
    /// through must not leave bytes subtracted for entries that are still there.
    #[test]
    fn a_panicking_predicate_leaves_the_ring_and_its_byte_count_intact() {
        let ring = ScopedRing::<u8>::default();
        let bodies: Vec<Bytes> = (0..4u8).map(|n| Bytes::from(vec![n; 16])).collect();
        for (scope, body) in (0..4u8).zip(&bodies) {
            ring.confirm(sha256(body), body.clone(), scope);
        }

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ring.forget_scopes_where(|scope| {
                assert!(*scope < 2, "predicate failure under test");
                true
            });
        }));
        assert!(panicked.is_err());

        assert_eq!(ring.len(), 4);
        assert_eq!(ring.bytes(), 4 * 16);
        // Order survives too: expiry and eviction both take the oldest first.
        let scopes: Vec<u8> = ring.lock().confirmed.iter().map(|e| e.scope).collect();
        assert_eq!(scopes, [0, 1, 2, 3]);
        ring.forget_scopes_where(|scope| *scope < 2);
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.bytes(), 2 * 16);
    }

    #[test]
    fn prefix_strategy_skips_fingerprinting_and_enforces_byte_budget() {
        let ring = Ring::new(RingConfig {
            max_entries: None,
            max_entries_per_scope: None,
            max_bytes: 5 << 20,
            min_base_bytes: 1,
            max_base_bytes: MAX_BASE_BYTES,
            max_window_bytes: MAX_WINDOW_BYTES,
            ttl: None,
            matching: MatchStrategy::Prefix,
        })
        .unwrap();

        let scope = DictionaryScope::new(b"tenant");
        let large = Bytes::from(vec![b'a'; LARGE_BODY_BYTES]);
        let h_large = sha256(&large);
        ring.confirm_scoped(h_large, large.clone(), scope.clone());
        assert!(
            ring.0.lock().confirmed[0].fingerprint.is_none(),
            "Prefix mode must not spend CPU computing FastCDC fingerprints on confirm"
        );
        let mut next = vec![b'a'; LARGE_BODY_BYTES];
        next.extend_from_slice(b"tail");
        let ranked = ring.ranked_scoped(&next, &scope);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].base.hash, h_large);
        assert_eq!(ranked[0].shared_bytes, LARGE_BODY_BYTES);

        // Two more 2 MiB bodies exceed the 5 MiB budget and evict the oldest.
        let second = Bytes::from(vec![b'b'; LARGE_BODY_BYTES]);
        let third = Bytes::from(vec![b'c'; LARGE_BODY_BYTES]);
        ring.confirm_scoped(sha256(&second), second, scope.clone());
        ring.confirm_scoped(sha256(&third), third, scope.clone());
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.bytes(), 2 * LARGE_BODY_BYTES);

        // A single body larger than max_bytes must not wipe existing entries.
        let oversized = Bytes::from(vec![b'd'; 6 << 20]);
        ring.confirm_scoped(sha256(&oversized), oversized, scope.clone());
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.bytes(), 2 * LARGE_BODY_BYTES);
    }

    #[test]
    fn a_large_body_is_stored_on_first_sight_only_when_the_policy_asks() {
        let scope = DictionaryScope::new(b"tenant");
        let first = vec![b'a'; LARGE_BODY_BYTES + 1024];
        let mut second = first.clone();
        second.extend_from_slice(b"-next");
        let ring = || {
            ScopedRing::<DictionaryScope>::new(RingConfig {
                max_bytes: 16 << 20,
                ..RingConfig::default()
            })
            .unwrap()
        };

        let waiting = ring();
        let (_, store) = waiting.prepare(&first, &scope, PreparePolicy::default());
        assert!(store.is_none());
        let (_, store) = waiting.prepare(&second, &scope, PreparePolicy::default());
        assert!(store.is_some());

        let seeding = ring();
        let policy = PreparePolicy {
            seed_large_first_turn: true,
        };
        let (base, store) = seeding.prepare(&first, &scope, policy);
        assert!(base.is_none());
        seeding.confirm_store(store.unwrap(), Bytes::from(first.clone()), scope.clone());
        let (base, _) = seeding.prepare(&second, &scope, policy);
        assert_eq!(base.unwrap().hash, sha256(&first));
    }
}
