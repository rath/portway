//! The numbers both dashboards draw: per-model counters, the HUD totals, the
//! latency samples, the body chart and the socket throughput.
//!
//! Fed by two sources: the telemetry channel (one entry per request or log
//! record) and a 250ms sample — of the per-model counters `/__portway/stats`
//! serves when this process owns the forwarder, or of another forwarder's
//! window when it does not. Cumulative totals come from the counters rather
//! than from summing events, so the HUD and the JSON can never disagree; a
//! window has no counters but the events it replayed, and adds those up
//! instead.
//!
//! The labels that explain a number — the coding a model negotiated, why it
//! is not compressing, how a route is shown — live here too, so the terminal
//! and the browser cannot word the same state two ways.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use http::Method;

use crate::forwarder::{Coding, CompressionIssue, StatsView};
use crate::logfmt::Level;
use crate::router::{Router, generate_action};
use crate::telemetry::{Event, RequestRecord};
use crate::watch;

/// Rolling window for the latency percentiles.
pub const SAMPLES: usize = 512;
/// Per-request bars kept for the compression chart.
pub const BARS: usize = 1024;
/// One hour of one-second traffic buckets.
pub const TRAFFIC_SECONDS: usize = 3600;
/// Bucket widths `t` cycles through, in seconds.
pub const SCALES: [usize; 3] = [1, 10, 60];
#[derive(Clone)]
pub struct ModelRow {
    pub name: String,
    pub view: StatsView,
}

/// The per-model counters added up, for the HUD.
#[derive(Default, Clone)]
pub struct Totals {
    pub requests: u64,
    pub encoded: u64,
    pub in_flight: u64,
    pub body_bytes: u64,
    pub unsent_body_bytes: u64,
    pub wire_bytes: u64,
    pub down_bytes: u64,
    pub down_wire_bytes: u64,
    /// What the hop actually sent the agent once it re-encoded; 0 on a replay
    /// of rows recorded before the counters existed, so the header hides it.
    pub agent_bytes: u64,
    pub retried_identity: u64,
    pub aborts: u64,
    pub upstream_errors: u64,
    pub idle_conns: usize,
}

/// Bytes/second per column, newest on the right.
pub struct Series {
    pub up: Vec<u64>,
    pub down: Vec<u64>,
}

/// Socket throughput in one-second buckets, aggregated on the way out.
pub struct Traffic {
    up: VecDeque<u64>,
    down: VecDeque<u64>,
    /// Cumulative counters as of the last sample, to difference against.
    last: (u64, u64),
    /// Index of the second the back bucket describes.
    second: u64,
}

impl Default for Traffic {
    fn default() -> Self {
        Self::new()
    }
}

impl Traffic {
    pub fn new() -> Self {
        Traffic {
            up: VecDeque::from([0]),
            down: VecDeque::from([0]),
            last: (0, 0),
            second: 0,
        }
    }

    /// Fold the counters' growth into the bucket for `elapsed`, opening empty
    /// buckets for any second that went by without a sample.
    fn sample(&mut self, elapsed: u64, totals: (u64, u64)) {
        if elapsed > self.second {
            let gap = elapsed - self.second;
            if gap >= TRAFFIC_SECONDS as u64 {
                self.up.clear();
                self.down.clear();
                self.up.resize(TRAFFIC_SECONDS, 0);
                self.down.resize(TRAFFIC_SECONDS, 0);
                self.second = elapsed;
            } else {
                while self.second < elapsed {
                    push_capped(&mut self.up, 0, TRAFFIC_SECONDS);
                    push_capped(&mut self.down, 0, TRAFFIC_SECONDS);
                    self.second += 1;
                }
            }
        }
        let grew = (
            totals.0.saturating_sub(self.last.0),
            totals.1.saturating_sub(self.last.1),
        );
        self.last = totals;
        if let Some(slot) = self.up.back_mut() {
            *slot = slot.saturating_add(grew.0);
        }
        if let Some(slot) = self.down.back_mut() {
            *slot = slot.saturating_add(grew.1);
        }
    }

    /// Replace the buckets with a window read out of the database, oldest
    /// first. A window is sampled whole rather than accumulated, so whatever
    /// was on the chart is not added to — it is the chart.
    pub fn load(&mut self, buckets: &[(u64, u64)]) {
        self.up.clear();
        self.down.clear();
        let skip = buckets.len().saturating_sub(TRAFFIC_SECONDS);
        for (up, down) in buckets.iter().skip(skip) {
            self.up.push_back(*up);
            self.down.push_back(*down);
        }
    }

    /// Index of the second the newest bucket describes, counted from the
    /// board's start: what lets a client tell a bucket still filling from a
    /// new one.
    pub fn second(&self) -> u64 {
        self.second
    }

    /// The one-second buckets, oldest first: `(up, down)`.
    pub fn buckets(&self) -> (&VecDeque<u64>, &VecDeque<u64>) {
        (&self.up, &self.down)
    }

    /// The last `width` columns of `scale`-second buckets, as a rate so the
    /// chart's shape does not jump when the bucket width changes.
    pub fn series(&self, scale: usize, width: usize) -> Series {
        Series {
            up: rate(&self.up, scale, width),
            down: rate(&self.down, scale, width),
        }
    }
}

fn rate(buckets: &VecDeque<u64>, scale: usize, width: usize) -> Vec<u64> {
    if width == 0 || scale == 0 {
        return Vec::new();
    }
    let wanted = width * scale;
    let skip = buckets.len().saturating_sub(wanted);
    let tail: Vec<u64> = buckets.iter().skip(skip).copied().collect();
    // Right-align: a short history leaves the left columns empty rather than
    // stretching a few seconds across the whole chart.
    let mut out = vec![0u64; width.saturating_sub(tail.len().div_ceil(scale))];
    for chunk in tail.chunks(scale) {
        out.push(chunk.iter().sum::<u64>() / scale as u64);
    }
    out
}

pub struct Board {
    pub models: Vec<ModelRow>,
    pub totals: Totals,
    pub traffic: Traffic,
    pub started: Instant,
    /// Set when the rows come from another forwarder: the per-model counters
    /// below are then the only ones there are, and the log lines the window
    /// replayed are the only place its retries and aborts can be counted.
    pub recorded: bool,
    upstreams_tally: BTreeMap<String, StatsView>,
    retried_identity: u64,
    unrouted_aborts: u64,
    /// How far back the rows on screen reach, when they were read rather than
    /// served: the live process knows its own uptime instead.
    pub coverage: Option<Duration>,
    /// Counts the events carry but the atomics do not.
    pub seen: u64,
    pub ok: u64,
    pub redirected: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub reused: u64,
    pub truncated: u64,
    pub ttfb: VecDeque<f64>,
    pub upload: VecDeque<f64>,
    pub handshake: VecDeque<f64>,
    /// `(raw, wire)` of every request that carried a body.
    pub bars: VecDeque<(u64, u64)>,
    /// Bars ever pushed, so a reader can ask for the ones it has not seen.
    pub bars_pushed: u64,
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub fn new() -> Self {
        Board {
            models: Vec::new(),
            totals: Totals::default(),
            traffic: Traffic::new(),
            started: Instant::now(),
            recorded: false,
            upstreams_tally: BTreeMap::new(),
            retried_identity: 0,
            unrouted_aborts: 0,
            coverage: None,
            seen: 0,
            ok: 0,
            redirected: 0,
            client_errors: 0,
            server_errors: 0,
            reused: 0,
            truncated: 0,
            ttfb: VecDeque::new(),
            upload: VecDeque::new(),
            handshake: VecDeque::new(),
            bars: VecDeque::new(),
            bars_pushed: 0,
        }
    }

    /// Count one event. Requests always feed the samples; on a replayed
    /// window they also feed the per-model tally, and log lines the two
    /// counters only the log ever carried.
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::Log { message, .. } => {
                if self.recorded {
                    self.tally_line(message);
                }
            }
            Event::Request(record) => {
                self.tally(record);
                if self.recorded {
                    self.tally_upstream(record);
                }
            }
        }
    }

    fn tally(&mut self, record: &RequestRecord) {
        self.seen += 1;
        match record.status {
            status if status < 300 => self.ok += 1,
            status if status < 400 => self.redirected += 1,
            status if status < 500 => self.client_errors += 1,
            _ => self.server_errors += 1,
        }
        if record.reused() {
            self.reused += 1;
        }
        if !record.complete {
            self.truncated += 1;
        }
        push_capped(&mut self.ttfb, record.ttfb, SAMPLES);
        if let Some(upload) = record.upload {
            push_capped(&mut self.upload, upload, SAMPLES);
        }
        if let Some(handshake) = record.handshake() {
            push_capped(&mut self.handshake, handshake, SAMPLES);
        }
        if record.body_len > 0 {
            // The chart legend sums these samples. Keep the full cost of
            // retries even when the wire total exceeds the original size.
            push_capped(&mut self.bars, (record.body_len, record.wire_len), BARS);
            self.bars_pushed += 1;
        }
    }

    /// Resample the per-model counters and the socket throughput.
    pub fn tick(&mut self, router: &Router) {
        self.models = router
            .routes()
            .iter()
            .map(|(name, forwarder)| ModelRow {
                name: name.clone(),
                view: forwarder.view(),
            })
            .collect();
        self.totals = absorb(&self.models);
        // Same-origin routes share one pool; count distinct idle sockets once.
        self.totals.idle_conns = router.idle_conns();
        self.traffic.sample(
            self.started.elapsed().as_secs(),
            router.telemetry().socket_bytes(),
        );
    }

    /// The same 250ms sample when the counters are another forwarder's rows:
    /// the model table is the tally the replayed events kept, and the window
    /// itself is the only source for the per-second bytes.
    pub fn tick_recorded(&mut self, window: &watch::Window) {
        self.models = self
            .upstreams_tally
            .iter()
            .map(|(name, view)| ModelRow {
                name: name.clone(),
                view: view.clone(),
            })
            .collect();
        let mut totals = absorb(&self.models);
        // Retry messages and older abort messages lack an upstream name.
        totals.retried_identity = self.retried_identity;
        totals.aborts = totals.aborts.saturating_add(self.unrouted_aborts);
        self.totals = totals;
        if !window.traffic.is_empty() {
            self.traffic.load(&window.traffic);
            self.traffic.second = window.end;
        }
        self.coverage = Some(window.coverage);
    }

    /// One replayed request, added to the upstream it went to. The fields the
    /// running process keeps in memory — in flight and idle connections —
    /// stay at zero. A recorded upload can only show its observed coding.
    fn tally_upstream(&mut self, record: &RequestRecord) {
        let view = self
            .upstreams_tally
            .entry(record.upstream.clone())
            .or_default();
        view.requests = view.requests.saturating_add(1);
        // The same test as `Forwarder::account_upload`: a coding chosen for a
        // request that failed before its body went out encoded nothing.
        if record.coding != Coding::None && record.wire_len > 0 {
            view.encoded_requests = view.encoded_requests.saturating_add(1);
        }
        view.body_bytes = view.body_bytes.saturating_add(record.body_len);
        view.wire_bytes = view.wire_bytes.saturating_add(record.wire_len);
        view.down_bytes = view.down_bytes.saturating_add(record.received);
        view.down_wire_bytes = view.down_wire_bytes.saturating_add(record.received_wire);
        view.agent_bytes = view.agent_bytes.saturating_add(record.received_agent);
        if record.status >= 500 {
            view.upstream_errors = view.upstream_errors.saturating_add(1);
        }
        // DCZ is a per-request variant of zstd. A bodiless lookup or an
        // attempt that failed before upload tells us nothing about coding.
        if record.wire_len > 0 {
            (view.coding, view.dict) = match record.coding {
                Coding::Dcz => (Coding::Zstd, true),
                coding => (coding, false),
            };
        } else {
            view.unsent_body_bytes = view.unsent_body_bytes.saturating_add(record.body_len);
        }
    }

    /// A body can fail after successful headers. The request row keeps the
    /// original status, so only the termination log says which peer left.
    fn tally_line(&mut self, message: &str) {
        if let Some((upstream, reason)) = termination(message) {
            let view = self.upstreams_tally.entry(upstream.to_owned()).or_default();
            match reason {
                Termination::Client => view.client_aborts = view.client_aborts.saturating_add(1),
                Termination::Upstream => {
                    view.upstream_errors = view.upstream_errors.saturating_add(1);
                }
            }
        } else if message.ends_with("agent left before the first byte") {
            self.unrouted_aborts = self.unrouted_aborts.saturating_add(1);
        } else if message.contains("resending identity")
            || message.contains("retrying identity once")
        {
            self.retried_identity = self.retried_identity.saturating_add(1);
        }
    }
}

enum Termination {
    Client,
    Upstream,
}

/// Read the two diagnostic formats emitted by AbortGuard and RequestLog.
/// Model routes may contain spaces, so split from the reason at the end.
fn termination(message: &str) -> Option<(&str, Termination)> {
    let (_, tail) = message.split_once(" -> ")?;
    let (prefix, fields) = tail.rsplit_once(" reason=")?;
    let mut fields = fields.split_whitespace();
    let (reason, phase) = (fields.next()?, fields.next()?);
    if phase == "phase=response_headers" && reason == "client_disconnect" {
        return Some((prefix.strip_prefix("upstream=")?, Termination::Client));
    }
    if phase != "phase=response_body" {
        return None;
    }
    let (status, upstream) = prefix.split_once(" | upstream=")?;
    match reason {
        "client_disconnect" => Some((upstream, Termination::Client)),
        // tally_upstream already counts 5xx request rows.
        "upstream_error" | "upstream_disconnect" | "read_timeout" | "decode_error"
            if status.parse::<u16>().ok()? < 500 =>
        {
            Some((upstream, Termination::Upstream))
        }
        _ => None,
    }
}

/// The per-model counters added up, which is what the HUD's totals are in
/// either mode.
fn absorb(models: &[ModelRow]) -> Totals {
    let mut totals = Totals::default();
    for row in models {
        totals.requests = totals.requests.saturating_add(row.view.requests);
        totals.encoded = totals.encoded.saturating_add(row.view.encoded_requests);
        totals.in_flight = totals.in_flight.saturating_add(row.view.in_flight);
        totals.body_bytes = totals.body_bytes.saturating_add(row.view.body_bytes);
        totals.unsent_body_bytes = totals
            .unsent_body_bytes
            .saturating_add(row.view.unsent_body_bytes);
        totals.wire_bytes = totals.wire_bytes.saturating_add(row.view.wire_bytes);
        totals.down_bytes = totals.down_bytes.saturating_add(row.view.down_bytes);
        totals.down_wire_bytes = totals
            .down_wire_bytes
            .saturating_add(row.view.down_wire_bytes);
        totals.agent_bytes = totals.agent_bytes.saturating_add(row.view.agent_bytes);
        totals.retried_identity = totals
            .retried_identity
            .saturating_add(row.view.retried_identity);
        totals.aborts = totals.aborts.saturating_add(row.view.client_aborts);
        totals.upstream_errors = totals
            .upstream_errors
            .saturating_add(row.view.upstream_errors);
        totals.idle_conns = totals.idle_conns.saturating_add(row.view.idle_conns);
    }
    totals
}

pub(crate) fn push_capped<T>(queue: &mut VecDeque<T>, value: T, cap: usize) {
    if queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(value);
}

/// Nearest-rank percentile over a rolling window. Sorting 512 floats four
/// times a second costs nothing and keeps the window honest.
pub fn percentile(samples: &VecDeque<f64>, quantile: f64) -> Option<f64> {
    let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    crate::report::percentile(&sorted, quantile)
}

pub fn mean(samples: &VecDeque<f64>) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    Some(samples.iter().sum::<f64>() / samples.len() as f64)
}

/// The requested coding shown in the header. The model table shows what
/// each upstream actually negotiated.
pub fn configured_coding(router: &Router) -> String {
    use portway_core::CodingPreference;
    let config = router.config();
    let want = match config.coding {
        CodingPreference::Auto => "auto",
        CodingPreference::Zstd => "zstd",
        CodingPreference::Gzip => "gzip",
        CodingPreference::Off => return "off".to_string(),
    };
    format!(
        "{want} L{} >={}",
        config.level,
        crate::logfmt::human(config.min_bytes as u64)
    )
}

/// `zstd+dcz`, `zstd`, or `identity`: what a model's uploads go out as.
pub fn coding_label(coding: Coding, dict: bool) -> String {
    match coding {
        // Older attached consoles send the per-request coding here.
        Coding::Dcz => "zstd+dcz".into(),
        Coding::Zstd if dict => "zstd+dcz".into(),
        _ => coding.name().unwrap_or("identity").into(),
    }
}

/// The routes an agent's turns take, by how their paths end: under a mount
/// (`/anthropic/v1/messages`, `/codex/responses`) as much as at the root.
const KNOWN: [(Method, &str); 6] = [
    (Method::POST, "/v1/chat/completions"),
    (Method::POST, "/v1/completions"),
    (Method::POST, "/v1/embeddings"),
    (Method::GET, "/v1/models"),
    (Method::POST, "/v1/messages"),
    (Method::POST, "/responses"),
];

/// A model catalog fetch: the bodiless `GET …/models` an agent sends to learn
/// what it may ask for, which Codex does every time it starts, its reviews
/// included. It is traffic, and counts as such everywhere, but it is not a
/// turn: an event list leaves a successful one out, or it would be half
/// catalog fetches.
pub fn catalog(method: &Method, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    method == Method::GET && path.ends_with("/models")
}

/// Whether `method` and `path` name an inference turn route (chat/completions,
/// completions, embeddings, messages, responses, or Gemini/Cloud Code
/// `generateContent`). Kept visible even if a request carried no model.
fn is_inference_route(method: &Method, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    if *method == Method::POST
        && (KNOWN
            .iter()
            .any(|(known, tail)| *known == Method::POST && path.ends_with(tail))
            || path.ends_with("/chat/completions"))
    {
        return true;
    }
    generate_action(method, path).is_some()
}

/// Non-turn background requests shared by both dashboards: model catalog
/// fetches (`GET …/models`) and any request carrying neither a model nor
/// reported token usage on a non-inference route (such as client startup,
/// quota, account, analytics, plugin, or ACL calls). Both dashboards count
/// them in every total, hide 2xx completions from the default event list
/// unless background events are shown, and keep failures, redirects and cut
/// responses visible.
pub fn background_lookup(record: &RequestRecord) -> bool {
    catalog(&record.method, &record.path)
        || (record.model.is_empty()
            && record.usage.is_none()
            && !is_inference_route(&record.method, &record.path))
}

/// Whether a completed request should stay hidden from default event lists.
pub fn is_quiet(record: &RequestRecord) -> bool {
    record.complete && (200..300).contains(&record.status) && background_lookup(record)
}

/// Whether a log line is a client-initiated abort (`INFO`,
/// `reason=client_disconnect`) on a non-inference route — such as a client
/// abandoning a catalog fetch or background plugin check after a short local
/// timeout. Still logged, stored in SQLite, and counted in `aborts`, but
/// hidden from default event lists until background events are shown.
pub fn background_disconnect_log(level: Level, message: &str) -> bool {
    if level != Level::Info {
        return false;
    }
    let Some((head, tail)) = message.split_once(" -> ") else {
        return false;
    };
    if !tail
        .split_whitespace()
        .any(|word| word == "reason=client_disconnect")
    {
        return false;
    }
    let mut parts = head.split_whitespace();
    let (Some(method), Some(path), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let Ok(method) = method.parse::<Method>() else {
        return false;
    };
    !is_inference_route(&method, path)
}

/// Whether an event stays hidden from default event lists until background
/// events are toggled on.
pub fn is_quiet_event(event: &Event) -> bool {
    match event {
        Event::Request(record) => is_quiet(record),
        Event::Log { level, message, .. } => background_disconnect_log(*level, message),
    }
}

/// Reported output tokens per second of observed upstream streaming.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct DecodeRate {
    #[serde(rename = "rate")]
    pub tok_s: f64,
    /// `true` when estimated from the full stream span rather than measured
    /// between two cumulative token counts.
    pub approx: bool,
}

/// Output tokens per second of observed upstream streaming.
///
/// Measured token progress must agree with the final usage. Without a
/// reliable interval the rate is estimated over the full chunk
/// span and marked approximate. The relay records either only on streaming
/// responses with usage. Download and delivery gaps have different endpoints
/// and cannot fill in older records.
pub fn decode_rate(record: &RequestRecord) -> Option<DecodeRate> {
    let stream = record.stream_timing?;
    let completion = record.usage?.completion;
    if !record.complete
        || record.method != Method::POST
        || !(200..300).contains(&record.status)
        || completion < 2
    {
        return None;
    }
    if !stream.span.is_finite() || stream.span <= 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(stream.span).ok()?;
    if let Some(progress) = stream.token_progress.filter(|p| p.is_valid_for(completion)) {
        let elapsed = progress.end_at - progress.start_at;
        if Duration::try_from_secs_f64(elapsed).is_ok() {
            let tok_s = (progress.end_tokens - progress.start_tokens) as f64 / elapsed;
            if tok_s.is_finite() {
                return Some(DecodeRate {
                    tok_s,
                    approx: false,
                });
            }
        }
    }
    let tok_s = completion as f64 / stream.span;
    tok_s.is_finite().then_some(DecodeRate {
        tok_s,
        approx: true,
    })
}

/// How a route is shown: one an agent's turns take as `POST ../messages` or
/// `POST ..:streamGenerateContent`, marked known so it can be drawn quietly,
/// and anything else whole, which is worth a second look. The query never shows.
pub fn route(method: &Method, path: &str) -> (String, bool) {
    let path = path.split('?').next().unwrap_or(path);
    if KNOWN
        .iter()
        .any(|(known, tail)| known == method && path.ends_with(tail))
    {
        return (
            format!("{method} ../{}", path.rsplit('/').next().unwrap_or(path)),
            true,
        );
    }
    if let Some(action) = generate_action(method, path) {
        return (format!("{method} ..:{action}"), true);
    }
    (format!("{method} {path}"), false)
}

pub fn compression_status(view: &StatsView) -> String {
    let issue = if view.coding == Coding::None {
        view.identity_reason
            .map(|reason| (reason, view.identity_backoff_secs))
    } else if !view.dict {
        view.dict_backoff_reason
            .map(|reason| (reason, view.dict_backoff_secs))
    } else {
        None
    };
    let Some((reason, seconds)) = issue else {
        return if view.last_probe_ok == Some(false) {
            "probe failed; coding kept".into()
        } else {
            String::new()
        };
    };
    let label = match reason {
        CompressionIssue::NotNegotiated => return "not negotiated".into(),
        CompressionIssue::ConfiguredOff => return "compression off in config".into(),
        CompressionIssue::ProbeFailed => return "probe failed".into(),
        CompressionIssue::NoSupportedCoding => return "no supported coding".into(),
        CompressionIssue::EncodingRefused => "415 backoff",
        CompressionIssue::DictionaryRefused => "dcz 415 backoff",
        CompressionIssue::HashMismatch => "dcz hash mismatch",
    };
    if seconds > 0 {
        format!("{label}; {seconds}s")
    } else {
        format!("{label}; probe due")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A window is sampled whole rather than accumulated, so loading one
    /// replaces whatever the chart was holding — and the window that does not
    /// fit keeps its newest seconds, which are the ones on the right.
    #[test]
    fn a_loaded_window_is_the_chart_until_the_next_one() {
        let mut traffic = Traffic::new();
        traffic.load(&[(10, 1), (20, 2), (30, 3)]);
        assert_eq!(traffic.series(1, 3).up, vec![10, 20, 30]);
        assert_eq!(traffic.series(1, 3).down, vec![1, 2, 3]);

        traffic.load(&[(40, 4)]);
        // Right-aligned: a window with one second in it leaves the left
        // columns empty rather than stretching that second across the chart.
        assert_eq!(traffic.series(1, 3).up, vec![0, 0, 40]);

        let long: Vec<(u64, u64)> = (0..TRAFFIC_SECONDS as u64 + 3)
            .map(|second| (second, second))
            .collect();
        traffic.load(&long);
        let series = traffic.series(1, TRAFFIC_SECONDS);
        assert_eq!(series.up.len(), TRAFFIC_SECONDS);
        assert_eq!(series.up[0], 3);
        assert_eq!(series.up[TRAFFIC_SECONDS - 1], TRAFFIC_SECONDS as u64 + 2);
    }

    /// A reload's counters restart, but a status line never loses a reason
    /// it had: the backoff wins over the probe, and a zero wait says so.
    #[test]
    fn compression_status_words_every_issue() {
        let mut view = StatsView {
            coding: Coding::None,
            identity_reason: Some(CompressionIssue::EncodingRefused),
            identity_backoff_secs: 42,
            ..StatsView::default()
        };
        assert_eq!(compression_status(&view), "415 backoff; 42s");
        view.identity_backoff_secs = 0;
        assert_eq!(compression_status(&view), "415 backoff; probe due");
        view.identity_reason = None;
        view.last_probe_ok = Some(false);
        assert_eq!(compression_status(&view), "probe failed; coding kept");
    }

    /// A replayed window counts a request as encoded the way the live
    /// counters do: by compressed bytes that went out, not by the coding the
    /// forwarder had chosen. A failure before the upload carries that coding
    /// with nothing on the wire.
    #[test]
    fn a_recorded_request_is_encoded_only_when_its_coding_reached_the_wire() {
        let record = |status: u16, wire_len: u64| RequestRecord {
            stamp: "12:00:00".to_string(),
            upstream: "codex".to_string(),
            model: "gpt-x".to_string(),
            tier: None,
            method: Method::POST,
            path: "/codex/responses".to_string(),
            status,
            dns: Some(0.001),
            tcp: None,
            tls: None,
            body_len: 4_096,
            wire_len,
            coding: Coding::Zstd,
            upload: None,
            tcp_stats: None,
            ttfb: 0.5,
            received: 0,
            received_wire: 0,
            received_agent: 0,
            upstream_encoding: "identity".to_string(),
            agent_encoding: None,
            download: None,
            max_gap: None,
            stream_timing: None,
            complete: status < 500,
            usage: None,
            flight: None,
        };
        let mut board = Board::new();
        board.recorded = true;
        board.observe(&Event::Request(Arc::new(record(502, 0))));
        board.observe(&Event::Request(Arc::new(record(200, 1_024))));
        let view = &board.upstreams_tally["codex"];
        assert_eq!(view.requests, 2);
        assert_eq!(view.encoded_requests, 1);
        assert_eq!(view.upstream_errors, 1);
        assert_eq!(view.wire_bytes, 1_024);
        assert_eq!(view.coding, Coding::Zstd);

        for (coding, wire_len, expected) in [
            (Coding::Dcz, 256, "zstd+dcz"),
            (Coding::Gzip, 0, "zstd+dcz"),
            (Coding::Gzip, 1_024, "gzip"),
            (Coding::Dcz, 256, "zstd+dcz"),
            (Coding::Zstd, 1_024, "zstd"),
            (Coding::None, 4_096, "identity"),
        ] {
            let mut request = record(if wire_len == 0 { 502 } else { 200 }, wire_len);
            request.coding = coding;
            board.tally_upstream(&request);
            let view = &board.upstreams_tally["codex"];
            assert_eq!(coding_label(view.coding, view.dict), expected);
        }
    }

    #[test]
    fn a_catalog_fetch_is_a_get_of_models_under_any_mount() {
        assert!(catalog(&Method::GET, "/codex/models"));
        assert!(catalog(&Method::GET, "/v1/models?client_version=1"));
        assert!(!catalog(&Method::POST, "/v1/models"));
        assert!(!catalog(&Method::GET, "/v1/models/claude-x"));
        assert!(!catalog(&Method::GET, "/codex/responses"));
    }

    #[test]
    fn known_routes_are_shortened_and_the_query_never_shows() {
        assert_eq!(
            route(&Method::POST, "/v1/chat/completions?x=1"),
            ("POST ../completions".to_string(), true)
        );
        assert_eq!(
            route(&Method::GET, "/health"),
            ("GET /health".to_string(), false)
        );
        // An agent's turns through a mount, which is how Claude Code and
        // Codex arrive.
        assert_eq!(
            route(&Method::POST, "/anthropic/v1/messages?beta=true"),
            ("POST ../messages".to_string(), true)
        );
        assert_eq!(
            route(&Method::POST, "/codex/responses"),
            ("POST ../responses".to_string(), true)
        );
        // Antigravity (`agy`) Cloud Code and Gemini/Vertex generation turns.
        assert_eq!(
            route(&Method::POST, "/v1internal:streamGenerateContent?alt=sse"),
            ("POST ..:streamGenerateContent".to_string(), true)
        );
        assert_eq!(
            route(&Method::POST, "/agy/v1internal:generateContent"),
            ("POST ..:generateContent".to_string(), true)
        );
        assert_eq!(
            route(
                &Method::POST,
                "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
            ),
            ("POST ..:streamGenerateContent".to_string(), true)
        );
        assert_eq!(
            route(
                &Method::POST,
                "/v1/projects/p/locations/l/publishers/google/models/gemini-2.5-pro:generateContent"
            ),
            ("POST ..:generateContent".to_string(), true)
        );
        // A path that only starts like one, or the right path under the wrong
        // method, is spelled out.
        assert_eq!(
            route(&Method::POST, "/anthropic/v1/messages/count_tokens"),
            (
                "POST /anthropic/v1/messages/count_tokens".to_string(),
                false
            )
        );
        assert_eq!(
            route(&Method::GET, "/codex/responses"),
            ("GET /codex/responses".to_string(), false)
        );
        assert_eq!(
            route(&Method::GET, "/v1internal:streamGenerateContent"),
            ("GET /v1internal:streamGenerateContent".to_string(), false)
        );
        assert_eq!(
            route(&Method::POST, "/v1internal:writeTrajectoryAcls"),
            ("POST /v1internal:writeTrajectoryAcls".to_string(), false)
        );
        assert_eq!(
            route(&Method::POST, "/v1internal:fetchAvailableModels"),
            ("POST /v1internal:fetchAvailableModels".to_string(), false)
        );
        assert_eq!(
            route(&Method::POST, "/other/not-models:generateContent"),
            ("POST /other/not-models:generateContent".to_string(), false)
        );
        assert_eq!(coding_label(Coding::Zstd, true), "zstd+dcz");
        assert_eq!(coding_label(Coding::Dcz, true), "zstd+dcz");
        assert_eq!(coding_label(Coding::Gzip, true), "gzip");
        assert_eq!(coding_label(Coding::None, true), "identity");
    }

    #[test]
    fn background_lookups_cover_non_turn_requests_and_keep_inference_and_trouble_visible() {
        let mut record = RequestRecord {
            stamp: "12:00:00".to_string(),
            upstream: "agy".to_string(),
            model: String::new(),
            tier: None,
            method: Method::POST,
            path: "/v1internal:fetchAvailableModels?alt=json".to_string(),
            status: 200,
            dns: None,
            tcp: None,
            tls: None,
            body_len: 0,
            wire_len: 0,
            coding: Coding::None,
            upload: None,
            tcp_stats: None,
            ttfb: 0.1,
            received: 0,
            received_wire: 0,
            received_agent: 0,
            upstream_encoding: "identity".to_string(),
            agent_encoding: None,
            download: None,
            max_gap: None,
            stream_timing: None,
            complete: true,
            usage: None,
            flight: None,
        };
        for (method, path) in [
            (Method::GET, "/codex/models"),
            (Method::POST, "/v1internal:fetchAvailableModels?alt=json"),
            (Method::POST, "/v1internal:writeTrajectoryAcls"),
            (Method::GET, "/agy/v1internal/cascadeNuxes?alt=json"),
            (Method::POST, "/backend-api/codex/analytics-events/events"),
            (Method::GET, "/backend-api/wham/usage"),
            (Method::GET, "/backend-api/ps/plugins/installed"),
            (Method::POST, "/backend-api/ps/apps/batch"),
        ] {
            record.method = method;
            record.path = path.into();
            assert!(background_lookup(&record), "{path}");
            assert!(is_quiet(&record), "{path}");
        }

        // Non-2xx or cut background requests stay visible.
        for (status, complete) in [(302, true), (451, true), (502, false), (200, false)] {
            record.status = status;
            record.complete = complete;
            assert!(background_lookup(&record));
            assert!(!is_quiet(&record), "status={status} complete={complete}");
        }
        record.status = 200;
        record.complete = true;

        // Naming a model or reporting usage promotes any request out of background.
        record.model = "gemini-4-neon-high".into();
        assert!(!background_lookup(&record));
        assert!(!is_quiet(&record));
        record.model.clear();
        record.usage = Some(crate::usage::Usage::default());
        assert!(!background_lookup(&record));
        assert!(!is_quiet(&record));
        record.usage = None;

        // Inference routes are never treated as background even without a model.
        for path in [
            "/v1/messages",
            "/anthropic/v1/messages?beta=true",
            "/v1/chat/completions",
            "/chat/completions",
            "/codex/responses",
            "/v1internal:streamGenerateContent?alt=sse",
            "/v1beta/models/gemini-2.5-pro:generateContent",
        ] {
            record.method = Method::POST;
            record.path = path.into();
            assert!(!background_lookup(&record), "{path}");
            assert!(!is_quiet(&record), "{path}");
        }
    }

    #[test]
    fn background_disconnect_logs_match_only_non_inference_client_aborts() {
        for message in [
            "GET /backend-api/ps/plugins/tooling-state/turtle -> upstream=chatgpt reason=client_disconnect phase=response_headers elapsed=0.128s | agent left before the first byte",
            "GET /models -> 200 | upstream=codex reason=client_disconnect phase=response_body elapsed=4.862s",
            "GET /models?client_version=1 -> upstream=codex reason=client_disconnect phase=response_headers elapsed=4.999s | agent left before the first byte",
            "POST /backend-api/codex/analytics-events/events -> upstream=chatgpt reason=client_disconnect phase=response_headers elapsed=0.200s | agent left before the first byte",
            "POST /v1internal:retrieveUserQuotaSummary -> upstream=agy reason=client_disconnect phase=response_headers elapsed=0.161s | agent left before the first byte",
        ] {
            assert!(background_disconnect_log(Level::Info, message), "{message}");
            assert!(
                !background_disconnect_log(Level::Warning, message),
                "{message}"
            );
            assert!(
                !background_disconnect_log(Level::Error, message),
                "{message}"
            );
            assert!(is_quiet_event(&Event::Log {
                stamp: "12:00:00".into(),
                level: Level::Info,
                message: message.into(),
            }));
        }

        for visible in [
            "POST /responses -> 200 | upstream=codex reason=client_disconnect phase=response_body elapsed=12.000s",
            "POST /v1/messages -> upstream=anthropic reason=client_disconnect phase=response_headers elapsed=1.000s | agent left before the first byte",
            "POST /chat/completions -> 200 | upstream=kimi reason=client_disconnect phase=response_body elapsed=3.000s",
            "POST /v1internal:streamGenerateContent -> 200 | upstream=agy reason=client_disconnect phase=response_body elapsed=497.083s",
            "GET /backend-api/wham/settings/user -> 502 | upstream=chatgpt reason=upstream_disconnect phase=response_headers elapsed=0.925s",
            "GET /models -> 200 | upstream=codex reason=read_timeout phase=response_body elapsed=30.000s",
            "reloaded config",
        ] {
            assert!(
                !background_disconnect_log(Level::Info, visible),
                "{visible}"
            );
        }
    }

    #[test]
    fn replay_counts_body_terminations_once_for_each_upstream() {
        let mut board = Board::new();
        board.recorded = true;
        for tail in [
            "200 | upstream=codex reason=client_disconnect phase=response_body elapsed=2.000s",
            "upstream=other route reason=client_disconnect phase=response_headers elapsed=0.200s | agent left before the first byte",
            "200 | upstream=other route reason=upstream_disconnect phase=response_body elapsed=1.000s",
            "200 | upstream=codex reason=read_timeout phase=response_body elapsed=1.000s",
            "200 | upstream=codex reason=upstream_error phase=response_body elapsed=1.000s",
            "200 | upstream=codex reason=decode_error phase=response_body elapsed=1.000s",
            // A local encode failure is unrelated to the upstream. The
            // request record already counts 5xx and header failures.
            "200 | upstream=codex reason=encode_error phase=response_body elapsed=1.000s",
            "502 | upstream=codex reason=upstream_error phase=response_body elapsed=1.000s",
            "502 | upstream=codex reason=upstream_error phase=response_headers elapsed=1.000s",
        ] {
            board.tally_line(&format!("POST /responses -> {tail}"));
        }
        board.tick_recorded(&watch::Window::default());
        assert_eq!(board.totals.aborts, 2);
        assert_eq!(board.totals.upstream_errors, 4);
        assert_eq!(board.upstreams_tally["codex"].client_aborts, 1);
        assert_eq!(board.upstreams_tally["codex"].upstream_errors, 3);
        assert_eq!(board.upstreams_tally["other route"].upstream_errors, 1);
        assert_eq!(board.upstreams_tally["other route"].client_aborts, 1);
    }

    #[test]
    fn rolling_percentiles_use_the_same_nearest_rank_as_recorded_reports() {
        let mut samples = VecDeque::from([9.0, 1.0]);
        assert_eq!(percentile(&samples, 0.5), Some(1.0));
        // Rank ceil(12 × 0.95) is the maximum, even for a single outlier.
        samples.resize(12, 1.0);
        assert_eq!(percentile(&samples, 0.95), Some(9.0));
        assert_eq!(percentile(&samples, 0.0), Some(1.0));
        assert_eq!(percentile(&samples, 1.0), Some(9.0));
    }

    #[test]
    fn tally_line_matches_both_retry_wordings_and_percentile_tolerates_nan() {
        let mut board = Board::new();
        board.recorded = true;
        for msg in [
            "415 for zstd: resending identity",
            "model-a: upstream rejected zstd with 415 — retrying identity once",
        ] {
            board.observe(&Event::Log {
                stamp: "00:00:00".into(),
                level: crate::logfmt::Level::Warning,
                message: msg.into(),
            });
        }
        board.tick_recorded(&watch::Window::default());
        assert_eq!(board.totals.retried_identity, 2);

        assert_eq!(
            percentile(&VecDeque::from([f64::NAN, f64::INFINITY]), 0.5),
            None
        );
        assert_eq!(
            percentile(&VecDeque::from([3.0, f64::NAN, 1.0, 2.0]), 0.5),
            Some(2.0)
        );
    }

    #[tokio::test]
    async fn tick_deduplicates_idle_conns_across_same_origin_routes() {
        use bytes::Bytes;
        use http::{Request, Response, StatusCode};
        use http_body_util::{BodyExt, Full};
        use portway_core::{CodingPreference, ForwarderConfig, relay::OutBody, server};
        use std::sync::Arc;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(server::serve_with(listener, Arc::default(), |_| async {
            Response::builder()
                .status(StatusCode::OK)
                .body(OutBody::fixed(Bytes::from_static(b"ok")))
                .unwrap()
        }));

        let config = ForwarderConfig {
            coding: CodingPreference::Off,
            ..ForwarderConfig::default()
        };
        let router = Router::build(
            &config,
            &[
                ("anthropic".into(), format!("{base}/anthropic")),
                ("codex".into(), format!("{base}/codex")),
                ("chatgpt".into(), format!("{base}/chatgpt")),
            ],
            &[],
            None,
        )
        .unwrap();

        let response = Arc::clone(&router)
            .handle(
                Request::get("/anthropic/ping")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.into_body().collect().await.unwrap();

        let mut board = Board::new();
        board.tick(&router);
        assert_eq!(board.models.len(), 3);
        assert!(board.models.iter().all(|row| row.view.idle_conns == 1));
        assert_eq!(board.totals.idle_conns, 1);

        server.abort();
    }

    #[test]
    fn decode_rate_uses_measured_progress_or_full_span_estimates() {
        use crate::telemetry::{StreamTiming, TokenProgress};
        use crate::usage::Usage;

        let base = RequestRecord {
            stamp: "12:00:00".into(),
            upstream: "anthropic".into(),
            model: "model-a".into(),
            tier: None,
            method: Method::POST,
            path: "/anthropic/v1/messages".into(),
            status: 200,
            dns: None,
            tcp: None,
            tls: None,
            body_len: 1000,
            wire_len: 500,
            coding: Coding::Zstd,
            upload: Some(0.01),
            tcp_stats: None,
            ttfb: 1.2,
            received: 4000,
            received_wire: 1000,
            received_agent: 0,
            upstream_encoding: "zstd".into(),
            agent_encoding: None,
            download: Some(10.0),
            max_gap: Some(0.2),
            stream_timing: None,
            complete: true,
            usage: Some(Usage {
                prompt: 10_000,
                completion: 300,
                ..Usage::default()
            }),
            flight: None,
        };
        assert_eq!(
            decode_rate(&base),
            None,
            "old rows and buffered responses have no stream clock"
        );
        let with_stream = |stream: StreamTiming| RequestRecord {
            stream_timing: Some(stream),
            ..base.clone()
        };
        let estimate = |span| StreamTiming {
            span,
            max_gap: 0.0,
            chunks: 0,
            token_progress: None,
        };
        let measured = with_stream(estimate(1.5));
        assert_eq!(
            decode_rate(&measured),
            Some(DecodeRate {
                tok_s: 200.0,
                approx: true
            })
        );
        // Short spans still yield an estimate over the full span.
        assert_eq!(
            decode_rate(&with_stream(estimate(0.5))),
            Some(DecodeRate {
                tok_s: 600.0,
                approx: true
            })
        );
        for span in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(decode_rate(&with_stream(estimate(span))), None);
        }

        // Measured progress wins over the span estimate.
        let progress = |start_at, start_tokens, end_at, end_tokens| StreamTiming {
            span: 7.5,
            max_gap: 0.2,
            chunks: 12,
            token_progress: Some(TokenProgress {
                start_at,
                start_tokens,
                end_at,
                end_tokens,
            }),
        };
        assert_eq!(
            decode_rate(&with_stream(progress(1.0, 100, 1.5, 300))),
            Some(DecodeRate {
                tok_s: 400.0,
                approx: false
            })
        );
        // A stream needs a positive span even when token progress exists.
        let mut no_span = progress(1.0, 100, 1.5, 300);
        no_span.span = 0.0;
        assert_eq!(decode_rate(&with_stream(no_span)), None);
        // A replay may contain an earlier maximum or stale partial count.
        // Invalid progress falls back to the span estimate.
        for bad in [
            progress(1.0, 100, 1.5, 400),
            progress(1.0, 100, 1.5, 200),
            progress(1.0, 100, 1.0, 300),
            progress(1.0, 300, 1.5, 300),
            progress(1.0, 350, 1.5, 300),
            progress(1.5, 100, 1.0, 300),
            progress(-0.1, 100, 1.0, 300),
            progress(1.0, 100, f64::NAN, 300),
            progress(f64::NAN, 100, 1.5, 300),
            progress(1.0, 100, f64::INFINITY, 300),
            progress(0.0, 0, 1.5, 0),
        ] {
            let mut stream = bad;
            stream.span = 1.5;
            let rate = decode_rate(&with_stream(stream)).unwrap();
            assert!(rate.approx);
            assert_eq!(rate.tok_s, 200.0);
        }
        // Both progress and span invalid: nothing to report.
        let mut both_bad = progress(1.0, 100, 1.0, 300);
        both_bad.span = f64::NAN;
        assert_eq!(decode_rate(&with_stream(both_bad)), None);

        for invalid in [
            RequestRecord {
                complete: false,
                ..measured.clone()
            },
            RequestRecord {
                method: Method::GET,
                ..measured.clone()
            },
            RequestRecord {
                status: 502,
                ..measured.clone()
            },
            RequestRecord {
                usage: None,
                ..measured.clone()
            },
        ] {
            assert_eq!(decode_rate(&invalid), None);
        }
        for completion in [0, 1] {
            let mut tiny = measured.clone();
            tiny.usage.as_mut().unwrap().completion = completion;
            assert_eq!(decode_rate(&tiny), None);
        }
        // Gemini generateContent responses are not streamed, so they carry no
        // stream timing to measure from.
        for resource in [
            "/agy/v1internal",
            "/v1beta/models/model-a",
            "/v1/projects/p/locations/l/publishers/google/models/model-a",
            "/v1/projects/p/locations/l/endpoints/123",
            "/v1/endpoints/123",
        ] {
            let mut record = measured.clone();
            record.stream_timing = None;
            record.path = format!("{resource}:generateContent?alt=json");
            assert_eq!(decode_rate(&record), None, "{resource}");
            record.path = format!("{resource}:streamGenerateContent?alt=sse");
            record.stream_timing = Some(estimate(1.5));
            assert_eq!(
                decode_rate(&record),
                Some(DecodeRate {
                    tok_s: 200.0,
                    approx: true
                }),
                "{resource}"
            );
        }
    }
}
