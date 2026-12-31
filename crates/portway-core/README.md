# portway-core

Embeddable compression-first HTTP forwarding and receiving. This is the library
behind [Portway](https://github.com/rath/portway), a proxy that sits between a
coding agent and the LLM API it talks to.

A sender compresses each request body against earlier ones: plain zstd first,
then Dictionary-Compressed Zstandard
([RFC 9842](https://www.rfc-editor.org/rfc/rfc9842.html#section-5)) once the
receiver has confirmed it stored a previous body. A receiver restores the exact
bytes before your application runs. **Both ends must take part**: a sender
pointed at a destination that does not advertise the
[protocol](https://github.com/rath/portway/blob/main/docs/protocol.md) forwards
the request unchanged and uncompressed. Compression saves bytes on the wire,
not tokens.

To run the proxy rather than embed it, install the
[`portway`](https://crates.io/crates/portway) command instead.

## Install

```sh
cargo add portway-core
```

The default features (`forwarder`, `receiver`) include both sides of the
protocol. To embed only the `dcz` codec and dictionary ring without `tokio`,
`hyper`, or `rustls`, disable default features; add `receiver` for inbound
request decoding without the HTTP client or TLS stack:

```toml
# DCZ framing, parsing, and ScopedRing/Ring only
portway-core = { version = "0.10", default-features = false }

# Inbound decoding without hyper or rustls
portway-core = { version = "0.10", default-features = false, features = ["receiver"] }
```

The examples below also use `bytes`, `http`, `http-body-util` and a Tokio
runtime of your own. Rust 1.97 or later, on macOS or Linux.

## Dictionary codec and ring

Applications with their own HTTP transport can use `portway_core::dict` directly
with `default-features = false`:

```rust
use bytes::Bytes;
use portway_core::dict::{self, MatchStrategy, RingConfig, ScopedRing};
use std::time::Duration;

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
ring.confirm(hash, first.clone(), ("upstream-a", 1));

let next = b"{\"messages\":[{\"role\":\"user\",\"content\":\"hello\"},{\"role\":\"user\",\"content\":\"next\"}]}";
let best = &ring.ranked(next, &("upstream-a", 1))[0];
let wire = dict::compress(next, &best.base, 3)?;

// The other end finds its copy of the base by the hash the header names.
let (named, _) = dict::parse_header(&wire).ok_or("not a dcz body")?;
assert_eq!(named, hash);
let restored = dict::decompress(&wire, &first, next.len(), dict::MAX_WINDOW_BYTES)?;
assert_eq!(restored, next);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`dict::decompress` does not compare the named hash with the base it is given;
a base other than the sender's fails the frame's checksum. The same code is a
buildable
[dictionary example](https://github.com/rath/portway/blob/main/crates/portway-core/examples/dictionary.rs),
which the checks run without the default features.

## Forward

```rust,no_run
use bytes::Bytes;
use http::Request;
use portway_core::{Forwarder, ForwarderConfig};

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let forwarder =
        Forwarder::from_url("api", "https://api.example.com", &ForwarderConfig::default())?;
    forwarder.negotiate().await;
    let response = forwarder
        .forward(
            Request::builder()
                .method("POST")
                .uri("/items")
                .body(Bytes::from_static(b"arbitrary request bytes"))?,
        )
        .await;
    // Consume or stream response.into_body(); dropping it cancels the upstream.
    drop(response);
    Ok(())
}
```

`Router` and `server::serve` route several destinations behind one listener;
see the buildable
[forwarding example](https://github.com/rath/portway/blob/main/crates/portway-core/examples/embedded.rs).

## Receive

`Receiver::decode` returns the restored request and an acknowledgement. Call
your own handler, then attach the acknowledgement to its response so the sender
learns which body it may use as a dictionary.

```rust,no_run
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::Full;
use portway_core::{Receiver, ReceiverConfig, dict::DictionaryScope};

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let receiver = Receiver::new(ReceiverConfig::default())?;
    let mut request = Request::builder()
        .method("POST")
        .uri("/items")
        .body(Full::new(Bytes::from_static(b"already authenticated request")))?;
    // Your authentication established this identity before decoding.
    request
        .extensions_mut()
        .insert(DictionaryScope::new(b"authenticated-user-id"));
    let (request, acknowledgement) = receiver.decode(request).await?.into_parts();
    // Invoke your own handler here. Its response body type is unconstrained.
    let application_response = Response::new(request.into_body());
    let response = acknowledgement.finish(application_response);
    assert_eq!(response.status(), 200);
    Ok(())
}
```

The same code is a buildable
[receiving example](https://github.com/rath/portway/blob/main/crates/portway-core/examples/receiving.rs).

## What the caller owns

The caller owns the Tokio runtime, configuration, authentication and listener.
The core has no CLI, SQLite or terminal UI dependencies and performs no
implicit recording. Inject `Telemetry` to observe an instance; counters and
dictionary state do not leak between instances. `DictionaryScope` partitions
dictionaries by application identity instead of the default
Authorization/Cookie fingerprint.

With the `forwarder` feature, set `ForwarderConfig::record_tcp_stats` to
`true` on the receiver's outbound router to observe Linux TCP retransmissions,
send busy time and time limited by the peer's receive window. The setting
defaults to `false`. Each `Event::Request` carries the final upload attempt's
counter deltas in `RequestRecord::tcp_stats`, or `None` when unmeasured.

Requests are buffered, with a configurable 256 MiB default limit; response
bodies stream. WebSockets, CONNECT, HTTP/2, inbound TLS and unbounded streaming
uploads are not supported. Dictionary storage is memory-only and bounded.

## Stability

Before 1.0, a minor version may contain breaking changes; each is listed in the
[changelog](https://github.com/rath/portway/blob/main/CHANGELOG.md). The crate
is released together with the `portway` command and shares its version.

## License

[MIT](https://github.com/rath/portway/blob/main/LICENSE)
