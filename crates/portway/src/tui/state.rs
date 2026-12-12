//! Everything the dashboard shows, with no terminal in sight.
//!
//! Fed by two sources: the telemetry channel (one entry per request or log
//! record) and a 250ms sample — of the per-model counters `/__portway/stats`
//! serves when this process owns the forwarder, or of another forwarder's
//! window when it does not. Cumulative totals come from the counters rather
//! than from summing events, so the HUD and the JSON can never disagree; a
//! window has no counters but the events it replayed, and adds those up
//! instead.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::ops::{Deref, DerefMut};

use crate::board::{self, Board, push_capped};
pub use crate::board::{
    BARS, ModelRow, SAMPLES, SCALES, Series, TRAFFIC_SECONDS, Totals, Traffic, mean, percentile,
};
use crate::flights::FlightView;
use crate::logfmt::{self, Level};
use crate::router::Router;
use crate::spend;
use crate::telemetry::{Event, RequestRecord};
use crate::tui::theme::{TERMINAL, Theme};

/// Event pane backlog. ~10k lines is minutes of a busy agent session and a
/// couple of MB at worst.
pub const EVENT_CAPACITY: usize = 10_000;
/// How often the usage screen reads the day back. Its query is a fresh
/// connection and a scan of everything since local midnight, so it is nothing
/// like the 250ms sample the counters are.
pub const USAGE_REFRESH: Duration = Duration::from_secs(5);

/// One field a request line can carry, in the order the line draws them.
///
/// The set is what `--event-columns` names, what the picker toggles and what
/// the settings file remembers; the order itself is the layout's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Column {
    /// Local `HH:MM:SS` of the moment the relay ended.
    Time,
    /// The status the agent was answered with.
    Status,
    /// One cell, glued to its neighbours: `✂` when the relay ended before the
    /// upstream body did, nothing otherwise.
    Cut,
    Model,
    /// The route, with the `.` that marks a fresh dial glued to it.
    Route,
    /// Body as sent and as it went out, the ratio when it was compressed, and
    /// how long the upload took.
    Sizes,
    Ttfb,
    /// Response bytes and how long the body took.
    Down,
    /// Output tokens per second between the first and last upstream stream chunks.
    Decode,
    /// The counts the engine reported for the answer, the share of the prompt
    /// a prefix cache read, and what the turn wrote to that cache. Last, so a
    /// narrow pane cuts the counts before it cuts the sizes and times.
    Tokens,
}

/// Every column, in draw order.
pub const COLUMNS: [Column; 10] = [
    Column::Time,
    Column::Status,
    Column::Cut,
    Column::Model,
    Column::Route,
    Column::Sizes,
    Column::Ttfb,
    Column::Down,
    Column::Decode,
    Column::Tokens,
];

impl Column {
    pub fn name(self) -> &'static str {
        match self {
            Column::Time => "time",
            Column::Status => "status",
            Column::Cut => "cut",
            Column::Model => "model",
            Column::Route => "route",
            Column::Sizes => "sizes",
            Column::Ttfb => "ttfb",
            Column::Down => "down",
            Column::Decode => "decode",
            Column::Tokens => "tokens",
        }
    }

    /// What the picker says beside the name.
    pub fn note(self) -> &'static str {
        match self {
            Column::Time => "when the relay ended",
            Column::Status => "the code the agent got",
            Column::Cut => "one cell: ✂ on a cut relay",
            Column::Model => "the model the turn named, or the upstream when none",
            Column::Route => "method and path, + . on a fresh dial",
            Column::Sizes => "raw → wire, ratio, upload time",
            Column::Ttfb => "first byte of the answer",
            Column::Down => "decoded → wire, ratio, download time",
            Column::Decode => "output decode speed (tok/s)",
            Column::Tokens => "in → out, % cached, cache written",
        }
    }

    pub fn from_name(name: &str) -> Option<Column> {
        COLUMNS.into_iter().find(|column| column.name() == name)
    }
}

/// How wide the event pane draws the two cells that hold a name rather than a
/// number. Every other cell has a width of its own; these two are as wide as
/// the longest name the pane has shown, so the columns after them line up.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct EventWidths {
    pub model: u16,
    pub route: u16,
}

impl EventWidths {
    /// Wide enough for both: a width only ever grows, so a long name scrolling
    /// out of the pane does not shift every line back.
    pub fn grown(self, other: EventWidths) -> EventWidths {
        EventWidths {
            model: self.model.max(other.model),
            route: self.route.max(other.route),
        }
    }
}

/// Which fields a request line carries. A set rather than a sequence — the
/// order is the layout's — so it is one word wide and copying it is free.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Columns(u16);

impl Columns {
    /// Every field: what a line carries until something says otherwise.
    pub const ALL: Columns = Columns((1 << COLUMNS.len()) - 1);

    pub fn contains(self, column: Column) -> bool {
        self.0 & (1 << column as u16) != 0
    }

    pub fn insert(&mut self, column: Column) {
        self.0 |= 1 << column as u16;
    }

    pub fn toggle(&mut self, column: Column) {
        self.0 ^= 1 << column as u16;
    }

    /// The names of what is on, in draw order: what the settings file holds.
    pub fn names(self) -> String {
        COLUMNS
            .into_iter()
            .filter(|column| self.contains(*column))
            .map(Column::name)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// A comma-separated list, the way the flag and the settings file write
    /// one. Unknown names are an error: a typo must not silently drop a field.
    pub fn parse(list: &str) -> Result<Columns, String> {
        let mut columns = Columns(0);
        for name in list
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let column = Column::from_name(name)
                .ok_or_else(|| format!("unknown column {name:?}: {}", Columns::ALL.names()))?;
            columns.0 |= 1 << column as u16;
        }
        Ok(columns)
    }
}

pub enum Entry {
    Log {
        stamp: String,
        level: Level,
        message: String,
    },
    Request(Arc<RequestRecord>),
}

impl Entry {
    fn is_trouble(&self) -> bool {
        match self {
            Entry::Log { level, .. } => *level >= Level::Warning,
            Entry::Request(record) => record.status >= 400 || !record.complete,
        }
    }

    fn upstream(&self) -> Option<&str> {
        match self {
            Entry::Request(record) => Some(&record.upstream),
            Entry::Log { .. } => None,
        }
    }

    /// Quiet background requests (2xx complete non-turn lookups) and
    /// client-initiated disconnect INFO logs on non-inference routes still
    /// count toward traffic and abort totals.
    fn is_quiet(&self) -> bool {
        match self {
            Entry::Request(record) => board::is_quiet(record),
            Entry::Log { level, message, .. } => board::background_disconnect_log(*level, message),
        }
    }
}

/// Entries carry a monotonic sequence number so the viewport can stay anchored
/// to a line while the ring evicts older ones underneath it.
pub struct Row {
    pub seq: u64,
    pub entry: Entry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    /// 4xx/5xx, truncated streams, and WARNING or worse.
    Trouble,
    /// One route: a mount, a model, or the single upstream.
    Upstream(String),
}

impl Filter {
    pub fn label(&self) -> &str {
        match self {
            Filter::All => "all",
            Filter::Trouble => "trouble",
            Filter::Upstream(name) => name,
        }
    }

    fn accepts(&self, entry: &Entry, show_background: bool) -> bool {
        if !show_background && entry.is_quiet() {
            return false;
        }
        match self {
            Filter::All => true,
            Filter::Trouble => entry.is_trouble(),
            Filter::Upstream(name) => entry.upstream() == Some(name.as_str()),
        }
    }
}

pub struct State {
    pub remote: Option<crate::remote::wire::RemoteState>,
    pub prices: crate::config::Prices,
    pub aliases: Arc<crate::aliases::ModelAliases>,
    entries: VecDeque<Row>,
    /// Sequence numbers of the entries the current filter admits, in order.
    filtered: VecDeque<u64>,
    next_seq: u64,
    /// Last observed request per route, independent of event filters/eviction.
    model_recency: BTreeMap<String, u64>,
    pub filter: Filter,
    /// Whether quiet background requests and background disconnect logs appear
    /// in the event list (`b` toggles it).
    pub show_background: bool,
    /// Viewport pinned to the newest line. Any upward move leaves it.
    pub follow: bool,
    /// Highlighted line, and the line at the top of the viewport.
    cursor: u64,
    top: u64,
    /// Rows the event pane last had room for; scrolling needs it.
    pub viewport: usize,
    /// The widest names the event pane has drawn under the current filter,
    /// kept by the view between frames.
    pub event_widths: Cell<EventWidths>,
    pub detail: bool,
    pub detail_scroll: Cell<usize>,
    pub detail_scroll_max: Cell<usize>,
    pub help: bool,
    /// The column picker: which field is under the cursor while it is open.
    pub picker: bool,
    pub picker_at: usize,
    /// What a request line carries.
    pub columns: Columns,
    /// What everything is drawn in.
    pub theme: &'static Theme,
    /// The theme picker: which theme is under the cursor while it is open,
    /// and the one it was opened over, which closing without keeping puts
    /// back. The dashboard wears the theme under the cursor meanwhile.
    pub themes: bool,
    pub themes_at: usize,
    pub themes_kept: &'static Theme,
    /// Set by the first quit keystroke while requests are still in flight.
    pub confirm_quit: bool,
    pub show_charts: bool,
    pub scale: usize,
    /// The numbers: counters, samples and charts, shared with the web console.
    pub board: Board,
    /// Oldest first, sampled from the owning forwarder every 250ms.
    pub flights: Vec<FlightView>,
    /// False only when an attached viewer cannot obtain a current snapshot.
    pub flights_available: bool,
    /// The `f` dialog listing them, which holds the keyboard while it is up.
    pub flights_open: bool,
    /// The database the usage screen reads the day back out of. `None` leaves
    /// it with nothing to draw but the reason.
    pub db: Option<PathBuf>,
    /// The usage screen: up or down, what it is measuring, what the last read
    /// found, and when it happened.
    pub usage_open: bool,
    /// Viewport measurements are updated by the renderer, including on resize.
    pub usage_scroll: Cell<usize>,
    pub usage_scroll_max: Cell<usize>,
    pub usage_page_height: Cell<usize>,
    pub usage_range: spend::Range,
    /// Show the cache-write token count for this session, toggled with `w`.
    pub usage_written: bool,
    /// The rates popup, over the usage screen: what each upstream charges per
    /// million tokens, which is the one thing a per-row column has no room
    /// for beside the money it produced.
    pub usage_rates: bool,
    pub costs_scroll: Cell<usize>,
    pub costs_scroll_max: Cell<usize>,
    pub costs_page_height: Cell<usize>,
    pub usage: Option<spend::Table>,
    pub usage_error: Option<String>,
    pub usage_loading: bool,
    pub usage_request_id: u64,
    usage_read: Option<Instant>,
    usage_worker: Option<UsageWorker>,
}

/// Offloads local SQLite usage reads off the TUI render thread so large
/// databases never stall keyboard input.
pub(crate) struct UsageWorker {
    request: std::sync::mpsc::Sender<(u64, spend::Range)>,
    reply: std::sync::mpsc::Receiver<(u64, spend::Range, Result<spend::Table, String>)>,
}

impl UsageWorker {
    pub(crate) fn spawn(db: PathBuf, prices: crate::config::Prices) -> Self {
        let (req_tx, req_rx) = std::sync::mpsc::channel::<(u64, spend::Range)>();
        let (rep_tx, rep_rx) =
            std::sync::mpsc::channel::<(u64, spend::Range, Result<spend::Table, String>)>();
        let _ = std::thread::Builder::new()
            .name("tui-usage".to_string())
            .spawn(move || {
                while let Ok(mut pending) = req_rx.recv() {
                    // Collapse queued range changes so only the latest request runs.
                    while let Ok(newer) = req_rx.try_recv() {
                        pending = newer;
                    }
                    let (id, range) = pending;
                    let (since, until) = range.window(logfmt::epoch());
                    let result = spend::load(&db, since, until, &prices);
                    if rep_tx.send((id, range, result)).is_err() {
                        break;
                    }
                }
            });
        Self {
            request: req_tx,
            reply: rep_rx,
        }
    }
}

impl State {
    pub fn new() -> Self {
        State {
            remote: None,
            prices: Default::default(),
            aliases: Default::default(),
            entries: VecDeque::new(),
            filtered: VecDeque::new(),
            next_seq: 0,
            model_recency: BTreeMap::new(),
            filter: Filter::All,
            show_background: false,
            follow: true,
            cursor: 0,
            top: 0,
            viewport: 1,
            event_widths: Cell::new(EventWidths::default()),
            detail: false,
            detail_scroll: Cell::new(0),
            detail_scroll_max: Cell::new(0),
            help: false,
            picker: false,
            picker_at: 0,
            columns: Columns::ALL,
            theme: &TERMINAL,
            themes: false,
            themes_at: 0,
            themes_kept: &TERMINAL,
            confirm_quit: false,
            show_charts: true,
            scale: SCALES[0],
            board: Board::new(),
            flights: Vec::new(),
            flights_available: true,
            flights_open: false,
            db: None,
            usage_open: false,
            usage_scroll: Cell::new(0),
            usage_scroll_max: Cell::new(0),
            usage_page_height: Cell::new(1),
            usage_range: spend::Range::Today,
            usage_written: false,
            usage_rates: false,
            costs_scroll: Cell::new(0),
            costs_scroll_max: Cell::new(0),
            costs_page_height: Cell::new(1),
            usage: None,
            usage_error: None,
            usage_loading: false,
            usage_request_id: 0,
            usage_read: None,
            usage_worker: None,
        }
    }

    pub(crate) fn set_usage_worker(&mut self, worker: UsageWorker) {
        self.usage_worker = Some(worker);
    }

    pub(crate) fn poll_usage(&mut self) -> bool {
        let mut changed = false;
        while let Some(worker) = &self.usage_worker {
            let (id, range, result) = match worker.reply.try_recv() {
                Ok(reply) => reply,
                Err(std::sync::mpsc::TryRecvError::Disconnected)
                    if self.usage_open && self.usage_loading =>
                {
                    (
                        self.usage_request_id,
                        self.usage_range,
                        Err("usage worker stopped".to_string()),
                    )
                }
                Err(_) => break,
            };
            if !self.usage_open || range != self.usage_range || id != self.usage_request_id {
                continue;
            }
            self.usage_loading = false;
            self.usage_read = Some(Instant::now());
            match result {
                Ok(table) => {
                    self.usage = Some(table);
                    self.usage_error = None;
                }
                Err(message) => {
                    self.usage = None;
                    self.usage_rates = false;
                    self.usage_error = Some(message);
                }
            }
            changed = true;
        }
        changed
    }

    pub fn push(&mut self, event: Event) {
        if self.remote.is_none() {
            self.board.observe(&event);
        }
        let entry = match event {
            Event::Log {
                stamp,
                level,
                message,
            } => Entry::Log {
                stamp,
                level,
                message,
            },
            Event::Request(record) => {
                self.model_recency
                    .insert(record.upstream.clone(), self.next_seq);
                if let Some(id) = record.flight {
                    self.flights.retain(|flight| flight.id != id);
                }
                Entry::Request(record)
            }
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.filter.accepts(&entry, self.show_background) {
            push_capped(&mut self.filtered, seq, EVENT_CAPACITY);
        }
        if self.entries.len() == EVENT_CAPACITY {
            let evicted = self.entries.pop_front().map(|row| row.seq).unwrap_or(0);
            if self.filtered.front() == Some(&evicted) {
                self.filtered.pop_front();
            }
        }
        self.entries.push_back(Row { seq, entry });
        if self.detail && self.selected().is_none() {
            self.detail = false;
        }
    }

    /// Remote events populate the list only; counters and charts are absolute
    /// values from the console, not a second tally of its event backlog.
    pub fn apply_remote(&mut self, update: crate::remote::Update) {
        use crate::remote::{Update, wire};
        match update {
            Update::Snapshot(snapshot) => {
                self.aliases = Arc::new(snapshot.model_aliases.clone());
                self.entries.clear();
                self.filtered.clear();
                self.next_seq = 0;
                self.model_recency.clear();
                self.follow = true;
                self.cursor = 0;
                self.top = 0;
                self.detail = false;
                for event in snapshot.events {
                    self.push(event.into_event());
                }
                let remote = self.remote.as_mut().expect("remote feed");
                remote.seq = snapshot.seq;
                remote.generation = snapshot.generation;
                remote.coding = if snapshot.header.mode == "attached" {
                    "attached console".into()
                } else {
                    snapshot.header.coding
                };
                remote.uptime = snapshot.header.uptime_s;
                remote.sampled = Instant::now();
                remote.bars_total = snapshot.bars_total;
                remote.traffic(snapshot.traffic, true);
                self.board.bars = snapshot
                    .bars
                    .into_iter()
                    .rev()
                    .take(BARS)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                self.remote_metrics(snapshot.metrics);
                self.apply_remote(Update::Flights(snapshot.flights));
            }
            Update::Tick(tick) => {
                self.aliases = Arc::new(tick.model_aliases.clone());
                let remote = self.remote.as_mut().expect("remote feed");
                remote.uptime = tick.uptime_s;
                remote.sampled = Instant::now();
                wire::append_bars(
                    &mut self.board.bars,
                    remote.bars_total,
                    tick.bars_total,
                    tick.bars_push,
                );
                remote.bars_total = tick.bars_total;
                remote.traffic(tick.traffic_tail, false);
                self.remote_metrics(tick.metrics);
            }
            Update::Event(event) => {
                let remote = self.remote.as_mut().expect("remote feed");
                if event.seq <= remote.seq {
                    return;
                }
                remote.seq = event.seq;
                if let wire::EventData::Request(record) = &event.data
                    && let Some(id) = record.flight
                {
                    let before = remote.original_flights.len();
                    remote.original_flights.retain(|flight| flight.id != id);
                    if remote.original_flights.len() != before {
                        self.board.totals.in_flight = self.board.totals.in_flight.saturating_sub(1);
                    }
                }
                self.push(event.into_event());
            }
            Update::Flights(flights) => {
                self.flights_available = flights.is_some();
                if let Some(flights) = flights {
                    self.board.totals.in_flight = flights.total;
                    self.flights = flights
                        .list
                        .into_iter()
                        .take(crate::live::MAX_FLIGHTS)
                        .map(|flight| flight.0)
                        .collect();
                } else {
                    self.flights.clear();
                }
                let remote = self.remote.as_mut().expect("remote feed");
                remote.original_flights = self.flights.clone();
                remote.flights_at = Instant::now();
            }
            Update::Usage(request_id, range, result) => {
                if !self.usage_open
                    || range != self.usage_range
                    || request_id != self.usage_request_id
                {
                    return;
                }
                self.usage_loading = false;
                match result {
                    Ok(usage) => {
                        self.remote.as_mut().expect("remote feed").usage_title = Some(usage.title);
                        self.usage = Some(usage.table);
                        self.usage_error = None;
                    }
                    Err(error) => {
                        self.usage = None;
                        self.usage_rates = false;
                        self.usage_error = Some(error);
                    }
                }
            }
            Update::Connection(connected, message) => {
                let remote = self.remote.as_mut().expect("remote feed");
                remote.connected = connected;
                remote.message = message;
                if !connected {
                    remote.original_flights.clear();
                    self.flights.clear();
                    self.flights_available = false;
                }
            }
        }
    }

    fn remote_metrics(&mut self, metrics: crate::remote::wire::Metrics) {
        self.board.totals = metrics.totals;
        self.board.seen = metrics.counts.seen;
        self.board.ok = metrics.counts.ok;
        self.board.redirected = metrics.counts.redirected;
        self.board.client_errors = metrics.counts.client_errors;
        self.board.server_errors = metrics.counts.server_errors;
        self.board.reused = metrics.counts.reused;
        self.board.truncated = metrics.counts.truncated;
        self.board.coverage = metrics
            .coverage
            .and_then(|n| Duration::try_from_secs_f64(n).ok());
        let remote = self.remote.as_mut().expect("remote feed");
        remote.latency = metrics.latency;
        remote.statuses.clear();
        self.board.models = metrics
            .models
            .into_iter()
            .map(|model| {
                let status = model.status.clone();
                let row = model.into_row();
                remote.statuses.insert(row.name.clone(), status);
                row
            })
            .collect();
        self.board
            .traffic
            .load(&remote.traffic.iter().copied().collect::<Vec<_>>());
    }

    /// The server sends flight updates when progress changes. Ages advance
    /// from receipt using a monotonic clock, independent of clock skew.
    pub fn advance_remote(&mut self) {
        let Some(remote) = &self.remote else { return };
        if !remote.connected || !self.flights_available {
            return;
        }
        let elapsed = remote.flights_at.elapsed().as_secs_f64();
        self.flights = remote
            .original_flights
            .iter()
            .cloned()
            .map(|mut flight| {
                flight.age += elapsed;
                flight.idle += elapsed;
                flight
            })
            .collect();
    }

    pub fn tick(&mut self, router: &Router) {
        self.board.tick(router);
        self.flights = router.telemetry().flights().views();
        self.flights_available = true;
    }

    pub fn tick_recorded(&mut self, window: &crate::watch::Window) {
        self.board.tick_recorded(window);
        self.flights.clear();
    }

    /// DB records have no flight IDs. Replace the live list as a whole, also
    /// across server restarts, and leave every historical counter untouched.
    pub fn apply_live(&mut self, snapshot: Option<&crate::live::Snapshot>) {
        if let Some(aliases) = snapshot.and_then(|s| s.model_aliases.as_ref()) {
            self.aliases = Arc::new(aliases.clone());
        }
        self.flights_available = snapshot.is_some();
        self.flights = snapshot.map_or_else(Vec::new, |snapshot| snapshot.flights.clone());
        self.totals.in_flight = snapshot.map_or(0, |snapshot| snapshot.total);
        for model in &mut self.models {
            model.view.in_flight = snapshot
                .and_then(|snapshot| snapshot.upstreams.get(&model.name).copied())
                .unwrap_or(0);
        }
    }

    /// Keep the dashboard compact: active models first, then the most recent
    /// completed requests. Counters without retained events come last; unused
    /// configured routes do not occupy a row. Never reorder the full model
    /// list, which also drives event filtering and aggregate counters.
    pub fn recent_models(&self) -> Vec<&ModelRow> {
        let active = |row: &ModelRow| self.flights_available && row.view.in_flight > 0;
        let mut rows: Vec<_> = self
            .models
            .iter()
            .filter(|row| {
                active(row) || row.view.requests > 0 || self.model_recency.contains_key(&row.name)
            })
            .collect();
        rows.sort_by(|a, b| {
            active(b)
                .cmp(&active(a))
                .then_with(|| {
                    self.model_recency
                        .get(&b.name)
                        .cmp(&self.model_recency.get(&a.name))
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        rows.truncate(3);
        rows
    }

    // ----------------------------------------------------------- usage screen

    /// Put the usage screen up, reading the day in on the way.
    pub fn open_usage(&mut self) {
        self.usage_open = true;
        self.usage_scroll.set(0);
        self.read_usage();
    }

    pub fn scroll_usage(&self, delta: isize) {
        self.usage_scroll.set(
            self.usage_scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.usage_scroll_max.get()),
        );
    }

    pub fn scroll_costs(&self, delta: isize) {
        self.costs_scroll.set(
            self.costs_scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.costs_scroll_max.get()),
        );
    }

    pub fn page_usage(&self, delta: isize) {
        self.scroll_usage(delta * self.usage_page_height.get().max(1) as isize);
    }

    /// Put the dashboard back. What was read stays, so the next `u` draws a
    /// screenful at once and refreshes behind it; the popup does not, because
    /// it is a question that was asked of the screen it covers.
    pub fn close_usage(&mut self) {
        self.usage_open = false;
        self.usage_rates = false;
    }

    /// Re-read the day while the screen is up: the counts move as answers land,
    /// and a screen that quietly went stale is the one thing it must not be.
    pub fn refresh_usage(&mut self) {
        if self.remote.is_some() {
            return;
        }
        if !self.usage_open
            || self.usage_loading
            || self
                .usage_read
                .is_some_and(|at| at.elapsed() < USAGE_REFRESH)
        {
            return;
        }
        self.read_usage();
    }

    /// Move the usage screen's window a step and read it back at once: choosing a
    /// range is a question, and the answer should not wait for the next refresh.
    pub fn step_usage_range(&mut self, delta: isize) {
        self.usage_range = self.usage_range.step(delta);
        self.usage_scroll.set(0);
        // Same-range refreshes can keep their table, but these totals belong
        // to the previous selection and cannot be shown under the new one.
        self.usage = None;
        self.read_usage();
    }

    /// What the screen is showing is one of `spend::Range`'s windows — a local
    /// midnight to now, the day before, or a week of days — rather than the
    /// last N hours, half of which would be a different day's traffic.
    fn read_usage(&mut self) {
        self.usage_request_id = self.usage_request_id.wrapping_add(1);
        if self.remote.is_some() {
            self.usage = None;
            self.usage_rates = false;
            self.usage_loading = true;
            self.usage_error = Some(format!(
                "loading remote usage for {}…",
                self.usage_range.label()
            ));
            return;
        }
        if let Some(worker) = &self.usage_worker {
            // Periodic refreshes must not supersede a query still in progress,
            // even when an older table remains visible during the refresh.
            self.usage_loading = true;
            if self.usage.is_none() {
                self.usage_error = Some(format!("loading usage for {}…", self.usage_range.label()));
            }
            self.usage_read = Some(Instant::now());
            let _ = worker
                .request
                .send((self.usage_request_id, self.usage_range));
            return;
        }
        let Some(db) = self.db.clone() else {
            self.usage = None;
            self.usage_rates = false;
            self.usage_loading = false;
            self.usage_error = Some("no database to read: none was passed in".to_string());
            return;
        };
        let (since, until) = self.usage_range.window(logfmt::epoch());
        self.usage_loading = false;
        match spend::load(&db, since, until, &self.prices) {
            Ok(table) => {
                self.usage = Some(table);
                self.usage_error = None;
            }
            Err(message) => {
                self.usage = None;
                self.usage_rates = false;
                self.usage_error = Some(message);
            }
        }
        self.usage_read = Some(Instant::now());
    }

    // ------------------------------------------------------------ event pane

    pub fn len(&self) -> usize {
        self.filtered.len()
    }

    pub fn is_empty(&self) -> bool {
        self.filtered.is_empty()
    }

    fn entry(&self, seq: u64) -> Option<&Entry> {
        let first = self.entries.front()?.seq;
        let index = seq.checked_sub(first)? as usize;
        self.entries.get(index).map(|row| &row.entry)
    }

    /// Where `seq` sits in the filtered list, clamped to what survived.
    fn position(&self, seq: u64) -> usize {
        let at = self.filtered.partition_point(|candidate| *candidate < seq);
        at.min(self.filtered.len().saturating_sub(1))
    }

    fn cursor_position(&self) -> usize {
        if self.follow {
            self.filtered.len().saturating_sub(1)
        } else {
            self.position(self.cursor)
        }
    }

    /// The slice of the filtered list the pane shows: `(first index, rows)`.
    ///
    /// The anchor can be evicted or filtered away between frames, so it is
    /// re-clamped here rather than trusted; the window always contains the
    /// cursor.
    fn window(&self) -> (usize, usize) {
        let height = self.viewport.max(1);
        let len = self.filtered.len();
        if self.follow {
            return (len.saturating_sub(height), height);
        }
        let cursor = self.cursor_position();
        let first = self
            .position(self.top)
            .min(cursor)
            .max((cursor + 1).saturating_sub(height))
            .min(len.saturating_sub(height));
        (first, height)
    }

    /// The lines to draw, oldest first, with the highlighted one flagged.
    pub fn visible(&self) -> Vec<(&Entry, bool)> {
        let (first, height) = self.window();
        let cursor = self.cursor_position();
        self.filtered
            .iter()
            .enumerate()
            .skip(first)
            .take(height)
            .filter_map(|(index, seq)| {
                self.entry(*seq)
                    .map(|entry| (entry, !self.follow && index == cursor))
            })
            .collect()
    }

    pub fn scroll_detail(&self, delta: isize) {
        self.detail_scroll.set(
            self.detail_scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.detail_scroll_max.get()),
        );
    }

    /// The highlighted request, for the detail popup.
    pub fn selected(&self) -> Option<&RequestRecord> {
        let seq = *self.filtered.get(self.cursor_position())?;
        match self.entry(seq)? {
            Entry::Request(record) => Some(record.as_ref()),
            Entry::Log { .. } => None,
        }
    }

    /// Move the cursor by `delta` lines. Walking off the bottom resumes
    /// following, which is how the pane gets back to live traffic.
    pub fn scroll(&mut self, delta: isize) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        let was_following = self.follow;
        let (prev_top, height) = self.window();
        let current = self.cursor_position();
        let next = current.saturating_add_signed(delta);
        if delta > 0 && next >= len - 1 {
            self.follow = true;
            return;
        }
        let next = next.min(len - 1);
        self.follow = false;
        self.cursor = self.filtered[next];
        let top = if was_following {
            (next + 1).saturating_sub(height)
        } else {
            prev_top.min(next).max((next + 1).saturating_sub(height))
        };
        self.top = self.filtered[top.min(len - 1)];
    }

    pub fn page(&mut self, pages: isize) {
        self.scroll(pages * self.viewport.max(1) as isize);
    }

    pub fn to_oldest(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        self.follow = false;
        self.cursor = self.filtered[0];
        self.top = self.cursor;
    }

    pub fn to_newest(&mut self) {
        self.follow = true;
    }

    /// Lines hidden below the viewport — what scrolling back down would
    /// reveal, which is not the same as what arrived while it was pinned.
    pub fn below(&self) -> usize {
        let (first, height) = self.window();
        self.filtered.len().saturating_sub(first + height)
    }

    pub fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.rebuild_filtered();
    }

    pub fn toggle_background(&mut self) {
        self.show_background = !self.show_background;
        self.rebuild_filtered();
    }

    fn rebuild_filtered(&mut self) {
        self.filtered = self
            .entries
            .iter()
            .filter(|row| self.filter.accepts(&row.entry, self.show_background))
            .map(|row| row.seq)
            .collect();
        // The old anchor may not be in the new list at all.
        self.follow = true;
        // Nor may the names the columns were sized to.
        self.event_widths.set(EventWidths::default());
        self.detail = false;
    }

    /// `all -> trouble` and then once through the routes.
    pub fn cycle_filter(&mut self) {
        let names: Vec<&str> = self
            .board
            .models
            .iter()
            .map(|row| row.name.as_str())
            .collect();
        let next = match &self.filter {
            Filter::All => Filter::Trouble,
            Filter::Trouble => match names.first() {
                Some(name) => Filter::Upstream((*name).to_string()),
                None => Filter::All,
            },
            Filter::Upstream(current) => {
                let at = names.iter().position(|name| name == current);
                match at.and_then(|at| names.get(at + 1)) {
                    Some(name) => Filter::Upstream((*name).to_string()),
                    None => Filter::All,
                }
            }
        };
        self.set_filter(next);
    }

    pub fn cycle_scale(&mut self) {
        let at = SCALES.iter().position(|scale| *scale == self.scale);
        self.scale = SCALES[(at.unwrap_or(0) + 1) % SCALES.len()];
    }
}

/// The view reads the numbers as if they were its own: `state.totals` is
/// `state.board.totals`. Inside this file the board is always named.
impl Deref for State {
    type Target = Board;
    fn deref(&self) -> &Board {
        &self.board
    }
}

impl DerefMut for State {
    fn deref_mut(&mut self) -> &mut Board {
        &mut self.board
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct UsageHarness {
        requests: std::sync::mpsc::Receiver<(u64, spend::Range)>,
        replies: std::sync::mpsc::Sender<(u64, spend::Range, Result<spend::Table, String>)>,
    }

    impl UsageHarness {
        fn new(state: &mut State) -> Self {
            let (request, requests) = std::sync::mpsc::channel();
            let (replies, reply) = std::sync::mpsc::channel();
            state.set_usage_worker(UsageWorker { request, reply });
            Self { requests, replies }
        }

        fn finish(&self, (id, range): (u64, spend::Range), requests: u64) {
            let mut table = spend::Table::default();
            table.total.requests = requests;
            self.replies.send((id, range, Ok(table))).unwrap();
        }
    }

    #[test]
    fn slow_usage_reads_finish_before_periodic_refreshes_replace_them() {
        let mut state = State::new();
        let worker = UsageHarness::new(&mut state);
        state.open_usage();
        // Cover both the initial load and a refresh with an older table visible.
        for count in [1, 2] {
            let request = worker.requests.try_recv().unwrap();
            assert!(state.usage_loading);
            for _ in 0..3 {
                state.usage_read = Some(Instant::now() - USAGE_REFRESH);
                state.refresh_usage();
                assert_eq!(state.usage_request_id, request.0);
                assert!(worker.requests.try_recv().is_err());
            }
            worker.finish(request, count);
            assert!(state.poll_usage());
            assert!(!state.usage_loading);
            assert_eq!(state.usage.as_ref().unwrap().total.requests, count);
            state.refresh_usage();
            assert!(
                worker.requests.try_recv().is_err(),
                "refresh waits after completion"
            );
            state.usage_read = Some(Instant::now() - USAGE_REFRESH);
            state.refresh_usage();
        }
    }

    #[test]
    fn usage_range_changes_and_reopening_still_replace_pending_reads() {
        let mut state = State::new();
        let worker = UsageHarness::new(&mut state);
        state.open_usage();
        let first = worker.requests.try_recv().unwrap();
        state.step_usage_range(1);
        let next = worker.requests.try_recv().unwrap();
        assert_ne!(first, next);
        worker.finish(first, 1);
        assert!(!state.poll_usage());
        assert!(state.usage_loading);
        assert!(state.usage.is_none());
        worker.finish(next, 2);
        assert!(state.poll_usage());
        assert_eq!(state.usage.as_ref().unwrap().total.requests, 2);

        state.usage_read = Some(Instant::now() - USAGE_REFRESH);
        state.refresh_usage();
        let before_close = worker.requests.try_recv().unwrap();
        state.close_usage();
        state.open_usage();
        let reopened = worker.requests.try_recv().unwrap();
        assert_ne!(before_close.0, reopened.0);
        worker.finish(before_close, 3);
        assert!(!state.poll_usage());
        assert!(state.usage_loading);
        worker.finish(reopened, 4);
        assert!(state.poll_usage());
        assert_eq!(state.usage.as_ref().unwrap().total.requests, 4);
    }

    #[test]
    fn switching_usage_ranges_never_labels_a_previous_table_with_the_new_range() {
        let mut state = State::new();
        let worker = UsageHarness::new(&mut state);
        state.open_usage();
        worker.finish(worker.requests.try_recv().unwrap(), 7);
        assert!(state.poll_usage());

        // Keep today's table while refreshing today.
        state.usage_read = Some(Instant::now() - USAGE_REFRESH);
        state.refresh_usage();
        let refresh = worker.requests.try_recv().unwrap();
        assert_eq!(state.usage.as_ref().unwrap().total.requests, 7);

        // Yesterday must not borrow today's counts, even while a refresh
        // started for today is still in progress.
        state.step_usage_range(1);
        let yesterday = worker.requests.try_recv().unwrap();
        assert_eq!(state.usage_range, spend::Range::Yesterday);
        assert!(state.usage_loading);
        assert!(state.usage.is_none());
        assert_eq!(
            state.usage_error.as_deref(),
            Some("loading usage for yesterday…")
        );
        worker.finish(refresh, 8);
        assert!(!state.poll_usage());
        assert!(state.usage.is_none());
        worker.finish(yesterday, 3);
        assert!(state.poll_usage());
        assert_eq!(state.usage.as_ref().unwrap().total.requests, 3);
    }

    #[test]
    fn a_stopped_usage_worker_leaves_loading_and_reports_the_failure() {
        let mut state = State::new();
        let worker = UsageHarness::new(&mut state);
        state.open_usage();
        drop(worker);
        assert!(state.poll_usage());
        assert!(!state.usage_loading);
        assert_eq!(state.usage_error.as_deref(), Some("usage worker stopped"));
        assert!(!state.poll_usage());
    }

    /// The set is what the flag, the file and the picker all speak: a name
    /// round-trips, and a typo is an error rather than a field going missing.
    #[test]
    fn a_column_set_round_trips_through_its_names() {
        assert_eq!(Columns::ALL.names().split(',').count(), COLUMNS.len());
        let some = Columns::parse(" time , route,tokens,decode ").unwrap();
        assert!(some.contains(Column::Time));
        assert!(some.contains(Column::Route));
        assert!(some.contains(Column::Tokens));
        assert!(some.contains(Column::Decode));
        assert!(!some.contains(Column::Status));
        assert_eq!(some.names(), "time,route,decode,tokens");
        assert_eq!(Columns::parse(&some.names()).unwrap(), some);

        let err = Columns::parse("time,uri").unwrap_err();
        assert!(err.contains("uri"), "{err}");
        assert!(err.contains("route"), "{err}");

        // Toggling twice is where it started, and starts from nothing at all.
        let mut columns = Columns::parse("").unwrap();
        assert_eq!(columns.names(), "");
        for column in COLUMNS {
            columns.toggle(column);
        }
        assert_eq!(columns.names(), Columns::ALL.names());
    }
}
