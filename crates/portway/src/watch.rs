//! Watching a forwarder this process did not start.
//!
//! `--tui` takes the terminal and the listener together, so a second copy on a
//! port that is already serving cannot start one. Instead of failing it reads
//! what the running instance recorded: the tail of `db.sqlite3` replayed into
//! the same dashboard, plus a snapshot of the window for the one thing the
//! rows have to be asked for in bulk — the per-second bytes the traffic chart
//! draws.
//!
//! Read-only in the sense that matters: the file is opened through the
//! recorder's own path and nothing is ever written, migrated or created. A
//! window is all a database holds — a request has no row until its relay ends
//! — so what describes *now* (in flight, pooled idle connections, the coding
//! this process negotiated) is not here at all. The attached TUI supplements
//! these rows through the independent `live` socket client.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use http::Method;
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::forwarder::Coding;
use crate::logfmt::{self, Level};
use crate::store;
use crate::telemetry::{Event, RequestRecord, StreamTiming, TcpStats, TokenProgress};
use crate::usage::Usage;

/// How much history the dashboard loads, and how wide its window then is: one
/// hour, which is exactly what the traffic chart holds.
pub const WINDOW: Duration = Duration::from_secs(3600);
/// How often the file is read again. An agent turn lasts seconds, so a second
/// of lag is invisible next to the request it is about to report.
const POLL: Duration = Duration::from_millis(1000);
/// A port that cannot answer within this is not a forwarder worth attaching to.
/// The connect itself is loopback, and a refused one comes back at once.
const PROBE: Duration = Duration::from_millis(500);

/// The recorded rows, most of them as the recorder wrote them. Token counts
/// only came at schema v2, the named tier at v5, the longest gap at v6, chunk
/// timing at v8, chunk counts/token progress at v9 and TCP counters at v10.
/// Older layouts read them back as NULL (or zero chunks).
const REQUEST_COLUMNS: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens,
    received_agent, upstream, tier, max_gap_ms";
const REQUEST_COLUMNS_V5: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens,
    received_agent, upstream, tier, NULL";
const REQUEST_COLUMNS_V4: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens,
    received_agent, upstream, NULL, NULL";
const REQUEST_COLUMNS_V3: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens,
    received_agent, model, NULL, NULL";
const REQUEST_COLUMNS_V2: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    prompt_tokens, cached_tokens, completion_tokens, reasoning_tokens, 0, model,
    NULL, NULL";
const REQUEST_COLUMNS_V1: &str = "id, ts_unix, model, method, path, status,
    dns_ms, tcp_ms, tls_ms, body_len, wire_len, coding, upload_ms, ttfb_ms,
    received, received_wire, upstream_encoding, download_ms, complete,
    NULL, NULL, NULL, NULL, 0, model, NULL, NULL";
const LOG_COLUMNS: &str = "id, ts_unix, level, message";

/// Bytes on the wire per second, which is the one shape only SQL can give: the
/// events carry sizes, not the second they happened in.
const SECONDS: &str = "SELECT CAST(ts_unix AS INTEGER), SUM(wire_len),
    SUM(received_wire)
  FROM requests WHERE ts_unix >= ?1 GROUP BY 1 ORDER BY 1";
/// How far back this view reaches: the oldest row still inside the window.
const OLDEST: &str = "SELECT MIN(ts_unix) FROM requests WHERE ts_unix >= ?1";

/// Whether a forwarder is already serving on this port — the thing that turns
/// `--tui` into watching instead of starting a second one.
///
/// One blocking probe, off the request path and off the runtime. Anything that
/// answers with the stats shape is a forwarder; anything else on the port is
/// somebody else's business, and the bind error downstream reports that better
/// than this can.
pub fn forwarder_on(host: &str, port: u16) -> bool {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;

    let host = match host {
        "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "::1",
        other => other.trim_start_matches('[').trim_end_matches(']'),
    };
    let Ok(addresses) = (host, port).to_socket_addrs() else {
        return false;
    };
    for address in addresses {
        let Ok(mut socket) = std::net::TcpStream::connect_timeout(&address, PROBE) else {
            continue;
        };
        let deadline = Instant::now() + PROBE;
        let _ = socket.set_write_timeout(Some(PROBE));
        let request = format!(
            "GET {stats} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
            stats = crate::router::STATS_PATH,
        );
        if socket.write_all(request.as_bytes()).is_err() {
            continue;
        }
        // Only enough to see a status line and the start of the JSON body,
        // bounded by one overall deadline across reads.
        let mut answer = Vec::new();
        let mut chunk = [0u8; 512];
        while answer.len() < 4096 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = socket.set_read_timeout(Some(remaining));
            match socket.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => answer.extend_from_slice(&chunk[..read]),
            }
        }
        let text = String::from_utf8_lossy(&answer);
        let status_ok = text.starts_with("HTTP/1.1 200") || text.starts_with("HTTP/1.0 200");
        if status_ok
            && text
                .split_once("\r\n\r\n")
                .is_some_and(|(_, body)| body.contains("\"upstreams\""))
        {
            return true;
        }
    }
    false
}

/// What the dashboard's 250ms tick reads while it is not the one serving: the
/// traffic chart's own window, and how far back the rows on screen reach.
///
/// Everything else the dashboard shows arrives as replayed events, so the HUD
/// and the model table add up the same way they do in the live process.
#[derive(Clone, Default)]
pub struct Window {
    /// Bytes per second, `(up, down)`, oldest first.
    pub traffic: Vec<(u64, u64)>,
    /// Epoch second represented by the newest bucket in `traffic`.
    pub end: u64,
    /// Age of the oldest row still inside the window.
    pub coverage: Duration,
}

/// The read-only connection and the file identity used to detect replacement.
struct Reader {
    connection: Connection,
    identity: Option<(u64, u64)>,
}

/// What a row is read by: a window cutoff, or the id the last poll stopped at.
#[derive(Clone, Copy)]
enum Key {
    Since(f64),
    After(i64),
}

/// Row ids can be reused after retention empties a table. Its timestamp
/// distinguishes a cursor's original row from a replacement with the same id.
#[derive(Clone, Copy, Default)]
struct Cursor {
    id: i64,
    ts: f64,
}

/// One row, read back as the event it was recorded from. The record is boxed
/// because a window is read whole: the rows pile up while the backfill is
/// replayed, and a log row has no business paying for a request's shape.
enum Stored {
    Request {
        id: i64,
        ts: f64,
        record: Box<RequestRecord>,
    },
    Log {
        id: i64,
        ts: f64,
        level: Level,
        message: String,
    },
}

impl Stored {
    fn cursor(&self) -> Cursor {
        Cursor {
            id: self.id(),
            ts: self.ts(),
        }
    }

    fn id(&self) -> i64 {
        match self {
            Stored::Request { id, .. } | Stored::Log { id, .. } => *id,
        }
    }

    fn ts(&self) -> f64 {
        match self {
            Stored::Request { ts, .. } | Stored::Log { ts, .. } => *ts,
        }
    }

    fn event(self) -> Event {
        match self {
            Stored::Request { record, .. } => Event::Request(Arc::new(*record)),
            Stored::Log {
                ts, level, message, ..
            } => Event::Log {
                // The row's own second, not the one this replay happens in.
                stamp: logfmt::clock(ts),
                level,
                message,
            },
        }
    }
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

impl Reader {
    fn open(db: &Path) -> Result<Option<Reader>, String> {
        let identity = file_identity(db);
        let Some(connection) = store::open_existing(db)? else {
            return Ok(None);
        };
        Ok(Some(Reader {
            connection,
            identity,
        }))
    }

    /// Every row recorded at or after `cutoff`, both tables.
    fn since(&self, cutoff: f64) -> Result<(Vec<Stored>, Vec<Stored>), String> {
        Ok((
            self.requests(Key::Since(cutoff))?,
            self.logs(Key::Since(cutoff))?,
        ))
    }

    /// What arrived since the last poll, by row id (or within `WINDOW` if the
    /// cursor row was deleted by retention/rotation).
    fn tail(&self, requests: Cursor, logs: Cursor) -> Result<(Vec<Stored>, Vec<Stored>), String> {
        let snapshot = self.connection.unchecked_transaction().map_err(db_error)?;
        let cutoff = logfmt::epoch() - WINDOW.as_secs_f64();
        let req_key = self.resume("requests", requests, cutoff)?;
        let log_key = self.resume("logs", logs, cutoff)?;
        let rows = (self.requests(req_key)?, self.logs(log_key)?);
        snapshot.commit().map_err(db_error)?;
        Ok(rows)
    }

    fn resume(&self, table: &str, cursor: Cursor, cutoff: f64) -> Result<Key, String> {
        if cursor.id == 0 {
            return Ok(Key::Since(cutoff));
        }
        let exists: bool = self
            .connection
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1 AND ts_unix = ?2)"),
                rusqlite::params![cursor.id, cursor.ts],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        Ok(if exists {
            Key::After(cursor.id)
        } else {
            Key::Since(cutoff)
        })
    }

    fn requests(&self, key: Key) -> Result<Vec<Stored>, String> {
        // The recorder may upgrade in place while this reader is attached.
        // Choose columns from the same read transaction as the rows.
        let version = store::schema_version(&self.connection)?;
        let columns = match version {
            6.. => REQUEST_COLUMNS,
            5 => REQUEST_COLUMNS_V5,
            4 => REQUEST_COLUMNS_V4,
            3 => REQUEST_COLUMNS_V3,
            2 => REQUEST_COLUMNS_V2,
            _ => REQUEST_COLUMNS_V1,
        };
        let writes = if version >= 7 {
            "cache_write_tokens, cache_write_5m_tokens, cache_write_1h_tokens, cache_write_30m_tokens, cache_write_12h_tokens"
        } else {
            "NULL, NULL, NULL, NULL, NULL"
        };
        let stream = if version >= 9 {
            "stream_span_ms, stream_max_gap_ms, stream_chunks, stream_token_start_ms, stream_token_start_tokens, stream_token_end_ms, stream_token_end_tokens"
        } else if version >= 8 {
            "stream_span_ms, stream_max_gap_ms, NULL, NULL, NULL, NULL, NULL"
        } else {
            "NULL, NULL, NULL, NULL, NULL, NULL, NULL"
        };
        let tcp = if version >= 10 {
            "tcp_retrans_segments, tcp_retrans_bytes, tcp_rwnd_limited_us, tcp_busy_us"
        } else {
            "NULL, NULL, NULL, NULL"
        };
        let sql = read(
            "requests",
            &format!("{columns}, {writes}, {stream}, {tcp}"),
            key,
        );
        let param = match key {
            Key::Since(cutoff) => Value::Real(cutoff),
            Key::After(id) => Value::Integer(id),
        };
        let mut statement = self.connection.prepare(&sql).map_err(db_error)?;
        let rows = statement
            .query_map([param], |row| {
                let ts: f64 = row.get(1)?;
                let prompt: Option<i64> = row.get(19)?;
                let completion = row.get::<_, Option<i64>>(21)?.map(|n| n.max(0) as u64);
                Ok(Stored::Request {
                    id: row.get(0)?,
                    ts,
                    record: Box::new(RequestRecord {
                        stamp: logfmt::clock(ts),
                        upstream: row.get(24)?,
                        model: row.get(2)?,
                        tier: row.get(25)?,
                        method: Method::from_bytes(row.get::<_, String>(3)?.as_bytes())
                            .unwrap_or(Method::POST),
                        path: row.get(4)?,
                        status: row.get::<_, i64>(5)? as u16,
                        dns: seconds(row.get(6)?),
                        tcp: seconds(row.get(7)?),
                        tls: seconds(row.get(8)?),
                        body_len: row.get::<_, i64>(9)?.max(0) as u64,
                        wire_len: row.get::<_, i64>(10)?.max(0) as u64,
                        coding: Coding::from_stored(&row.get::<_, String>(11)?),
                        upload: seconds(row.get(12)?),
                        tcp_stats: tcp_stats(row)?,
                        ttfb: row.get::<_, f64>(13)? / 1000.0,
                        received: row.get::<_, i64>(14)?.max(0) as u64,
                        received_wire: row.get::<_, i64>(15)?.max(0) as u64,
                        received_agent: row.get::<_, i64>(23)?.max(0) as u64,
                        upstream_encoding: row.get(16)?,
                        agent_encoding: None,
                        download: seconds(row.get(17)?),
                        max_gap: seconds(row.get(26)?),
                        stream_timing: {
                            let chunks = row
                                .get::<_, Option<i64>>(34)?
                                .map_or(0, |chunks| chunks.clamp(0, i64::from(u32::MAX)) as u32);
                            let token_progress = match (
                                seconds(row.get(35)?),
                                row.get::<_, Option<i64>>(36)?,
                                seconds(row.get(37)?),
                                row.get::<_, Option<i64>>(38)?,
                            ) {
                                (
                                    Some(start_at),
                                    Some(start_tokens),
                                    Some(end_at),
                                    Some(end_tokens),
                                ) if start_tokens >= 0 && end_tokens >= 0 => Some(TokenProgress {
                                    start_at,
                                    start_tokens: start_tokens as u64,
                                    end_at,
                                    end_tokens: end_tokens as u64,
                                }),
                                _ => None,
                            }
                            // Early v9 writers kept the maximum before a correction.
                            .filter(|p| completion.is_some_and(|n| p.is_valid_for(n)));
                            seconds(row.get(32)?).zip(seconds(row.get(33)?)).map(
                                |(span, max_gap)| StreamTiming {
                                    span,
                                    max_gap,
                                    chunks,
                                    token_progress,
                                },
                            )
                        },
                        complete: row.get::<_, i64>(18)? != 0,
                        // Both counts or neither, the same rule the scanner
                        // applies to what the engine reported.
                        usage: match (prompt, completion) {
                            (Some(prompt), Some(completion)) => Some(Usage {
                                prompt: prompt.max(0) as u64,
                                cached: row.get::<_, Option<i64>>(20)?.map(|n| n.max(0) as u64),
                                completion,
                                reasoning: row.get::<_, Option<i64>>(22)?.map(|n| n.max(0) as u64),
                                cache_write: row
                                    .get::<_, Option<i64>>(27)?
                                    .map(|n| n.max(0) as u64),
                                cache_write_5m: row
                                    .get::<_, Option<i64>>(28)?
                                    .map(|n| n.max(0) as u64),
                                cache_write_1h: row
                                    .get::<_, Option<i64>>(29)?
                                    .map(|n| n.max(0) as u64),
                                cache_write_30m: row
                                    .get::<_, Option<i64>>(30)?
                                    .map(|n| n.max(0) as u64),
                                cache_write_12h: row
                                    .get::<_, Option<i64>>(31)?
                                    .map(|n| n.max(0) as u64),
                            }),
                            _ => None,
                        },
                        flight: None,
                    }),
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }

    fn logs(&self, key: Key) -> Result<Vec<Stored>, String> {
        let sql = read("logs", LOG_COLUMNS, key);
        let param = match key {
            Key::Since(cutoff) => Value::Real(cutoff),
            Key::After(id) => Value::Integer(id),
        };
        let mut statement = self.connection.prepare(&sql).map_err(db_error)?;
        let rows = statement
            .query_map([param], |row| {
                Ok(Stored::Log {
                    id: row.get(0)?,
                    ts: row.get(1)?,
                    level: Level::from_stored(row.get(2)?),
                    message: row.get(3)?,
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }

    /// The per-second bytes of the window, oldest first, one bucket per second
    /// ending with the one this sample was taken in.
    fn traffic(&self, cutoff: f64, seconds: usize) -> Result<(Vec<(u64, u64)>, u64), String> {
        let last = logfmt::epoch().max(0.0) as u64;
        if seconds == 0 {
            return Ok((Vec::new(), last));
        }
        let first = last.saturating_sub(seconds as u64 - 1);
        let mut buckets = vec![(0u64, 0u64); seconds];
        let mut statement = self.connection.prepare(SECONDS).map_err(db_error)?;
        let rows = statement
            .query_map([cutoff], |row| {
                Ok((
                    row.get::<_, i64>(0)?.max(0) as u64,
                    row.get::<_, i64>(1)?.max(0) as u64,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (second, up, down) = row.map_err(db_error)?;
            match second.checked_sub(first) {
                Some(at) if (at as usize) < seconds => buckets[at as usize] = (up, down),
                _ => {}
            }
        }
        Ok((buckets, last))
    }

    /// How far back the window reaches, in seconds.
    fn coverage(&self, cutoff: f64) -> Result<Duration, String> {
        let oldest: Option<f64> = self
            .connection
            .query_row(OLDEST, [cutoff], |row| row.get(0))
            .map_err(db_error)?;
        Ok(oldest
            .map(|oldest| {
                Duration::from_secs_f64((logfmt::epoch() - oldest).clamp(0.0, WINDOW.as_secs_f64()))
            })
            .unwrap_or_default())
    }

    /// The cursor includes rows older than the backfill window, so an idle
    /// database does not replay its entire retention history on the first poll.
    fn latest(&self) -> Result<(Cursor, Cursor), String> {
        use rusqlite::OptionalExtension;
        let high = |table: &str| -> Result<Cursor, String> {
            self.connection
                .query_row(
                    &format!("SELECT id, ts_unix FROM {table} ORDER BY id DESC LIMIT 1"),
                    [],
                    |row| {
                        Ok(Cursor {
                            id: row.get(0)?,
                            ts: row.get(1)?,
                        })
                    },
                )
                .optional()
                .map(Option::unwrap_or_default)
                .map_err(db_error)
        };
        Ok((high("requests")?, high("logs")?))
    }
}

fn tcp_stats(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<TcpStats>> {
    let counter = |index: usize| {
        row.get::<_, Option<i64>>(index)
            .map(|raw| raw.and_then(|value| u64::try_from(value).ok()))
    };
    let retrans_segments = counter(39)?.and_then(|value| u32::try_from(value).ok());
    Ok(match (retrans_segments, counter(41)?, counter(42)?) {
        (Some(retrans_segments), Some(rwnd_limited_us), Some(busy_us)) => Some(TcpStats {
            retrans_segments,
            retrans_bytes: counter(40)?,
            rwnd_limited_us,
            busy_us,
        }),
        _ => None,
    })
}

fn seconds(ms: Option<f64>) -> Option<f64> {
    ms.map(|value| value / 1000.0)
}

/// A window read of one table: in the window, or after the last row seen —
/// both ordered by the id the recorder assigns, which is the arrival order the
/// dashboard's own sequence numbers shadow.
fn read(table: &str, columns: &str, key: Key) -> String {
    let by = match key {
        Key::Since(_) => "ts_unix >= ?1",
        Key::After(_) => "id > ?1",
    };
    format!("SELECT {columns} FROM {table} WHERE {by} ORDER BY id")
}

fn db_error(err: rusqlite::Error) -> String {
    format!("sqlite: {err}")
}

/// The poller: backfill once, then hand the dashboard whatever is new and
/// resample the window.
pub struct Watch {
    window: Arc<Mutex<Window>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// The window the render loop samples every 250ms.
    pub fn window(&self) -> Arc<Mutex<Window>> {
        Arc::clone(&self.window)
    }

    /// Stop polling and join the thread.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Start reading `db`, with the last [`WINDOW`] of it handed to `events` before
/// this returns: the dashboard's first frame already has the hour on it.
///
/// A database that is not there yet is not an error — the forwarder this is
/// watching may be about to record for the first time — and it is reported on
/// the dashboard rather than to the terminal that is about to be taken over.
pub fn spawn(db: &Path, events: Sender<Event>) -> Result<Watch, String> {
    spawn_with(db, move |row| events.send(row.event()).is_ok())
}

/// Preserve the recorded instant for the browser's JSON and CSV exports.
#[cfg(feature = "web")]
pub fn spawn_timed(
    db: &Path,
    events: Sender<crate::telemetry::TimedEvent>,
) -> Result<Watch, String> {
    spawn_with(db, move |row| {
        events
            .send(crate::telemetry::TimedEvent {
                ts: row.ts(),
                event: row.event(),
            })
            .is_ok()
    })
}

fn spawn_with(
    db: &Path,
    publish: impl Fn(Stored) -> bool + Send + 'static,
) -> Result<Watch, String> {
    let reader = Reader::open(db)?;
    let start = Instant::now();
    let window = Arc::new(Mutex::new(Window::default()));
    let (mut requests, mut logs, request_id, log_id) = match &reader {
        Some(reader) => {
            let snapshot = reader
                .connection
                .unchecked_transaction()
                .map_err(db_error)?;
            let cutoff = logfmt::epoch() - WINDOW.as_secs_f64();
            let (requests, logs) = reader.since(cutoff)?;
            let (request_id, log_id) = reader.latest()?;
            let (traffic, end) = reader.traffic(cutoff, WINDOW.as_secs() as usize)?;
            let coverage = reader.coverage(cutoff)?;
            snapshot.commit().map_err(db_error)?;
            *window.lock().unwrap_or_else(|e| e.into_inner()) = Window {
                traffic,
                end,
                coverage,
            };
            (requests, logs, request_id, log_id)
        }
        None => (Vec::new(), Vec::new(), Cursor::default(), Cursor::default()),
    };
    // The two tables are recorded apart but happened together: one replay.
    requests.append(&mut logs);
    requests.sort_by(|left, right| left.ts().total_cmp(&right.ts()));
    for row in requests {
        if !publish(row) {
            break;
        }
    }

    let db_path = db.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = std::thread::Builder::new()
        .name("watch".to_string())
        .spawn({
            let window = Arc::clone(&window);
            let stop = Arc::clone(&stop);
            move || {
                poll(
                    db_path, reader, publish, &window, &stop, start, request_id, log_id,
                )
            }
        })
        .map_err(|err| format!("watch thread: {err}"))?;
    Ok(Watch {
        window,
        stop,
        thread: Some(thread),
    })
}

/// Re-read the window: the per-second bytes the traffic chart draws, and how
/// far back the rows inside it reach.
fn sample(reader: &Reader, window: &Mutex<Window>) {
    let cutoff = logfmt::epoch() - WINDOW.as_secs_f64();
    let sample = reader
        .traffic(cutoff, WINDOW.as_secs() as usize)
        .and_then(|(traffic, end)| {
            reader.coverage(cutoff).map(|coverage| Window {
                traffic,
                end,
                coverage,
            })
        });
    match sample {
        Ok(fresh) => *window.lock().unwrap_or_else(|e| e.into_inner()) = fresh,
        Err(message) => logfmt::error(&format!("watching: {message}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn poll(
    db: std::path::PathBuf,
    mut reader: Option<Reader>,
    publish: impl Fn(Stored) -> bool,
    window: &Mutex<Window>,
    stop: &AtomicBool,
    start: Instant,
    mut request_id: Cursor,
    mut log_id: Cursor,
) {
    let mut warned_missing = false;
    if reader.is_none() {
        // Nothing recorded yet, and a reader may not create what it reads.
        // Warn once and keep checking so a freshly initialized DB is picked up.
        logfmt::warn("no database to read yet: is the forwarder using the same --data-dir?");
        warned_missing = true;
    }

    let mut last = start;
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(POLL.saturating_sub(last.elapsed()));
        last = Instant::now();
        if stop.load(Ordering::Acquire) {
            break;
        }

        // Reopen if the database just appeared or was replaced/rotated on disk.
        let disk_id = file_identity(&db);
        let replaced = match (&reader, disk_id) {
            (None, Some(_)) => true,
            (Some(current), Some(id)) if current.identity != Some(id) => true,
            (Some(_), None) => true,
            _ => false,
        };
        if replaced {
            match Reader::open(&db) {
                Ok(Some(fresh)) => {
                    reader = Some(fresh);
                    request_id = Cursor::default();
                    log_id = Cursor::default();
                    warned_missing = false;
                }
                Ok(None) => {
                    reader = None;
                    if !warned_missing {
                        logfmt::warn(
                            "no database to read yet: is the forwarder using the same --data-dir?",
                        );
                        warned_missing = true;
                    }
                    continue;
                }
                Err(message) => {
                    logfmt::error(&format!("watching: {message}"));
                    continue;
                }
            }
        }
        let Some(current) = reader.as_ref() else {
            continue;
        };

        let (mut fresh, mut fresh_logs) = match current.tail(request_id, log_id) {
            Ok(rows) => rows,
            Err(message) => {
                // A failed read is a dashboard line, never the end of the
                // process: the file may be mid-checkpoint, or briefly locked
                // by a checkpointing writer.
                logfmt::error(&format!("watching: {message}"));
                continue;
            }
        };
        if let Some(row) = fresh.last() {
            request_id = row.cursor();
        }
        if let Some(row) = fresh_logs.last() {
            log_id = row.cursor();
        }
        fresh.append(&mut fresh_logs);
        if !fresh.is_empty() {
            fresh.sort_by(|left, right| left.ts().total_cmp(&right.ts()));
            for row in fresh {
                if !publish(row) {
                    return; // the dashboard is gone
                }
            }
        }

        sample(current, window);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// One directory per test, the same rule the recorder's tests keep.
    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("portway-watch-test-{name}"));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn record(record: RequestRecord) -> Event {
        Event::Request(Arc::new(record))
    }

    fn request(stamp: &str) -> RequestRecord {
        RequestRecord {
            stamp: stamp.to_string(),
            upstream: "model-alpha".to_string(),
            model: "model-alpha".to_string(),
            tier: Some("tier-a".to_string()),
            method: Method::POST,
            path: "/v1/chat/completions".to_string(),
            status: 200,
            dns: Some(0.001),
            tcp: Some(0.029),
            tls: Some(0.047),
            body_len: 700_000,
            wire_len: 210_000,
            coding: Coding::Zstd,
            upload: Some(0.012),
            tcp_stats: Some(TcpStats {
                retrans_segments: 3,
                retrans_bytes: Some(3_815),
                rwnd_limited_us: 807,
                busy_us: 10_132,
            }),
            ttfb: 17.44,
            received: 521,
            received_wire: 98,
            received_agent: 40,
            upstream_encoding: "gzip".to_string(),
            agent_encoding: None,
            download: Some(2.25),
            max_gap: Some(1.0),
            stream_timing: Some(StreamTiming {
                span: 1.5,
                max_gap: 0.75,
                chunks: 42,
                token_progress: Some(TokenProgress {
                    start_at: 0.25,
                    start_tokens: 100,
                    end_at: 1.25,
                    end_tokens: 891,
                }),
            }),
            complete: true,
            usage: Some(Usage {
                prompt: 18_234,
                cached: Some(18_200),
                completion: 891,
                reasoning: Some(742),
                cache_write: Some(30),
                cache_write_5m: Some(10),
                cache_write_1h: Some(20),
                cache_write_30m: None,
                cache_write_12h: None,
            }),
            flight: None,
        }
    }

    /// The whole point of the reader: what the recorder wrote comes back as the
    /// record the dashboard would have drawn live, down to the microseconds and
    /// the engine's own counts.
    #[test]
    fn a_recorded_row_reads_back_as_the_record_that_wrote_it() {
        let dir = dir("roundtrip");
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("23:41:02"))).unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (rows, logs) = reader.since(0.0).unwrap();
        assert!(logs.is_empty());
        assert_eq!(rows.len(), 1);
        let Stored::Request { record, .. } = &rows[0] else {
            panic!("a request row read back as a log row");
        };
        let mut written = request("23:41:02");
        // The stamp is the row's own clock, not the one the relay stamped: a
        // batch can reach the disk a moment after the answer did.
        written.stamp.clone_from(&record.stamp);
        assert_eq!(record.model, written.model);
        assert_eq!(record.tier, written.tier);
        assert_eq!(record.method, written.method);
        assert_eq!(record.path, written.path);
        assert_eq!(record.status, written.status);
        assert_eq!(record.dns, written.dns);
        assert_eq!(record.tcp, written.tcp);
        assert_eq!(record.tls, written.tls);
        assert_eq!(record.body_len, written.body_len);
        assert_eq!(record.wire_len, written.wire_len);
        assert_eq!(record.coding, written.coding);
        assert_eq!(record.upload, written.upload);
        assert_eq!(record.tcp_stats, written.tcp_stats);
        assert_eq!(record.ttfb, written.ttfb);
        assert_eq!(record.received, written.received);
        assert_eq!(record.received_wire, written.received_wire);
        assert_eq!(record.upstream_encoding, written.upstream_encoding);
        assert_eq!(record.download, written.download);
        assert_eq!(record.max_gap, written.max_gap);
        assert_eq!(record.stream_timing, written.stream_timing);
        assert_eq!(record.complete, written.complete);
        assert_eq!(record.usage, written.usage);
    }

    #[test]
    fn a_stored_peak_above_final_usage_only_yields_a_span_estimate() {
        let dir = dir("revised-progress");
        let recorder = store::spawn(&dir, 0).unwrap();
        let mut turn = request("23:41:02");
        turn.usage = Some(Usage {
            prompt: 20,
            completion: 120,
            ..Usage::default()
        });
        recorder.sender().send(record(turn)).unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (rows, _) = reader.since(0.0).unwrap();
        let Stored::Request { record, .. } = &rows[0] else {
            panic!("expected a request")
        };
        assert_eq!(record.usage.unwrap().completion, 120);
        let timing = record.stream_timing.unwrap();
        assert_eq!(timing.token_progress, None);
        assert_eq!(timing.chunks, 42);
        let rate = crate::board::decode_rate(record).unwrap();
        assert!(rate.approx);
        assert_eq!(rate.tok_s, 80.0);
    }

    /// A row that reported no tokens comes back with none: the four columns
    /// stay NULL, and the popup has nothing to print.
    #[test]
    fn a_row_without_counts_reads_back_without_them() {
        let dir = dir("no-usage");
        let recorder = store::spawn(&dir, 0).unwrap();
        let mut quiet = request("23:41:02");
        quiet.usage = None;
        quiet.stream_timing = None;
        quiet.tcp_stats = None;
        recorder.sender().send(record(quiet)).unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (rows, _) = reader.since(0.0).unwrap();
        let Stored::Request { record, .. } = &rows[0] else {
            panic!("a request row read back as a log row");
        };
        assert!(record.usage.is_none());
        assert!(record.stream_timing.is_none());
        assert!(record.tcp_stats.is_none());
    }

    #[test]
    fn pre_v8_rows_with_usage_have_no_decode_measurement_before_or_after_upgrade() {
        let dir = dir("stream-upgrade");
        let db = dir.join(store::DB_FILE);
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("23:41:02"))).unwrap();
        recorder.shutdown();
        let connection = Connection::open(&db).unwrap();
        store::simulate_v9(&connection);
        connection
            .execute_batch(
                "ALTER TABLE requests DROP COLUMN stream_span_ms;
             ALTER TABLE requests DROP COLUMN stream_max_gap_ms;
             ALTER TABLE requests DROP COLUMN stream_chunks;
             ALTER TABLE requests DROP COLUMN stream_token_start_ms;
             ALTER TABLE requests DROP COLUMN stream_token_start_tokens;
             ALTER TABLE requests DROP COLUMN stream_token_end_ms;
             ALTER TABLE requests DROP COLUMN stream_token_end_tokens;
             PRAGMA user_version = 7;",
            )
            .unwrap();

        let reader = Reader::open(&db).unwrap().unwrap();
        let (old, _) = reader.since(0.0).unwrap();
        let cursor = old[0].cursor();
        let assert_old = |row: &Stored| {
            let Stored::Request { record, .. } = row else {
                panic!("expected the original request")
            };
            assert_eq!(record.usage, request("").usage);
            assert_eq!(record.download, Some(2.25));
            assert!(record.stream_timing.is_none());
            assert!(record.tcp_stats.is_none());
        };
        assert_old(&old[0]);
        assert_eq!(store::schema_version(&connection).unwrap(), 7);

        let recorder = store::spawn(&dir, 0).unwrap();
        let new_request = request("23:42:02");
        let timing = new_request.stream_timing.unwrap();
        recorder.sender().send(record(new_request)).unwrap();
        recorder.shutdown();
        assert_eq!(store::schema_version(&connection).unwrap(), 10);
        assert_old(&reader.since(0.0).unwrap().0[0]);
        let (new, _) = reader.tail(cursor, Cursor::default()).unwrap();
        let [Stored::Request { record, .. }] = new.as_slice() else {
            panic!("expected only the new request")
        };
        assert_eq!(record.stream_timing, Some(timing));
        assert_eq!(record.tcp_stats, request("").tcp_stats);
    }

    /// A schema-8 file has the chunk timing columns but not the chunk count or
    /// measured token progress; the reader supplies NULL placeholders and sees
    /// no progress rather than inventing one.
    #[test]
    fn a_schema_eight_file_reads_with_zero_chunks_and_no_token_progress() {
        let dir = dir("v8-stream");
        let db = dir.join(store::DB_FILE);
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("23:41:02"))).unwrap();
        recorder.shutdown();
        let connection = Connection::open(&db).unwrap();
        store::simulate_v9(&connection);
        connection
            .execute_batch(
                "ALTER TABLE requests DROP COLUMN stream_chunks;
             ALTER TABLE requests DROP COLUMN stream_token_start_ms;
             ALTER TABLE requests DROP COLUMN stream_token_start_tokens;
             ALTER TABLE requests DROP COLUMN stream_token_end_ms;
             ALTER TABLE requests DROP COLUMN stream_token_end_tokens;
             PRAGMA user_version = 8;",
            )
            .unwrap();
        drop(connection);

        let reader = Reader::open(&db).unwrap().unwrap();
        let (rows, _) = reader.since(0.0).unwrap();
        let Stored::Request { record, .. } = &rows[0] else {
            panic!("a request row read back as a log row");
        };
        assert_eq!(
            record.stream_timing,
            Some(StreamTiming {
                span: 1.5,
                max_gap: 0.75,
                chunks: 0,
                token_progress: None,
            })
        );
    }

    /// A log row is replayed as its own kind of entry, at its own level — the
    /// events pane shows the run's negotiation and trouble line for line.
    #[test]
    fn a_recorded_line_reads_back_with_its_level() {
        let dir = dir("logs");
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder
            .sender()
            .send(Event::Log {
                stamp: "23:41:02".to_string(),
                level: Level::Warning,
                message: "415 for zstd: resending identity".to_string(),
            })
            .unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (requests, logs) = reader.since(0.0).unwrap();
        assert!(requests.is_empty());
        assert_eq!(logs.len(), 1);
        match logs.into_iter().next().unwrap().event() {
            Event::Log { level, message, .. } => {
                assert_eq!(level, Level::Warning);
                assert_eq!(message, "415 for zstd: resending identity");
            }
            Event::Request(_) => panic!("a log row replayed as a request"),
        }
    }

    /// Only what is new: the tail is keyed on the row ids, so a poll never
    /// replays a line the dashboard already has.
    #[test]
    fn the_tail_only_carries_what_arrived_since_the_last_poll() {
        let dir = dir("tail");
        let recorder = store::spawn(&dir, 0).unwrap();
        let sender = recorder.sender();
        sender.send(record(request("23:41:02"))).unwrap();
        sender
            .send(Event::Log {
                stamp: "23:41:03".to_string(),
                level: Level::Info,
                message: "first".to_string(),
            })
            .unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (requests, logs) = reader.since(0.0).unwrap();
        let request_id = requests[0].cursor();
        let log_id = logs[0].cursor();
        let (fresh, fresh_logs) = reader.tail(request_id, log_id).unwrap();
        assert!(fresh.is_empty());
        assert!(fresh_logs.is_empty());

        let (rows, _) = reader.since(0.0).unwrap();
        assert_eq!(rows.len(), 1);
    }

    /// A file an older build is still writing to has no token columns; a reader
    /// may not migrate it, so it reads them as absent.
    #[test]
    fn a_version_one_file_reads_without_its_token_columns() {
        let dir = dir("v1");
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join(store::DB_FILE);
        let connection = Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE requests (
                   id INTEGER PRIMARY KEY, ts_unix REAL NOT NULL, model TEXT NOT NULL,
                   method TEXT NOT NULL, path TEXT NOT NULL, status INTEGER NOT NULL,
                   dns_ms REAL, tcp_ms REAL, tls_ms REAL, body_len INTEGER NOT NULL,
                   wire_len INTEGER NOT NULL, coding TEXT NOT NULL, upload_ms REAL,
                   ttfb_ms REAL NOT NULL, received INTEGER NOT NULL,
                   received_wire INTEGER NOT NULL, upstream_encoding TEXT NOT NULL,
                   download_ms REAL, complete INTEGER NOT NULL);
                 CREATE TABLE logs (
                   id INTEGER PRIMARY KEY, ts_unix REAL NOT NULL, level INTEGER NOT NULL,
                   message TEXT NOT NULL);
                 PRAGMA user_version = 1;
                 INSERT INTO requests (ts_unix, model, method, path, status, body_len,
                   wire_len, coding, ttfb_ms, received, received_wire,
                   upstream_encoding, complete)
                 VALUES (strftime('%s','now'), 'model-alpha', 'POST',
                   '/v1/chat/completions', 200, 700, 210, 'zstd', 17440, 521, 98,
                   'gzip', 1);",
            )
            .unwrap();
        drop(connection);

        let reader = Reader::open(&db).unwrap().unwrap();
        let (rows, _) = reader.since(0.0).unwrap();
        let Stored::Request { record, .. } = &rows[0] else {
            panic!("a request row read back as a log row");
        };
        assert_eq!(record.model, "model-alpha");
        // Before v4 the model column was the route: it reads as both.
        assert_eq!(record.upstream, "model-alpha");
        assert_eq!(record.coding, Coding::Zstd);
        assert_eq!(record.ttfb, 17.44);
        assert!(record.usage.is_none());
    }

    /// The chart is drawn from the rows' own seconds, right up to the second
    /// the sample was taken in.
    #[test]
    fn the_window_lands_a_row_in_its_own_second() {
        let dir = dir("seconds");
        let start = logfmt::epoch() as u64;
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("23:41:02"))).unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (buckets, _end) = reader
            .traffic(logfmt::epoch() - WINDOW.as_secs_f64(), 60)
            .unwrap();
        let lag = (logfmt::epoch() as u64 - start) as usize;
        assert_eq!(buckets.len(), 60);
        let up: u64 = buckets.iter().map(|(up, _)| up).sum();
        let down: u64 = buckets.iter().map(|(_, down)| down).sum();
        assert_eq!(up, 210_000);
        assert_eq!(down, 98);
        // The row's second is the last one the window ends on, or as many
        // before it as the clock moved on while this test read it back.
        let at = buckets
            .iter()
            .rposition(|bucket| *bucket != (0, 0))
            .unwrap();
        assert_eq!(buckets[at], (210_000, 98));
        assert!(buckets.len() - 1 - at <= lag, "row {at} of 60, {lag}s late");
    }

    /// The probe is the whole attach decision: a forwarder answers with the
    /// stats shape, a stranger on the port does not, and an empty port is
    /// `false` either way.
    #[test]
    fn only_a_forwarder_answers_the_probe() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = std::io::Read::read(&mut socket, &mut request);
            let _ = std::io::Write::write_all(
                &mut socket,
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"upstreams\":{\"model-zeta\":{}}}",
            );
        });
        assert!(forwarder_on("127.0.0.1", port));
        thread.join().unwrap();

        let stranger = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = stranger.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut socket, _) = stranger.accept().unwrap();
            let mut request = [0u8; 1024];
            let _ = std::io::Read::read(&mut socket, &mut request);
            let _ = std::io::Write::write_all(&mut socket, b"HTTP/1.1 404 Not Found\r\n\r\n");
        });
        assert!(!forwarder_on("127.0.0.1", port));
        thread.join().unwrap();

        // Nothing listening: the refused connect decides it, and at once.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert!(!forwarder_on("127.0.0.1", port));
    }

    /// A prune that empties the tables frees the row ids the tail was keyed on:
    /// the reader has to notice, or it waits forever for ids that will not come
    /// back.
    #[test]
    fn an_emptied_table_reports_no_row_to_pick_up_from() {
        let dir = dir("pruned");
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("23:41:02"))).unwrap();
        recorder
            .sender()
            .send(Event::Log {
                stamp: "23:41:03".to_string(),
                level: Level::Info,
                message: "first".to_string(),
            })
            .unwrap();
        recorder.shutdown();

        let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
        let (requests, logs) = reader.latest().unwrap();
        assert_eq!(requests.id, 1);
        assert_eq!(logs.id, 1);

        // What `--retention-days` does to a file nothing is writing to.
        reader
            .connection
            .execute_batch("DELETE FROM requests; DELETE FROM logs;")
            .unwrap();
        let latest = reader.latest().unwrap();
        assert_eq!((latest.0.id, latest.1.id), (0, 0));
        let (fresh, fresh_logs) = reader.tail(requests, logs).unwrap();
        assert!(fresh.is_empty() && fresh_logs.is_empty());
    }

    #[test]
    fn pruning_and_refilling_between_polls_does_not_skip_reused_ids() {
        for count in [1, 3, 5] {
            let dir = dir(&format!("refilled-{count}"));
            let recorder = store::spawn(&dir, 0).unwrap();
            for _ in 0..3 {
                recorder.sender().send(record(request("12:00:00"))).unwrap();
                recorder
                    .sender()
                    .send(Event::Log {
                        stamp: "12:00:00".into(),
                        level: Level::Info,
                        message: "before".into(),
                    })
                    .unwrap();
            }
            recorder.shutdown();
            let reader = Reader::open(&dir.join(store::DB_FILE)).unwrap().unwrap();
            let cursors = reader.latest().unwrap();
            reader
                .connection
                .execute_batch(
                    "CREATE TEMP TABLE saved AS SELECT * FROM requests LIMIT 1;
                UPDATE saved SET ts_unix = ts_unix + 1;
                DELETE FROM requests; DELETE FROM logs;",
                )
                .unwrap();
            for id in 1..=count {
                reader
                    .connection
                    .execute("UPDATE saved SET id = ?1", [id])
                    .unwrap();
                reader.connection.execute_batch("INSERT INTO requests SELECT * FROM saved;
                    INSERT INTO logs (ts_unix, level, message) SELECT ts_unix, 0, 'after' FROM saved;").unwrap();
            }
            let (requests, logs) = reader.tail(cursors.0, cursors.1).unwrap();
            assert_eq!(requests.len(), count as usize);
            assert_eq!(logs.len(), count as usize);
            let (requests, logs) = reader
                .tail(
                    requests.last().unwrap().cursor(),
                    logs.last().unwrap().cursor(),
                )
                .unwrap();
            assert!(requests.is_empty() && logs.is_empty());
        }
    }

    #[test]
    fn an_idle_database_does_not_replay_rows_outside_the_backfill_window() {
        let dir = dir("old-only");
        let recorder = store::spawn(&dir, 0).unwrap();
        recorder.sender().send(record(request("12:00:00"))).unwrap();
        recorder.shutdown();
        let db = dir.join(store::DB_FILE);
        let connection = Connection::open(&db).unwrap();
        connection
            .execute(
                "UPDATE requests SET ts_unix = ?1",
                [logfmt::epoch() - 7200.0],
            )
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let watch = spawn(&db, tx).unwrap();
        assert!(rx.recv_timeout(POLL + Duration::from_millis(500)).is_err());
        watch.shutdown();
    }
}
