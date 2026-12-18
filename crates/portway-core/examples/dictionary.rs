//! The `dcz` codec and dictionary ring on their own, for an application with
//! its own HTTP transport. Builds with `--no-default-features`.
use bytes::Bytes;
use portway_core::dict::{self, MatchStrategy, RingConfig, ScopedRing};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The scope is whatever keeps one caller's bodies from another's.
    let ring = ScopedRing::<(&str, u64)>::new(RingConfig {
        max_entries: None,
        max_entries_per_scope: Some(32),
        max_bytes: 64 << 20,
        min_base_bytes: 16,
        ttl: Some(Duration::from_secs(600)),
        matching: MatchStrategy::Prefix,
        ..RingConfig::default()
    })?;
    let first = Bytes::from_static(b"{\"messages\":[{\"role\":\"user\",\"content\":\"hello\"}]}");
    let hash = dict::sha256(&first);
    // Confirm a body once the other end has acknowledged storing it.
    ring.confirm(hash, first.clone(), ("upstream-a", 1));

    let next = b"{\"messages\":[{\"role\":\"user\",\"content\":\"hello\"},{\"role\":\"user\",\"content\":\"next\"}]}";
    let best = &ring.ranked(next, &("upstream-a", 1))[0];
    let wire = dict::compress(next, &best.base, 3)?;

    // The other end finds its copy of the base by the hash the header names.
    let (named, _) = dict::parse_header(&wire).ok_or("not a dcz body")?;
    assert_eq!(named, hash);
    let restored = dict::decompress(&wire, &first, next.len(), dict::MAX_WINDOW_BYTES)?;
    assert_eq!(restored, next);
    Ok(())
}
