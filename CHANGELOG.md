# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, a minor
version may contain breaking changes.

## [Unreleased]

## [0.10.0] - 2026-12-31

### Breaking changes

- Recording upgrades SQLite to schema 10. Older recorders cannot start on
  the upgraded file. See [rollback preparation](docs/operations.md#recording-and-reports).
- `portway-core` adds `record_tcp_stats` to `ForwarderConfig` and `tcp_stats`
  to `RequestRecord`. Use `false` and `None` respectively in existing struct literals.
- `portway-core` adds `ring_max_entries`, `ring_max_entries_per_scope`,
  `ring_max_bytes`, `ring_ttl_seconds`, `seed_large_first_turn` and `pool`
  to `ForwarderConfig`. Use `None`, `false` and `PoolConfig::default()`
  respectively in existing struct literals.

### Added

- `[compression]` options `ring_max_entries`, `ring_max_entries_per_scope`,
  `ring_max_bytes`, `ring_ttl_seconds` and `seed_large_first_turn`
  size a sender's dictionary history for many concurrent sessions, and the
  top-level `[pool]` options `max_idle` and `idle_timeout_seconds` size its
  warm connection pools. Left unset, they change nothing. See
  [configuration](docs/configuration.md#compression).
- Linux receivers record TCP retransmissions, sender busy time and time
  limited by the peer's receive window for each measured upload. The
  [receiver report](docs/operations.md#receiver-tcp-uploads) groups totals by
  upstream. Request logs, SQLite and the web API expose individual samples.

## [0.9.0] - 2026-12-18

### Breaking changes

- `portway_core::relay::OutBody` is now `#[non_exhaustive]` so feature
  unification between `receiver`-only and `forwarder` builds cannot break
  downstream matches.

### Added

- Split `portway-core` into Cargo features (`default = ["forwarder", "receiver"]`).
  `default-features = false` exposes `portway_core::dict` without `tokio`,
  `hyper`, `rustls`, `flate2`, or `serde`; `features = ["receiver"]` adds
  inbound decoding without `hyper`, `rustls`, or `aws-lc-rs`.
- Add `dict::DCZ_HEADER_BYTES`, `dict::parse_hex`, `dict::parse_header`,
  `dict::compress_with_hash`, `dict::decompress`, `dict::decompress_zstd`,
  `dict::DecompressError` (`#[non_exhaustive]`), and `dict::common_prefix_len`.
  `dict::decompress` leaves matching the header's hash to the caller; a wrong
  base fails the frame's checksum.
- Add `dict::RingConfig`, `dict::MatchStrategy` (`Hybrid` and O(1)-confirm
  `Prefix`), `dict::Candidate`, and `dict::ScopedRing<S>` with configurable
  per-scope limits, global byte budgets, min/max base bounds, TTL expiry,
  parent replacement (`confirm_replacing`), multi-candidate ranking (`ranked`),
  scope/predicate eviction (`forget_scope`, `forget_scopes_where`), proactive
  expiry (`prune_expired`, `prune_expired_at`), and byte accounting (`bytes`).
  Mirror the new controls on `dict::Ring`. A predicate that panics leaves the
  ring's entries, order and byte count as they were.
- Add `examples/dictionary.rs` to `portway-core`: the README's codec and ring
  example, which the checks run with `--no-default-features`.
- Add `receiver::CAPABILITIES_PATH`, `Receiver::prune_expired`,
  `Receiver::prune_expired_at`, `Receiver::forget_scope`,
  `Receiver::clear_dictionaries`, `DecodeError::message`, and
  `DecodeError::is_dict_miss`.

### Changed

- Recover gracefully from poisoned dictionary mutexes in `dict` and `receiver`
  instead of panicking, and parse `X-Dict-Stored` in `Forwarder` without
  allocating a hex string.

## [0.8.0] - 2026-12-16

### Breaking changes

- `portway-core` adds `chunks` and `token_progress` to `StreamTiming`. Add
  `..StreamTiming::default()` to two-field literals and `..` to exhaustive
  patterns.
- Recording upgrades SQLite to schema 9. Earlier recorders cannot start on
  the upgraded file. See [rollback preparation](docs/operations.md#recording-and-reports).

### Added

- Add the Walnut TUI theme with ivory text and amber highlights. Press `T`
  to compare a sample transfer across all nine themes.

### Changed

- Retune the eight existing TUI themes for 24-bit color.
  The `terminal` theme falls back to ANSI when truecolor is unavailable.
- Distinguish event measurements by color and add space between groups
  when the terminal is wide enough.
- Match each token count to its cost by color in TUI usage and the cost
  breakdown. Highlight the total row and dim zero charges and missing prices.
- Hide the `written` token count by default in TUI usage. Press `w` to
  toggle it for the session. Cache write costs still count toward totals.
- Show event model names in bold and keep fallback upstream names dim.
  When the status column is hidden, highlight errors on the timestamp.
- Measure decode throughput from upstream token progress when available and
  show dim `~` estimates over the body chunk span otherwise, replacing the
  arbitrary 0.5s, 1s, 3s and 200ms time cutoffs.
- Compress dictionary (DCZ) requests with zstd's `lazy2` match finder at
  levels 9–19. The tree strategies those levels select indexed the whole
  previous body again for every request. At the default level 11, an 80 KB
  body took 3.5 ms to compress and now takes 0.3 ms. On source code and
  prose, frames stay within 2% of their previous size in total. At levels
  9–12, a body that exceeds 256 KiB together with its dictionary already
  used `lazy2` and is unchanged. Levels 13–19 used a tree strategy at every
  size and give up more ratio: at level 19, a 580 KB body now compresses in
  2 ms instead of 60 ms, and its 3 KB frame is about 9% larger.
- Poll for an upload's acknowledgement only once it can arrive. Portway
  skips the first three quarters of the shortest round trip seen on the
  connection, which removes about 70% of the polls on a 300 ms path. The
  recorded upload time is unchanged, except that one request reads long when
  a connection's round trip drops by more than a quarter.

### Fixed

- Start decode timing at the first output count even when the input count
  arrives later. If the count falls, estimate from final usage. Show the
  measured interval in the web tooltip and label positive intervals below
  one millisecond as `<1ms` in both dashboards.
- Widen the upstream table's byte columns for large totals so five-digit
  megabyte values keep their leading digit.

## [0.7.1] - 2026-12-12

### Added

- Publish `portway` and `portway-core` on crates.io. Install the command with
  `cargo install portway`, or embed the library with `cargo add portway-core`.
  Each package carries its own README and the license text; the `portway-core`
  README is also the crate's documentation, with examples compiled as
  doctests.

### Changed

- Update dependencies within their compatible ranges, replacing the yanked
  serde 1.0.229.

### Fixed

- Stamp the manifest version alone when building from a published package.
  `cargo install` unpacks under `~/.cargo/registry`, where an enclosing git
  repository, such as a home directory kept in git, could add its own hash
  and `dirty` flag to `portway --version`.

### Security

- Update serde_json to 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650 and
  RUSTSEC-2026-0659. Portway parses usage objects from upstream responses, so
  a hostile upstream could overflow the stack of a forwarder or receiver built
  with an earlier serde_json (RUSTSEC-2026-0650).

## [0.7.0] - 2026-12-12

**Reliability & Observability**

Portway now accounts for interrupted streams, failed uploads and retries more
accurately. Update both the forwarder and its viewers for consistent savings
figures when successful uploads and failed connections share a reporting window.

### Added

- Add `Receiver::reconfigured`, `Router::config` and `Flights::oldest` to
  `portway-core` for live reconfiguration, inspecting forwarding settings and
  reading a bounded list of active requests with its total count.
- Document GPT-6.3 Astra Standard and Fast rates, including long-context and
  cache-write pricing, in the example price tables.
- Explore the 40-turn benchmark on the project page in English, Korean,
  Japanese and Simplified Chinese. Each version includes a 21-second demo,
  full-size dashboard captures and separate local and receiver setup guides.
- Expose `unsent_body_bytes` on the core library's `Stats` and `StatsView`.
  Embedders constructing these structs explicitly should include the new
  field or use a default initializer.

### Changed

- Reload receiver decoding limits together with the routes. Changing a
  decoder limit starts a fresh dictionary store and counters. Route-only
  changes preserve the existing dictionaries.
- Limit web console flight snapshots to the visible rows while retaining
  the full request count.
- For users of the `portway` application crate, `control::cell` now takes
  an optional receiver and `control::current` returns `Routing`. Web event
  channels carry `TimedEvent`, `web::Header` obtains its coding from the
  router at snapshot time, and `board::Totals` includes `unsent_body_bytes`.

### Fixed

- Reject invalid upstream and remote console ports. Validate all local
  routes and generated client file sizes before applying setup changes.
- Require one affirmative decoder marker for a sender retry. Ignore late
  storage confirmations while dictionaries are disabled and count a timed-out
  fallback upload just once.
- Preserve representation metadata on HEAD and 304 responses, handle 205
  without a body, and filter connection-specific fields and stale validators
  when recoding responses.
- Finish request accounting when a stream ends or fails, including when a
  caller retains the body. Count interrupted streams during recorded replay.
- Exclude unsent bodies from compression savings, include retries in chart
  totals and use the same nearest-rank percentiles in dashboards and reports.
  Clear stale TUI costs when switching time windows.
- Show the last actual upload's compression in recorded dashboards. Bodiless
  requests and failed connections no longer replace the label.
- Keep web console history, usage and event pages in sync with the active
  query. Restore in-flight requests on reconnect, preserve recorded timestamps
  and refresh compression labels on reload.
- Require a separate keypress to confirm Stop, distinguish upstream names
  from built-in filters and keep notification errors from breaking the stream.

## [0.6.1] - 2026-12-08

### Added

- Show output decode throughput in the TUI and web console with the `decode`
  column, request details, and web search. Completed streaming responses need
  at least two output tokens and 500ms between their first and last upstream
  body chunks. Gemini streams also need 1s overall and 200ms outside their
  longest inter-chunk gap. Rates below 3s on those streams carry a `~`.
  Older records with no upstream chunk timing show the rate as unmeasured.

### Changed

- Align TUI request lines in columns under a header row. Each field has a
  fixed-width cell with right-aligned numbers, and a missing field leaves its
  cell blank. The header replaces the `ttfb`, `down`, `tok` and `tok/s` labels
  on every line. The `tokens` column moves to the end of the line and shows
  input and output counts, the cached share, and cache writes in separate
  cells. The event pane shows one request line fewer.
- Update locked builds to `http` 1.6.0, `rustls` 0.23.48, and `sha2` 0.11.3.

### Fixed

- Restore decode throughput for Codex Responses streams that omit
  `Content-Type` by recognizing SSE data fields in the decoded body.
- Update `pin-project-lite` to 0.2.19 in locked builds. This release fixes
  pinning checks in the macro and clears Cargo's warning about version 0.2.17.

## [0.6.0] - 2026-12-07

### Added

- Toggle background requests and non-inference `client_disconnect` logs in both
  the TUI and web console with `b` (and the web `+bg` button / `is:background`
  filter), with `+bg` shown in the TUI event filter status when active.

### Changed

- Select upload dictionaries by shared content for requests of 2 MiB or more.
  Independent large uploads use ordinary zstd and seed a receiver dictionary
  only when enough of the content recurs.
- Keep idle time visible at every supported terminal width in the TUI's
  in-flight dialog. Show the route when both columns fit.
- Generalize default event-list background filtering in `board` to hide
  successful 2xx non-turn requests carrying no model or token usage (such as
  Codex `chatgpt_base_url` analytics, quota, and plugin checks and Antigravity
  startup/ACL calls) as well as `INFO` `client_disconnect` logs on
  non-inference routes, while keeping inference routes, redirects, errors, cut
  responses, and all traffic/abort counters intact.
- Display model-less request lines with their upstream name in dim text instead
  of a bare `-` in the TUI and web event line (keeping `-` in the detail view
  and web table's separate `model` column).

## [0.5.0] - 2026-12-01

### Changed

- Share one idle HTTP/1.1 connection pool (and TLS client config) across routes
  in a `Router` that target the same `(scheme, host, port)` origin, so mounts
  and models pointing at the same receiver reuse warm connections instead of
  dialling separately. Add `Router::idle_conns()` so dashboard totals count
  distinct idle sockets once across shared pools.
- Document routing Codex `chatgpt_base_url` workspace checks through Portway
  over HTTPS for slow or restricted networks in [CLI setup](docs/cli-setup.md).
- Update hyper to 1.13.0, zstd to 0.14.5, clap to 4.6.10, toml to 1.2.3,
  toml_edit to 0.25.21, and the plugin security scanner to 1.2.821.

## [0.4.4] - 2026-11-29

### Added

- Support Antigravity CLI (`agy`) in `portway setup` and `portway doctor`
  (`--client agy` and `--client all`), including the `agy` mount in generated
  local configs and `CLOUD_CODE_URL` environment verification.
- Document Antigravity CLI (`agy`) single-hop and receiver setups in the
  [agy setup guide](docs/antigravity.md).

### Changed

- Hide successful Antigravity CLI (`agy`) startup checks from the web console's
  default event list to match the TUI (`is:catalog` reveals them), and treat
  `v1internal` and Gemini generation paths as known turn routes in both
  dashboards.

## [0.4.3] - 2026-11-24

### Added

- Press `v` in the TUI dashboard to show or hide the request body and socket
  throughput charts.

### Changed

- Hide successful Antigravity CLI startup checks from the TUI event list.
  They still count toward traffic totals and appear in the request log.
- Document reference API prices for the model IDs used by the Antigravity CLI.
  Include an estimate for Gemini 4 Hydrogen Sonar.
- Update rusqlite to 0.43.0, clap to 4.6.9, bytes to 1.12.2, and regex to 1.13.2.
- Update the plugin security scanner to 1.2.818.

### Fixed

- Give the web console base-path test its own port so it can run alongside an
  active forwarder.

## [0.4.2] - 2026-11-22

### Added

- Recognize Gemini and Vertex model names in request paths and record Gemini
  usage metadata, including cached input, tool-use input, and thought tokens.
- Isolate dictionary and origin-compression state by `x-goog-api-key` so
  callers using different Gemini credentials do not share those contexts.
- Serve the receiver's health endpoint at `/__portway/health`.

### Changed

- Bound DNS and TLS connection setup, stagger IPv4/IPv6 connection attempts,
  and prefer recently used upstream connections while pruning dead entries.
- Update rusqlite to 0.42.0, zstd to 0.14.4, and webpki-roots to 1.0.12.
- Refresh documented Claude Fable 5.2 and GPT-6.2 Astra/Sol prices, and label
  Codex auto-review rates as estimates.

### Fixed

- Reject malformed request targets and path traversal before joining upstream
  URLs; preserve retry byte counts, HTTP encoding negotiation, and upload timing.
- Close cancelled upload timing watchers, bound receiver and console
  concurrency, and enforce compression window and body limits.
- Hold receiver decompression slots until blocking workers finish, including
  after the request is cancelled.
- Drain SQLite writes on shutdown, serialize schema migrations, and prevent
  usage totals from overflowing or counting cache-write input twice.
- Harden daemon readiness, signal handling, runtime-file checks, remote
  sessions, and configuration validation; apply receiver body limits correctly.
- Use temporary console sessions for launch codes, expire stalled event-stream
  writers, and correct base-path asset rewriting and HTTP cache validation.
- Preserve console sign-in tokens across transient failures and correct
  filtering, charts, exports, history selection, and keyboard accessibility.
- Restore terminals reliably, keep large usage tables responsive, and correct
  TUI scrolling, Unicode widths, sparkline rendering, and input handling.
- Let slow TUI usage queries finish before scheduling periodic refreshes.
- Resume web usage polling after signing in again on the same tab.

## [0.4.1] - 2026-11-10

### Changed

- Update flate2 to 1.1.11 for gzip buffering, flush and error-handling fixes.
- Update rusqlite to 0.41.1 and its bundled SQLite bindings.
- Refresh compatible dependencies, including AWS-LC, TOML parsing and
  editing, and terminal layout support; retain Rust 1.97 compatibility.
- Update the plugin security scanner to 1.2.816.
- Update cargo-zigbuild to 0.24.1 for cross-linker argument handling fixes.

## [0.4.0] - 2026-10-29

### Changed

- Embedders (breaking): `body::BodyReadError` gains a `Timeout` variant;
  exhaustive matches must handle it. The CLI library's `telemetry::Sinks`
  now uses `ViewerSender` for its `tui` and `web` fields. Use
  `telemetry::viewer_channel()` for bounded live queues, or convert an
  existing `Sender<Event>` with `.into()` for recorded backfill.
- `--web-base-path` now accepts only slash-separated segments containing
  ASCII letters, digits, `-`, `.`, `_` and `~`; percent escapes and other
  punctuation are refused.
- Bound live dashboard queues and recorder transactions; overloaded viewers
  report skipped events and keep sampling and responding to input.
- Reuse single-frame request bodies without copying and read only routing
  and pricing fields from JSON instead of allocating the full message tree.
- Update Tokio, Rustls and the bundled Mozilla root certificates.

### Fixed

- Preserve repeated Content-Encoding fields and stacked response codings
  unchanged; honor every Accept-Encoding field rather than only the first.
- Capture upload-timing sockets before scheduling the ACK watcher so a
  closed connection's descriptor cannot be reused before it is duplicated.
- Reject foreign, malformed and repeated Origin headers on every console
  API route; scope session cookies to the console's URL prefix and validate
  prefix characters before embedding them in assets and headers.
- Reset console event streams for future cursors without integer overflow.
- Decode compressed responses in bounded 32 KiB steps, including after a
  client disconnect, so highly compressible responses respect backpressure
  without allocating their entire expansion in a single frame.
- Enable 30-second request-header deadlines on both HTTP listeners, expire
  request bodies after 30 seconds without progress, and bound console login
  uploads to 10 seconds. Body timeouts return HTTP 408 before forwarding.
- Update rustls-webpki to 0.103.16 to reject distrusted intermediate
  certificates (RUSTSEC-2026-0382).
- Refuse symlinks, hard links, foreign-owned files and special files for the
  database and daemon runtime files; restrict existing files to mode 0600
  before writing console tokens or logs. Daemon control also rejects process
  group IDs and PID 1 in pid files.

## [0.3.0] - 2026-10-23

### Added

- Track cache-write tokens and reported 5-minute, 1-hour, 30-minute, and
  12-hour lifetimes in stored usage, request details, exports, and dashboards.
  Kimi's Chat Completions lifetimes are read from its
  `Msh-Usage-Cache-Write-Tokens-5m`/`-1h` response headers. The database
  moves to schema v7; rows recorded earlier read as unreported, and an
  earlier build still reads a v7 file but will not record into it.
  Embedders (breaking): `usage::Usage` gains the public fields `cache_write`,
  `cache_write_5m`, `cache_write_1h`, `cache_write_30m` and `cache_write_12h`,
  so a struct literal must name them or end with `..Usage::default()` (`Usage`
  now implements `Default`); `RelayBody::usage_headers` hands the scanner a
  response's headers.
- Optional cache-write prices for models, service tiers, and long contexts;
  cost estimates separate writes from ordinary input and flag missing detail
  or fallback rates. Existing configurations and historical records remain readable.

### Fixed

- Include cache-write costs in web and TUI totals without double-counting input.
- Refresh the vendor price snapshot, including Sonnet 5.5 cache reads and
  GPT-6.1 Sol ultrafast pricing.

## [0.2.7] - 2026-10-20

### Added

- `--tui --attach` presents a TLS client certificate to a console behind
  mutual TLS: `--client-cert PATH`, or `PORTWAY_CLIENT_CERT` when the flag is
  absent. A 403 after the server asked for a certificate that was not
  configured now says so.

### Fixed

- `--upstream URL` drops the `[timeouts.routes.<name>]` entries keyed by the
  `[upstreams]` and `[models]` routes it clears, so the documented override
  starts and reloads instead of failing on an unknown route.
- Recorded dashboards count a request as encoded only when compressed bytes
  reached the upstream, matching the live counters for failures before upload.

## [0.2.6] - 2026-10-17

### Fixed

- Response decoding preserves concatenated gzip members and rejects incomplete
  gzip, deflate, and zstd streams before marking requests complete or reusing
  upstream connections, including trailing reads after a client disconnect.
- Requests with `Cache-Control: no-transform` preserve response bytes and
  validators instead of decompressing and recompressing them.
- Dictionary partitions include `X-API-Key` alongside Authorization and Cookie,
  keeping API-key callers' sender bases and receiver dictionaries separate.
- Anthropic output-only usage events update the cumulative output count while
  preserving input and cache counts from the start of the stream.
- Seven-day and thirty-day spending windows follow local calendar dates across
  daylight-saving changes.
- Upstream failures before response headers produce persistent request records,
  so HTTP 502 and 504 failures appear in history and request aggregates.
- Attached dashboards group requests by upstream for filtering and live counts.
  Database tailing detects row IDs reused after retention and does not replay
  older history when the initial one-hour window is empty.
- Web history and usage views retain the latest selection when asynchronous
  replies arrive out of order, and changing usage ranges starts a fresh query.
- Cancelling an upstream request also closes its connection driver, including
  requests still waiting for response headers.
- Receiver origin compression now retries HTTP 400 refusals once with the
  original, uncompressed body, retaining the temporary compression backoff.

### Added

- Optional `[timeouts.routes.<name>].response_headers_seconds` bounds the time
  to response headers across dialing, upload and permitted retries. Expiry
  returns HTTP 504 without replaying a submitted generation request.
- Abnormal response termination logs distinguish upstream disconnects, header
  and body timeouts, codec errors and client disconnects. Successful trailing
  reads after a client's final event remain normal completions.
- `[model_aliases]` gives model IDs shorter display names throughout the TUI
  and web console. Local and remote viewers receive aliases from the server,
  and reload updates existing events as well as new ones. Details preserve the
  original ID, and web search accepts either name. Requests, recorded IDs,
  pricing and exports remain unchanged.

## [0.2.5] - 2026-10-09

### Added

- `portway setup` previews and applies Codex/Claude Code connection settings
  with private backups, preserving unrelated preferences and existing logins.
  It can prepare a local forwarder or connect clients to an existing server.
  `portway doctor` checks client settings and the listener without sending
  credentials or model requests. Codex and Claude Code plugins distribute
  shared setup and diagnostic skills through repository marketplaces.

- Each request records its longest silence: how long, after the answer's
  first byte, the relay went without passing the agent more of it, up to the
  end of the relay. The log line ends its timings with `| gap 21.30s`, the
  database keeps it as `max_gap_ms` (schema v6; rows recorded earlier read as
  unmeasured), and both dashboards' request detail shows it as `longest gap`.
  The browser console adds a `↓ gap` column, a `gap:>20s` search and a
  `max_gap_s` export field. A client that warns about a stalled stream counts
  the same silence, and the receiver logs its own, so the two lines say which
  hop went quiet.

### Fixed

- The terminal usage screen scrolls when its contents exceed the available
  height, and charts are hidden in short terminals so request rows stay usable.

- CLI setup documentation now uses separate Codex profile files and includes
  complete Claude Code and Codex connection steps in the README and all four
  website languages, with authentication, verification, and troubleshooting.

- A forwarder told to stop while it is still probing its upstreams at start
  now stops at once and the orderly way. The probes ran before portway
  listened for a way out, so a console stop waited for a slow upstream's probe
  to time out, and a SIGTERM, SIGINT or `--stop` in that window found no
  handler installed and killed the process outright: no recorder flush, no
  `stopping` line, and a dashboard's terminal left as it was.

## [0.2.4] - 2026-10-05

### Changed

- The browser console's upstream table, its upstream filter and the `m` key
  that cycles it leave out upstreams no request has used yet, as the terminal
  dashboard's table already does, and the table says how many it left out. An
  upstream appears in all three as soon as its first request arrives.
- Model catalog fetches are counted but no longer listed. Codex sends a
  bodiless `GET …/models` every time it starts, and each of its code reviews
  starts it again, so up to half the lines in both dashboards' event lists were
  catalog fetches. One answered with a 2xx now counts in every total and
  upstream row without taking a line; one that failed, was cut or was
  redirected is still listed, and the console's `is:catalog` search lists them
  all.
- A new mark replaces the zigzag in the browser console's header, its favicon,
  the project page and its social preview cards: three bars that grow turn by
  turn, the newest with a tip in the wire color, which is all that crosses.
- The project page shows the browser console and the terminal dashboard on a
  real Claude Code and Codex session right under its headline, in all four
  languages.
- The usage screen's `today` window is titled from its first request rather
  than from midnight, in the terminal dashboard and the browser console alike:
  `usage — 2026-10-04 09:12:31 .. 2026-10-04 17:40:02` says when the day's work
  began, where `00:00:00` said nothing. A model catalog fetch or a health
  probe, which name no model, does not start the day: Codex fetches its
  catalog every time it starts, hours before anyone asks a model for anything.
  The other windows keep the midnight they are asked about, and `/api/usage`
  carries the start as `first`.
- Written log lines start with `YYYY-MM-DD HH:MM:SS` instead of the bare time.
  A log file outlives the day it was started in, and a search for `05:09:43`
  in one found every day's. The dashboards keep the bare `HH:MM:SS`, which was
  only ever a matter of column width.
- The receiver keeps only the newest sixteen dictionaries per credential
  context (`dictionaries_per_scope`), and its total budget defaults to 128 MiB
  instead of 256 MiB. Every turn re-sends the whole conversation and was stored
  whole for an hour, while a sender only ever names its own last eight bodies,
  so one active session filled the 256 MiB budget with bodies nothing could ask
  for again.

### Fixed

- Linux builds allocate with jemalloc instead of glibc's malloc. glibc kept
  what each thread freed in that thread's arena, so a long-running forwarder or
  receiver grew to its busiest moment and stayed there. Under a coding agent's
  traffic, a forwarder with 17 MB in use held about 400 MB, and a receiver
  with 350 MB in use about 650 MB. jemalloc returns freed pages from a
  background thread, and it is the `malloc` of the bundled C libraries (zstd,
  SQLite) as well. macOS builds keep the system allocator.
- The receiver counted a stored dictionary by its length while its allocation
  kept the decoder's spare capacity, up to twice that: the 256 MiB budget held
  about 350 MB.

## [0.2.3] - 2026-10-02

### Added

- Homebrew installation through `brew install rath/tap/portway`, using the
  published binaries for macOS Apple silicon and Linux x86_64/ARM64 with both
  the terminal dashboard and the browser console included.
- Prices per service tier. `[prices."model".tiers.TIER]` gives the rates for
  requests whose body names that tier: its `"speed"`, such as Claude Code's
  fast mode (`fast`), or else its `"service_tier"`, such as Codex's fast speed
  (sent as `priority`). The model's own rates apply to requests that name no
  tier. Every request records the tier it named (database schema v5), the
  usage screens and costs popups add each model up once per tier
  (`model · tier`), and a tier without rates stays unpriced instead of being
  billed at the standard rates. Embedders: `Forwarder::handle_scoped` takes a
  `router::Named` in place of the model, and `RequestRecord` gains `tier`.
- Long-context prices. `long_context = { above, input, output, cache_read }`
  in a model's or a tier's rates bills a request whose prompt passes `above`
  tokens at those rates for all of its tokens, as OpenAI does past 272K input
  tokens. The usage screens note how many requests passed the line.
- `docs/prices.md`: OpenAI's and Anthropic's published list prices as
  `[prices]` tables to copy, OpenAI's and Claude Haiku 5.5's long-context
  rates included, with the tier each client sends and what the estimates
  leave out, such as cache writes.
- Color themes for the terminal dashboard. `T` lists the web console's
  themes under the same names (Portway Dark, Catppuccin Mocha and Latte,
  Tokyo Night, Nord, Dracula and Gruvbox) beside `terminal`, the sixteen
  colors the dashboard always used. Catppuccin's flavors use its published
  palette; the others use the console's colors. Moving the cursor previews a
  theme on the whole dashboard, `Enter` keeps it in `portway.tui` for the
  next run, and `Esc` puts the previous one back; `--theme ID` sets one for a
  single run. A palette paints its own background, and a highlighted line is
  tinted rather than reversed. With no theme saved, the dashboard starts in
  Catppuccin Mocha when `COLORTERM` says the terminal draws 24-bit color, and
  in `terminal` otherwise.

### Changed

- The terminal dashboard prints savings and cache hits at a glance. The
  upstream table's `saved` cell adds the ratio the HUD prints
  (`15.9MB (-96%)`), its sizes are right-aligned under their headings, and an
  event line gives the cached part of its prompt as a share of it
  (`tok 91.2K(92% cached)→891`) instead of a second count; the detail popup
  keeps the exact count. The table needs 114 columns of terminal for its
  download and error cells and 146 for its compression status, six more than
  before.
  The browser console matches: its upstream table's `saved` cell carries the
  same ratio, and its event line and `cached` column give the same share,
  with the exact count in the cell's tooltip.
- The terminal dashboard's panes and popups have rounded corners, its pane
  titles are drawn in the theme's accent, the header names Portway on a
  badge, and the footer's keys are chips.
- Claude Code's and Codex's routes read as an agent's turns:
  `/anthropic/v1/messages` and `/codex/responses`, under any mount, are
  shortened to `POST ../messages` and `POST ../responses` and drawn quietly in
  both dashboards, as `/v1/chat/completions` always was. The terminal
  dashboard draws every route dim; one an agent's turns do not take keeps its
  full path.
- The project page leads with Homebrew installation, lays every section on one
  two-column grid, and says what Portway saves more plainly in all four
  languages.

## [0.2.2] - 2026-10-01

### Fixed

- Web and remote TUI logins survive deployments and restarts through private,
  persistent console credentials. Browsers remember their session after closing
  and reconnect automatically after a server restart, refreshing their snapshot.
  Upgrading requires one final sign-in; subsequent restarts need no new token.
  Console access can be revoked by stopping the consoles, removing
  `web-auth.json`, and restarting.

- The console's Columns dialog names the cells each column shows or hides, read
  from the event table itself, so `upstream`, `↓ wire` and `↓ saved` appear
  under `model` and `down` where they belong. The `model` and `down` notes
  describe those cells, in the console and in the terminal dashboard's picker.

## [0.2.1] - 2026-10-01

### Changed

- Download savings are shown wherever upload savings are. The event line pairs
  the answer with what the upstream hop carried (`down 128KB→11KB -91%`), the
  console's event table gains `↓ wire` and `↓ saved`, the upstream tables gain
  `↓ saved`, `--report` gains `down wire` and `down saved` (its `saved` column
  is now `up saved`), the log line reads `down 128KB <- 11KB (zstd, -91%)`, and
  `/__portway/stats` adds `down_saved_bytes`. Before, a receiver's download
  saving showed only as a tooltip, and an agent that asks for no response
  coding, such as Codex, looked as if nothing had been saved.

### Fixed

- Codex turns in long sessions record their token counts. The ChatGPT
  backend's `usage` object attributes the turn to every item of the
  conversation, about 250 bytes an item, and Portway dropped a usage object
  over 8 KiB whenever a chunk boundary cut it, so most turns of a long session
  had no counts. The object is now read as it streams past, keeping only its
  own fields and their `…_details`, whatever its size.
  Reasoning tokens are read from the Responses API's `output_tokens_details`
  as well.
- After an agent disconnects, Portway waits up to 2 s for the answer to end,
  instead of 250 ms. Behind a receiver on another continent, an answer's end
  reached the sender up to about a second after its last event, so about one
  finished Codex turn in seven was recorded as cut, without usage and without
  returning its connection to the pool. An answer still generating is
  cancelled once more than 1 KiB of it arrives, where 64 KiB was allowed
  before; only one that has gone quiet mid-answer waits out the 2 s.
- A response Portway decodes or re-encodes keeps its `ETag`, weakened, instead
  of losing it. Codex keys its model catalog on that tag and compares it with
  the `X-Models-Etag` of every answer; without it, Codex downloaded the whole
  catalog (about 600 KB) again after every turn through Portway.
- `scripts/bench.py` reads the sender's counters under `upstreams`, the key
  `/__portway/stats` uses since 0.2.0. The 0.2.0 tag's copy still reads
  `models` and stops with a `KeyError`; the released binaries are unaffected.

## [0.2.0] - 2026-10-01

### Added

- An `[upstreams]` table mounts named upstreams at path prefixes: with
  `anthropic = "https://api.anthropic.com"`, a request to `/anthropic/v1/messages`
  reaches `https://api.anthropic.com/v1/messages`. The choice is made from the
  path alone, so a bodiless request such as Codex's model catalog routes like
  any other, and a new model name needs no configuration. A vendor's own client
  is connected by its base URL (`http://127.0.0.1:8787/anthropic`) with nothing
  else to set. Mounts combine with `[models]` on one listener and work in
  `receive` mode too, so one receiver can front several providers. The stats
  endpoint now keys its per-route counters under `upstreams` rather than
  `models`. `docs/cli-setup.md` walks through Claude Code and Codex, and the
  README, getting-started guide and project page start from them.
- Each release publishes prebuilt binaries for macOS on Apple silicon and Linux
  on x86-64 and arm64, with the terminal dashboard and the browser console
  built in. The Linux builds need glibc 2.28 or later. `SHA256SUMS` lists the
  archives' checksums, and `releases/latest/download/portway-<target>.tar.gz`
  always names the newest one.
- `portway receive` accepts a `[models]` table as well as a single `upstream`,
  routing each request to the origin configured for its JSON `model` field. One
  receiver can therefore front several providers from one listener: its
  dictionary store and its credential partitions serve every route, and a model
  outside the table is refused with a 400 before any origin is contacted.
- `portway --tui --attach URL` views a remote web console over HTTP/HTTPS,
  including its live requests, recent events, charts, usage and costs. It
  remembers an owner-only session after hidden token entry, reconnects after
  network interruptions, and leaves the remote daemon running when closed.
- The project page at portway.told.me is published in Korean, Simplified Chinese
  and Japanese as well as English, at `/ko/`, `/zh/` and `/ja/`. Each language is
  a page of its own with a language switcher, `hreflang` alternates and an entry
  in the sitemap; the 404 picks the reader's language. English is unchanged at
  `/`.

### Changed

- Every recorded request keeps its route and its model apart: `upstream` is the
  route it went through (a mount's name, a model's name, or `upstream`), and
  `model` is what its JSON body asked for, empty when it asked for none. The
  dashboards' per-route tables and filters are therefore labelled "upstreams",
  the events show the model, and `--report --model` filters by the model. The
  database moves to schema 4, copying the old column into `upstream`; rows from
  before carry their route name as the model. The local live-flights feed is
  version 2, so an older attached viewer reports it unavailable rather than
  misreading it.

### Fixed

- An answer the agent stops reading at its last event is recorded whole. Codex
  closes the stream as soon as `response.completed` arrives, before the
  server's EOF, which made most of its turns cut ones: no token counts, and a
  connection that could not be pooled. The relay now reads the upstream on for
  at most 250 ms and 64 KiB after the agent has gone; an answer that ends
  within that grace keeps its usage and its connection, and one that does not
  is dropped as before, which is what stops the engine.
- Prices now apply under a single `upstream` and under a mount: a request for
  `claude-opus-5-5` through either is priced by `[prices."claude-opus-5-5"]`.
  Before, every request through a single upstream was recorded as the model
  `upstream`, so `[prices.upstream]` was the only key that matched and a
  report could not tell one model from another.
- The TUI model table shows at most three recently used models, prioritizes
  in-flight activity, and hides unused routes to leave more room for events.
- The TUI's in-flight dialog stands apart from the dashboard with a muted
  backdrop, double border, clearer title and close keys, and vertical padding.
- `--reload` publishes the price table with the routes it rebuilds, so editing a
  rate in `portway.toml` reprices a running console — including for records it
  has already written — instead of waiting for a restart. A locally attached
  TUI still shows the rates it started with; restart it to pick up its own
  config. Remote TUI attach uses the console's updated prices.

## [0.1.0] - 2026-09-28

The first public release.

### Added

- `portway`, a local HTTP proxy for a coding agent's API requests. It forwards
  to a single upstream, or routes each request by its JSON `model` field to the
  upstream configured for that model; a request for any other model is refused
  with a 400 that names it and lists the configured ones.
- Request compression with zstd or gzip, negotiated per destination: the sender
  compresses only when the destination advertises the Portway protocol, and
  forwards unchanged otherwise.
- Dictionary compression of append-only request bodies. The sender keeps up to
  eight bodies per route that the receiver confirmed by SHA-256, and sends each
  new request as a zstd frame against the one sharing the longest prefix, in
  the DCZ format from RFC 9842. A refused dictionary or zstd body is resent
  with less compression, at most three attempts in all; application errors are
  never retried.
- `portway receive`, a receiver that decodes compressed requests in front of an
  existing HTTP service, with bounded memory, dictionaries kept apart per
  credential, and a refusal before the application runs whenever a request
  cannot be restored.
- Adaptive compression of the receiver's upload to its origin
  (`[receiver.origin_compression] mode = "auto"`), learned from the origin's
  `Accept-Encoding`.
- TOML configuration. Without `--config`, Portway reads `portway.toml` from the
  working directory, then from the data directory (`--data-dir`, else
  `$XDG_CONFIG_HOME/portway` or `~/.config/portway`).
- Daemon control with `--daemon`, `--stop`, `--status`, and `--reload` (or
  SIGHUP), which rereads the configuration without dropping the listener.
- Request recording in SQLite, readable only by its owner, with `--report` for
  usage and spend over any window or model and `--retention-days` to prune it.
  Anthropic cache reads and writes count toward the prompt.
- `--tui`, a terminal dashboard, behind the `tui` build feature.
- `--web`, the same dashboard in a browser, behind the `web` build feature:
  requests in flight, an event table with search and CSV or JSON export,
  report history, insight charts, and themes. Access needs a per-run token.
  `--web-host`, `--web-allow-host`, and `--web-base-path` publish it beyond
  loopback or behind a reverse proxy.
- `portway-core`, the forwarding and receiving engine as an embeddable Rust
  library, including DCZ framing and dictionary limits in `portway_core::dict`,
  compression diagnostics in route statistics, and requests in flight on
  `Telemetry::flights()`.
- `scripts/bench.py`, a reproducible end-to-end benchmark of request
  compression.
- Guides to getting started, configuration, authentication, and operations; an
  FAQ; the request compression protocol; a security policy; and contribution
  guidelines.

[Unreleased]: https://github.com/rath/portway/compare/v0.10.0...HEAD
[0.10.0]: https://github.com/rath/portway/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/rath/portway/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/rath/portway/compare/v0.7.1...v0.8.0
[0.7.1]: https://github.com/rath/portway/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/rath/portway/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/rath/portway/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/rath/portway/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/rath/portway/compare/v0.4.4...v0.5.0
[0.4.4]: https://github.com/rath/portway/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/rath/portway/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/rath/portway/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/rath/portway/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/rath/portway/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/rath/portway/compare/v0.2.7...v0.3.0
[0.2.7]: https://github.com/rath/portway/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/rath/portway/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/rath/portway/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/rath/portway/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/rath/portway/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/rath/portway/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/rath/portway/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/rath/portway/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/rath/portway/releases/tag/v0.1.0
