//! The console's one reader of the telemetry channel.
//!
//! A thread of its own, like the terminal dashboard's render loop: it numbers
//! and serializes every event once, keeps the backlog pages resume from,
//! folds events and the 250ms counter sample into the same `Board` the
//! terminal draws, and broadcasts what changed to every open stream. Pages
//! never touch the board directly; they get frames, or a snapshot built under
//! the one lock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::board::Board;
use crate::control::RouterCell;
use crate::flights::{FlightView, Phase};
use crate::logfmt;
use crate::router::Router;
use crate::telemetry::TimedEvent;
use crate::watch;
use crate::web::api;
use crate::web::ring::{self, Gap, Ring};

/// The counter sample, and the fastest the in-flight list is re-sent.
const TICK: Duration = Duration::from_millis(250);
/// How often the HUD numbers go out.
const FRAME: Duration = Duration::from_secs(1);
/// Frames a slow page may fall behind by before it is told to start over.
const BACKLOG: usize = 4096;
/// Events a snapshot carries; older ones are a `/api/events` away.
pub const SNAPSHOT_EVENTS: usize = 1000;
/// Traffic buckets a tick carries: the newest is still filling, so the page
/// overwrites the seconds it already has.
const TRAFFIC_TAIL: usize = 5;

/// Where the numbers come from: this process's own router, or another
/// forwarder's database window.
pub enum Feed {
    Live(RouterCell),
    Recorded(Arc<Mutex<watch::Window>>),
}

/// One server-sent event, serialized once for every page.
#[derive(Clone, Debug)]
pub enum Frame {
    Event { seq: u64, json: Arc<str> },
    Tick(Arc<str>),
    Flights(Arc<str>),
    Control(Arc<str>),
}

/// Serialized events with their sequence numbers, oldest first.
pub type Backlog = Vec<(u64, Arc<str>)>;

struct Inner {
    board: Board,
    ring: Ring,
    generation: u64,
    /// The router the last sample read; a different one is a reload.
    router: Option<Arc<Router>>,
    /// Last flight state common to every subscriber.
    flights_sent: Option<(usize, Vec<Signature>)>,
}

impl Inner {
    /// Recorded feeds have no router and therefore no live flight list.
    fn flights(&self) -> Option<(usize, Vec<FlightView>)> {
        self.router
            .as_ref()
            .map(|router| router.telemetry().flights().oldest(api::FLIGHTS_SHOWN))
    }
}

pub struct Shared {
    inner: Mutex<Inner>,
    frames: broadcast::Sender<Frame>,
    stop: AtomicBool,
    feed: Feed,
    aliases: crate::aliases::Shared,
}

impl Shared {
    fn new(feed: Feed, aliases: crate::aliases::Shared) -> Self {
        let mut board = Board::new();
        board.recorded = matches!(feed, Feed::Recorded(_));
        let (frames, _) = broadcast::channel(BACKLOG);
        Self {
            inner: Mutex::new(Inner {
                board,
                ring: Ring::new(ring::CAPACITY),
                generation: 0,
                router: None,
                flights_sent: None,
            }),
            frames,
            stop: AtomicBool::new(false),
            feed,
            aliases,
        }
    }

    /// Subscribe, read the backlog, and snapshot in-flight requests under one
    /// lock so every event after `after` and every subsequent flights update
    /// arrives in order.
    pub fn resume(
        &self,
        after: u64,
    ) -> Result<(broadcast::Receiver<Frame>, Backlog, Option<String>), Gap> {
        let mut inner = self.inner.lock().expect("web board");
        let backlog = inner.ring.after(after)?;
        let receiver = self.frames.subscribe();
        // A new page may see a short-lived request between periodic samples.
        // The next sample must reach it even if older pages saw no change.
        inner.flights_sent = None;
        let flights = inner
            .flights()
            .map(|(total, views)| api::flights(logfmt::epoch(), total, &views).to_string());
        Ok((receiver, backlog, flights))
    }

    /// Up to `limit` events before `seq`, and the oldest one still held.
    pub fn before(&self, seq: u64, limit: usize) -> (Vec<Arc<str>>, u64) {
        let inner = self.inner.lock().expect("web board");
        (inner.ring.before(seq, limit), inner.ring.oldest())
    }

    pub fn announce(&self, control: Value) {
        let _ = self
            .frames
            .send(Frame::Control(Arc::from(control.to_string())));
    }

    pub fn has_subscribers(&self) -> bool {
        self.frames.receiver_count() > 0
    }

    /// Read the router only after locking the board so a periodic sample
    /// cannot restore a router that a concurrent snapshot already replaced.
    /// A reload in progress leaves the last published sample usable.
    fn sample_live(&self, inner: &mut Inner, cell: &RouterCell, periodic: bool) {
        let router = cell.try_read().map(|state| Arc::clone(&state.router)).ok();
        let Some(router) = router.or_else(|| inner.router.clone()) else {
            return;
        };
        let changed = inner
            .router
            .as_ref()
            .is_none_or(|last| !Arc::ptr_eq(last, &router));
        if !periodic && !changed {
            return;
        }
        inner.board.tick(&router);
        if changed && inner.router.is_some() {
            inner.generation += 1;
            self.announce(json!({
                "event": "reloaded",
                "generation": inner.generation,
                "coding": crate::board::configured_coding(&router),
                "routes": router.routes().len(),
            }));
        }
        inner.router = Some(router);
    }

    /// Everything a page needs to draw its first frame. `header` is fixed at
    /// start and completed here with what moves.
    pub fn snapshot(&self, mut header: Value) -> String {
        let (body, events) = {
            let mut inner = self.inner.lock().expect("web board");
            // A reload may have completed since the last sample. Keep coding,
            // model counters and generation together even for that first read.
            if let Feed::Live(cell) = &self.feed {
                self.sample_live(&mut inner, cell, false);
            }
            header["coding"] = json!(
                inner
                    .router
                    .as_deref()
                    .map(crate::board::configured_coding)
                    .unwrap_or_default()
            );
            let board = &inner.board;
            header["uptime_s"] = json!(uptime(board));
            let flights = inner
                .flights()
                .map(|(total, views)| api::flights(logfmt::epoch(), total, &views));
            let body = json!({
                "header": header,
                "model_aliases": &*self.aliases.get(),
                "seq": inner.ring.newest(),
                "oldest": inner.ring.oldest(),
                "generation": inner.generation,
                "totals": api::totals(board),
                "counts": api::counts(board),
                "latency": api::latency(board),
                "models": api::models(board),
                "bars": api::bars(board, crate::board::BARS),
                "bars_total": board.bars_pushed,
                "traffic": api::traffic(board, crate::board::TRAFFIC_SECONDS),
                "coverage": board.coverage.map(|coverage| coverage.as_secs_f64()),
                "flights": flights,
            });
            (body, inner.ring.tail(SNAPSHOT_EVENTS))
        };
        // The events are already JSON; splice them in rather than parse them
        // back just to write them out again.
        let body = body.to_string();
        let mut out = String::with_capacity(
            body.len() + events.iter().map(|e| e.len() + 1).sum::<usize>() + 16,
        );
        out.push_str("{\"events\":[");
        for (index, event) in events.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(event);
        }
        out.push_str("],");
        out.push_str(&body[1..]);
        out
    }
}

/// The live process knows its own uptime; a window only how far back it reaches.
fn uptime(board: &Board) -> f64 {
    match board.coverage {
        Some(coverage) => coverage.as_secs_f64(),
        None => board.started.elapsed().as_secs_f64(),
    }
}

pub struct Handle {
    pub shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Handle {
    pub fn shutdown(mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn spawn(
    feed: Feed,
    events: Receiver<TimedEvent>,
    aliases: crate::aliases::Shared,
) -> std::io::Result<Handle> {
    let recorded = matches!(feed, Feed::Recorded(_));
    let shared = Arc::new(Shared::new(feed, aliases));
    // Whatever is already queued — an attached console starts with an hour of
    // it — and a first sample are in place before the first page asks.
    for event in events.try_iter().take(if recorded {
        usize::MAX
    } else {
        crate::telemetry::VIEWER_BATCH
    }) {
        push(&shared, event);
    }
    sample(&shared);
    let thread = std::thread::Builder::new()
        .name("web-board".to_string())
        .spawn({
            let shared = Arc::clone(&shared);
            move || run(&shared, &events)
        })?;
    Ok(Handle {
        shared,
        thread: Some(thread),
    })
}

fn run(shared: &Shared, events: &Receiver<TimedEvent>) {
    let mut last_sample = Instant::now();
    let mut last_frame = Instant::now();
    let mut bars_sent = shared.inner.lock().expect("web board").board.bars_pushed;
    while !shared.stop.load(Ordering::Acquire) {
        match events.recv_timeout(TICK.saturating_sub(last_sample.elapsed())) {
            Ok(event) => {
                push(shared, event);
                for event in events.try_iter().take(crate::telemetry::VIEWER_BATCH - 1) {
                    push(shared, event);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // Every sender is gone: nothing more will arrive, but the counters
            // still move.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(TICK),
        }
        if last_sample.elapsed() < TICK {
            continue;
        }
        last_sample = Instant::now();
        sample(shared);
        send_flights(shared);
        if last_frame.elapsed() >= FRAME {
            last_frame = Instant::now();
            send_tick(shared, &mut bars_sent);
        }
    }
}

/// Number, serialize and fold one event, then hand it to the open streams.
fn push(shared: &Shared, TimedEvent { ts, event }: TimedEvent) {
    let (seq, json) = {
        let mut inner = shared.inner.lock().expect("web board");
        let seq = inner.ring.newest() + 1;
        let json: Arc<str> = Arc::from(api::event(seq, ts, &event).to_string());
        inner.board.observe(&event);
        inner.ring.push(seq, Arc::clone(&json));
        (seq, json)
    };
    let _ = shared.frames.send(Frame::Event { seq, json });
}

/// The 250ms counter sample. A router that is not the one sampled last is a
/// reload: its per-model counters start over, and the pages are told so.
fn sample(shared: &Shared) {
    match &shared.feed {
        Feed::Live(cell) => {
            let mut inner = shared.inner.lock().expect("web board");
            shared.sample_live(&mut inner, cell, true);
        }
        Feed::Recorded(window) => {
            let window = window.lock().unwrap_or_else(|e| e.into_inner()).clone();
            shared
                .inner
                .lock()
                .expect("web board")
                .board
                .tick_recorded(&window);
        }
    }
}

/// What makes an in-flight list worth re-sending: ages move on their own and
/// the page advances them from `at_unix`.
type Signature = (u64, Phase, Option<u16>, [u64; 3], u32, u64);

fn signature(view: &FlightView) -> Signature {
    (
        view.id,
        view.phase,
        view.status,
        [view.received, view.received_wire, view.received_agent],
        view.retries,
        view.wire_len,
    )
}

fn send_flights(shared: &Shared) {
    if matches!(shared.feed, Feed::Recorded(_)) || !shared.has_subscribers() {
        return;
    }
    // Serialize sampling and publication with resume, so a late broadcast
    // cannot overwrite a newer flight snapshot on a freshly opened stream.
    let mut inner = shared.inner.lock().expect("web board");
    let Some((total, views)) = inner.flights() else {
        return;
    };
    let now = (total, views.iter().map(signature).collect());
    if inner.flights_sent.as_ref() == Some(&now) {
        return;
    }
    let frame = api::flights(logfmt::epoch(), total, &views).to_string();
    inner.flights_sent = Some(now);
    let _ = shared.frames.send(Frame::Flights(Arc::from(frame)));
}

fn send_tick(shared: &Shared, bars_sent: &mut u64) {
    // A snapshot can now also publish a reload. Serialize the broadcast
    // with it so a tick for an older generation cannot follow that notice.
    let inner = shared.inner.lock().expect("web board");
    let frame = {
        let board = &inner.board;
        let fresh = (board.bars_pushed - *bars_sent).min(board.bars.len() as u64);
        *bars_sent = board.bars_pushed;
        json!({
            "uptime_s": uptime(board),
            "coverage": board.coverage.map(|coverage| coverage.as_secs_f64()),
            "totals": api::totals(board),
            "counts": api::counts(board),
            "latency": api::latency(board),
            "models": api::models(board),
            "bars_push": api::bars(board, fresh as usize),
            "bars_total": board.bars_pushed,
            "traffic_tail": api::traffic(board, TRAFFIC_TAIL),
            "generation": inner.generation,
            "coding": inner.router.as_deref().map(crate::board::configured_coding),
            "model_aliases": &*shared.aliases.get(),
        })
    };
    let _ = shared
        .frames
        .send(Frame::Tick(Arc::from(frame.to_string())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloads_publish_the_new_coding_to_current_and_late_subscribers() {
        let make = |coding| {
            let config = portway_core::ForwarderConfig {
                coding,
                ..Default::default()
            };
            Router::single(&config, "http://example.test", None).unwrap()
        };
        let cell = crate::control::cell(&make(portway_core::CodingPreference::Auto), None);
        let shared = Shared::new(Feed::Live(Arc::clone(&cell)), Default::default());
        sample(&shared);
        let (mut current, _, _) = shared.resume(0).unwrap();
        cell.try_write().unwrap().router = make(portway_core::CodingPreference::Off);
        // A snapshot may run before the next periodic sample. A subscriber
        // joining afterwards misses the notice and trusts this generation.
        let snapshot: Value = serde_json::from_str(&shared.snapshot(json!({}))).unwrap();
        assert_eq!(snapshot["header"]["coding"], "off");
        assert_eq!(snapshot["generation"], 1);
        sample(&shared);
        let Frame::Control(frame) = current.try_recv().unwrap() else {
            panic!("expected a reload notice")
        };
        let notice: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(notice["coding"], "off");
        assert_eq!(notice["generation"], snapshot["generation"]);
        assert!(current.try_recv().is_err(), "duplicate reload notice");

        let (mut late, _, _) = shared.resume(0).unwrap();
        let mut bars_sent = 0;
        send_tick(&shared, &mut bars_sent);
        let Frame::Tick(frame) = late.try_recv().unwrap() else {
            panic!("expected a tick")
        };
        let tick: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(tick["generation"], notice["generation"]);
        assert_eq!(tick["coding"], "off");

        // The opposite ordering used to expose the stale header with the
        // generation of a reload sampled before snapshot serialization.
        let stale = snapshot["header"].clone();
        let next = make(portway_core::CodingPreference::Zstd);
        let coding = crate::board::configured_coding(&next);
        cell.try_write().unwrap().router = next;
        sample(&shared);
        let fresh: Value = serde_json::from_str(&shared.snapshot(stale)).unwrap();
        assert_eq!(fresh["generation"], 2);
        assert_eq!(fresh["header"]["coding"], coding);
    }

    #[test]
    fn a_flight_broadcast_includes_progress_on_either_wire() {
        let flights = crate::flights::Flights::default();
        let request = flights.begin("upstream", "", &http::Method::GET, "/", 0);
        request.progress(100, 50, 20);
        let first = signature(&request.view());
        request.progress(100, 60, 20);
        let second = signature(&request.view());
        assert_ne!(first, second);
        request.progress(100, 60, 30);
        assert_ne!(second, signature(&request.view()));
    }

    #[test]
    fn a_change_outside_the_visible_flights_still_updates_the_total() {
        let router = Router::single(&Default::default(), "http://example.test", None).unwrap();
        let shared = Shared::new(
            Feed::Live(crate::control::cell(&router, None)),
            Default::default(),
        );
        sample(&shared);
        let flights = router.telemetry().flights();
        let begin = || flights.begin("upstream", "", &http::Method::GET, "/", 0);
        for _ in 0..api::FLIGHTS_SHOWN {
            begin();
        }
        let (mut receiver, _, _) = shared.resume(0).unwrap();
        send_flights(&shared);
        receiver.try_recv().unwrap();

        begin();
        send_flights(&shared);
        let Frame::Flights(frame) = receiver.try_recv().unwrap() else {
            panic!("expected an updated flight count")
        };
        let data: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(data["list"].as_array().unwrap().len(), api::FLIGHTS_SHOWN);
        assert_eq!(data["total"], api::FLIGHTS_SHOWN + 1);
        assert_eq!(data["more"], 1);
    }

    #[test]
    fn a_flight_seen_only_on_resume_is_cleared_by_the_next_sample() {
        let router = Router::single(&Default::default(), "http://example.test", None).unwrap();
        let shared = Shared::new(
            Feed::Live(crate::control::cell(&router, None)),
            Default::default(),
        );
        sample(&shared);
        let (_first, _, _) = shared.resume(0).unwrap();
        send_flights(&shared);
        let flights = router.telemetry().flights();
        let request = flights.begin("upstream", "", &http::Method::GET, "/", 0);
        let (mut resumed, _, initial) = shared.resume(0).unwrap();
        let initial: Value = serde_json::from_str(&initial.unwrap()).unwrap();
        assert_eq!(initial["total"], 1);
        // A cancellation before headers can end without a request record.
        flights.end(request.id());
        send_flights(&shared);
        let Frame::Flights(frame) = resumed.try_recv().unwrap() else {
            panic!("expected an updated flight list")
        };
        assert_eq!(serde_json::from_str::<Value>(&frame).unwrap()["total"], 0);
        send_flights(&shared);
        assert!(resumed.try_recv().is_err(), "no duplicate unchanged frame");
    }
}
