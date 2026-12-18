//! `--report`: what the recorder has, read back out of `db.sqlite3`.
//!
//! Read-only in the sense that matters: the file is opened through the
//! recorder's own path (same busy timeout, same schema check) but nothing is
//! ever written, migrated or created. A forwarder that has not recorded yet
//! reads as "nothing recorded", not as an empty database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, params};

use crate::logfmt;
use crate::store;

/// How many trouble lines are shown: the most recent ones in the window.
const TROUBLE: usize = 20;

/// The window's per-model totals. `2xx`, `3xx`, `4xx` and `5xx` are the same
/// classes the log colors by, so they add up to `requests`.
const AGGREGATE: &str = "SELECT
    model,
    COUNT(*),
    SUM(status < 300),
    SUM(status >= 300 AND status < 400),
    SUM(status >= 400 AND status < 500),
    SUM(status >= 500),
    SUM(complete = 0),
    SUM(dns_ms IS NULL AND tcp_ms IS NULL AND tls_ms IS NULL),
    TOTAL(body_len),
    TOTAL(wire_len),
    TOTAL(received),
    TOTAL(received_wire),
    TOTAL(body_len) FILTER (WHERE wire_len > 0)
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3)
  GROUP BY model
  ORDER BY COUNT(*) DESC";

const TTFB_SAMPLES: &str = "SELECT model, ttfb_ms FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3) AND ttfb_ms IS NOT NULL
  ORDER BY model, ttfb_ms";

const UPLOAD_SAMPLES: &str = "SELECT model, upload_ms FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3) AND upload_ms IS NOT NULL
  ORDER BY model, upload_ms";

/// A fresh dial's handshake, the way the log line adds it up: a phase that
/// did not happen (no TLS to a plain-HTTP upstream) counts as zero, and a
/// pooled connection, with none of the three, is not a sample at all.
const CONNECT_SAMPLES: &str = "SELECT model,
    COALESCE(dns_ms, 0) + COALESCE(tcp_ms, 0) + COALESCE(tls_ms, 0)
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3)
    AND NOT (dns_ms IS NULL AND tcp_ms IS NULL AND tls_ms IS NULL)
  ORDER BY model";

// Counters are scoped to an origin route. A partial byte count would look
// like a complete total on a receiver upgraded to a newer kernel mid-window.
const TCP_BY_UPSTREAM: &str = "SELECT upstream, COUNT(*), TOTAL(tcp_retrans_segments),
    CASE WHEN COUNT(tcp_retrans_bytes) = COUNT(*) THEN TOTAL(tcp_retrans_bytes) END,
    TOTAL(tcp_rwnd_limited_us), TOTAL(tcp_busy_us)
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3)
    AND tcp_retrans_segments IS NOT NULL AND tcp_rwnd_limited_us IS NOT NULL
    AND tcp_busy_us IS NOT NULL
  GROUP BY upstream ORDER BY COUNT(*) DESC, upstream";

const TROUBLE_REQUESTS: &str = "SELECT ts_unix, status, model, method, path, received, complete
  FROM requests
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND (?3 IS NULL OR model = ?3) AND (status >= 400 OR complete = 0)
  ORDER BY ts_unix DESC LIMIT 20";

const TROUBLE_LOGS: &str = "SELECT ts_unix, level, message FROM logs
  WHERE ts_unix >= ?1 AND ts_unix <= ?2 AND level >= 1
  ORDER BY ts_unix DESC LIMIT 20";

/// The recorded window, read once and kept as data so that the text below
/// and the web console's JSON are two views of the same numbers.
#[derive(Debug, Clone)]
pub struct Report {
    pub db: PathBuf,
    pub since: Duration,
    pub model: Option<String>,
    /// Unix seconds: the cutoff and the moment the window was read.
    pub from: f64,
    pub to: f64,
    /// One row per model, busiest first; empty when nothing matched.
    pub rows: Vec<Row>,
    /// Every row summed, with percentiles over the pooled samples; `None`
    /// exactly when `rows` is empty.
    pub total: Option<Row>,
    /// Only uploads with measured TCP counters contribute to these rows.
    pub tcp_by_upstream: Vec<UpstreamTcp>,
    /// The most recent `TROUBLE` entries, oldest first, each with its line.
    pub trouble: Vec<TroubleLine>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct UpstreamTcp {
    pub upstream: String,
    pub uploads: i64,
    pub retrans_segments: i64,
    pub retrans_bytes: Option<i64>,
    pub rwnd_limited_us: i64,
    pub busy_us: i64,
}

/// One model's counts plus its timings. Timings are milliseconds, as stored.
#[derive(Debug, Clone)]
pub struct Row {
    pub counts: Aggregate,
    pub ttfb_p50: Option<f64>,
    pub ttfb_p95: Option<f64>,
    pub up_p50: Option<f64>,
    pub up_p95: Option<f64>,
    pub conn_mean: Option<f64>,
}

impl Row {
    fn new(counts: Aggregate, ttfb: &[f64], upload: &[f64], connect: &[f64]) -> Self {
        Row {
            counts,
            ttfb_p50: percentile(ttfb, 0.50),
            ttfb_p95: percentile(ttfb, 0.95),
            up_p50: percentile(upload, 0.50),
            up_p95: percentile(upload, 0.95),
            conn_mean: mean(connect),
        }
    }

    /// Count only bodies with a wire measurement. A failed dial saves nothing.
    pub fn saved(&self) -> String {
        percent_saved(self.counts.uploaded_raw, self.counts.wire)
    }

    /// The `down saved` column: the same figure for the answers, on the hop
    /// they came in over. Behind a receiver this is its download saving.
    pub fn down_saved(&self) -> String {
        let Aggregate {
            received,
            received_wire,
            ..
        } = self.counts;
        percent_saved(received, received_wire)
    }
}

#[derive(Debug, Clone)]
pub struct TroubleLine {
    pub entry: Trouble,
    pub text: String,
}

/// Read the recorded window. `since` is the width measured back from now,
/// and `model` narrows the request tables to one upstream.
pub fn load(db: &Path, since: Duration, model: Option<&str>) -> Result<Report, String> {
    let Some(connection) = store::open_existing(db)? else {
        return Err(nothing_yet(db));
    };
    let to = logfmt::epoch();
    let from = to - since.as_secs_f64();

    // One read transaction holds a consistent WAL snapshot across aggregates,
    // latency samples, and trouble lines.
    let snapshot = connection.unchecked_transaction().map_err(db_error)?;
    let aggregates = load_aggregates(&snapshot, from, to, model)?;
    let ttfb = Samples::load(&snapshot, TTFB_SAMPLES, from, to, model)?;
    let upload = Samples::load(&snapshot, UPLOAD_SAMPLES, from, to, model)?;
    let connect = Samples::load(&snapshot, CONNECT_SAMPLES, from, to, model)?;
    let tcp_by_upstream = load_tcp(&snapshot, from, to, model)?;
    let trouble_lines = trouble(&snapshot, from, to, model)?;
    snapshot.commit().map_err(db_error)?;

    let total = (!aggregates.is_empty()).then(|| {
        Row::new(
            totals(&aggregates),
            &ttfb.pooled,
            &upload.pooled,
            &connect.pooled,
        )
    });
    let rows = aggregates
        .into_iter()
        .map(|counts| {
            let name = counts.model.clone();
            Row::new(counts, ttfb.of(&name), upload.of(&name), connect.of(&name))
        })
        .collect();
    Ok(Report {
        db: db.to_path_buf(),
        since,
        model: model.map(str::to_string),
        from,
        to,
        rows,
        total,
        tcp_by_upstream,
        trouble: trouble_lines,
    })
}

/// The `--report` text.
pub fn render(db: &Path, since: Duration, model: Option<&str>) -> Result<String, String> {
    load(db, since, model).map(|report| render_text(&report))
}

pub fn render_text(report: &Report) -> String {
    let mut out = String::new();
    out.push_str(&format!("portway — {}\n", report.db.display()));
    out.push_str(&format!(
        "window  {} .. {}  ({}, {})\n",
        logfmt::datetime(report.from),
        logfmt::datetime(report.to),
        logfmt::span(report.since),
        report.model.as_deref().unwrap_or("all models"),
    ));

    out.push('\n');
    match &report.total {
        None => out.push_str(&match &report.model {
            Some(name) => format!("no requests for model {name} in this window\n"),
            None => "no requests recorded in this window\n".to_string(),
        }),
        Some(total) => {
            let rows: Vec<&Row> = report.rows.iter().chain([total]).collect();
            out.push_str(&volume_table(&rows));
            out.push('\n');
            out.push_str(&timing_table(&rows));
            if !report.tcp_by_upstream.is_empty() {
                out.push_str("\nTCP uploads by upstream\n");
                out.push_str(&tcp_table(&report.tcp_by_upstream));
            }
        }
    }

    out.push('\n');
    out.push_str(&format!("trouble (last {TROUBLE} in the window)\n"));
    if report.trouble.is_empty() {
        out.push_str("  none\n");
    } else {
        for line in &report.trouble {
            out.push_str(&line.text);
            out.push('\n');
        }
    }
    out
}

fn nothing_yet(db: &Path) -> String {
    format!(
        "no database at {}; the forwarder has not recorded anything yet",
        db.display()
    )
}

#[derive(Debug, Clone)]
pub struct Aggregate {
    pub model: String,
    pub requests: i64,
    pub ok: i64,
    pub redirect: i64,
    pub client: i64,
    pub server: i64,
    pub truncated: i64,
    pub reused: i64,
    pub body: i64,
    /// Original size of the bodies that reached the upload phase.
    uploaded_raw: i64,
    pub wire: i64,
    pub received: i64,
    pub received_wire: i64,
}

fn total_i64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<i64> {
    let value: f64 = row.get(index)?;
    if !value.is_finite() || value <= 0.0 {
        Ok(0)
    } else if value >= i64::MAX as f64 {
        Ok(i64::MAX)
    } else {
        Ok(value as i64)
    }
}

fn load_aggregates(
    connection: &Connection,
    from: f64,
    to: f64,
    model: Option<&str>,
) -> Result<Vec<Aggregate>, String> {
    let mut statement = connection.prepare(AGGREGATE).map_err(db_error)?;
    let rows = statement
        .query_map(params![from, to, model], |row| {
            Ok(Aggregate {
                model: row.get(0)?,
                requests: row.get(1)?,
                ok: row.get(2)?,
                redirect: row.get(3)?,
                client: row.get(4)?,
                server: row.get(5)?,
                truncated: row.get(6)?,
                reused: row.get(7)?,
                body: total_i64(row, 8)?,
                wire: total_i64(row, 9)?,
                received: total_i64(row, 10)?,
                received_wire: total_i64(row, 11)?,
                uploaded_raw: total_i64(row, 12)?,
            })
        })
        .map_err(db_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db_error)
}

fn load_tcp(
    connection: &Connection,
    from: f64,
    to: f64,
    model: Option<&str>,
) -> Result<Vec<UpstreamTcp>, String> {
    if store::schema_version(connection)? < 10 {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(TCP_BY_UPSTREAM).map_err(db_error)?;
    let rows = statement
        .query_map(params![from, to, model], |row| {
            Ok(UpstreamTcp {
                upstream: row.get(0)?,
                uploads: row.get(1)?,
                retrans_segments: total_i64(row, 2)?,
                retrans_bytes: row.get::<_, Option<f64>>(3)?.map(|n| n as i64),
                rwnd_limited_us: total_i64(row, 4)?,
                busy_us: total_i64(row, 5)?,
            })
        })
        .map_err(db_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db_error)
}

/// One ordered sample list per model, plus the same values pooled across the
/// models — which is what the `total` row's percentile is taken from.
#[derive(Default)]
struct Samples {
    per_model: HashMap<String, Vec<f64>>,
    pooled: Vec<f64>,
}

impl Samples {
    fn load(
        connection: &Connection,
        sql: &str,
        from: f64,
        to: f64,
        model: Option<&str>,
    ) -> Result<Self, String> {
        let mut samples = Samples::default();
        let mut statement = connection.prepare(sql).map_err(db_error)?;
        let rows = statement
            .query_map(params![from, to, model], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })
            .map_err(db_error)?;
        for row in rows {
            let (model, value) = row.map_err(db_error)?;
            if !value.is_finite() {
                continue;
            }
            samples.per_model.entry(model).or_default().push(value);
            samples.pooled.push(value);
        }
        samples.pooled.sort_by(f64::total_cmp);
        Ok(samples)
    }

    fn of(&self, model: &str) -> &[f64] {
        self.per_model.get(model).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Nearest rank over sorted, finite samples, shared by reports and dashboards.
pub(crate) fn percentile(samples: &[f64], quantile: f64) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let rank = ((quantile * samples.len() as f64).ceil() as usize).clamp(1, samples.len()) - 1;
    Some(samples[rank])
}

fn mean(samples: &[f64]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    Some(samples.iter().sum::<f64>() / samples.len() as f64)
}

fn volume_table(rows: &[&Row]) -> String {
    let header = [
        "model", "reqs", "2xx", "3xx", "4xx", "5xx", "trunc", "reused",
    ];
    let rows: Vec<Vec<String>> = rows.iter().map(|row| volume_row(&row.counts)).collect();
    table(&header, &rows)
}

fn sanitize(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn volume_row(row: &Aggregate) -> Vec<String> {
    [
        sanitize(&row.model),
        row.requests.to_string(),
        row.ok.to_string(),
        row.redirect.to_string(),
        row.client.to_string(),
        row.server.to_string(),
        row.truncated.to_string(),
        row.reused.to_string(),
    ]
    .to_vec()
}

fn totals(aggregates: &[Aggregate]) -> Aggregate {
    let mut total = Aggregate {
        model: "total".to_string(),
        requests: 0,
        ok: 0,
        redirect: 0,
        client: 0,
        server: 0,
        truncated: 0,
        reused: 0,
        body: 0,
        uploaded_raw: 0,
        wire: 0,
        received: 0,
        received_wire: 0,
    };
    for row in aggregates {
        total.requests = total.requests.saturating_add(row.requests);
        total.ok = total.ok.saturating_add(row.ok);
        total.redirect = total.redirect.saturating_add(row.redirect);
        total.client = total.client.saturating_add(row.client);
        total.server = total.server.saturating_add(row.server);
        total.truncated = total.truncated.saturating_add(row.truncated);
        total.reused = total.reused.saturating_add(row.reused);
        total.body = total.body.saturating_add(row.body);
        total.uploaded_raw = total.uploaded_raw.saturating_add(row.uploaded_raw);
        total.wire = total.wire.saturating_add(row.wire);
        total.received = total.received.saturating_add(row.received);
        total.received_wire = total.received_wire.saturating_add(row.received_wire);
    }
    total
}

/// `-` for nothing sent, else the whole percent the wire kept off; never
/// negative, since zstd can round an incompressible body up.
fn percent_saved(raw: i64, wire: i64) -> String {
    if raw <= 0 || wire <= 0 {
        "-".to_string()
    } else {
        let saved = (i128::from(raw) - i128::from(wire)).max(0);
        format!("{}%", saved * 100 / i128::from(raw))
    }
}

fn timing_table(rows: &[&Row]) -> String {
    let header = [
        "model",
        "up raw",
        "up wire",
        "up saved",
        "down",
        "down wire",
        "down saved",
        "ttfb p50",
        "ttfb p95",
        "up p50",
        "up p95",
        "conn mean",
    ];
    let rows: Vec<Vec<String>> = rows.iter().map(|row| timing_row(row)).collect();
    table(&header, &rows)
}

fn timing_row(row: &Row) -> Vec<String> {
    let counts = &row.counts;
    [
        sanitize(&counts.model),
        logfmt::human(counts.body.max(0) as u64),
        logfmt::human(counts.wire.max(0) as u64),
        row.saved(),
        logfmt::human(counts.received.max(0) as u64),
        logfmt::human(counts.received_wire.max(0) as u64),
        row.down_saved(),
        ms(row.ttfb_p50),
        ms(row.ttfb_p95),
        ms(row.up_p50),
        ms(row.up_p95),
        ms(row.conn_mean),
    ]
    .to_vec()
}

fn tcp_table(upstreams: &[UpstreamTcp]) -> String {
    let rows: Vec<_> = upstreams
        .iter()
        .map(|row| {
            vec![
                sanitize(&row.upstream),
                row.uploads.to_string(),
                row.retrans_segments.to_string(),
                row.retrans_bytes
                    .map_or_else(|| "-".into(), |n| n.to_string()),
                format!("{:.3}", row.rwnd_limited_us as f64 / 1_000.0),
                format!("{:.3}", row.busy_us as f64 / 1_000.0),
                if row.busy_us > 0 {
                    format!(
                        "{:.1}%",
                        100.0 * row.rwnd_limited_us as f64 / row.busy_us as f64
                    )
                } else {
                    "-".into()
                },
            ]
        })
        .collect();
    table(
        &[
            "upstream",
            "uploads",
            "retrans seg",
            "retrans B",
            "rwnd ms",
            "busy ms",
            "rwnd/busy",
        ],
        &rows,
    )
}

/// The `_ms` columns are milliseconds; every duration in the report is printed
/// the way the log prints one.
fn ms(value: Option<f64>) -> String {
    match value {
        Some(ms) => logfmt::human_time(ms / 1000.0),
        None => "-".to_string(),
    }
}

/// A line the report has to explain: a request that failed or was cut short,
/// or a log record WARNING and up.
#[derive(Debug, Clone)]
pub enum Trouble {
    Request {
        ts: f64,
        status: i64,
        model: String,
        method: String,
        path: String,
        received: i64,
        complete: bool,
    },
    Log {
        ts: f64,
        level: i64,
        message: String,
    },
}

impl Trouble {
    pub fn ts(&self) -> f64 {
        match self {
            Trouble::Request { ts, .. } | Trouble::Log { ts, .. } => *ts,
        }
    }

    fn model_width(&self) -> usize {
        match self {
            Trouble::Request { model, .. } => model.chars().count(),
            Trouble::Log { .. } => 0,
        }
    }

    /// `2026-09-20 18:01:44  502  model-alpha  POST /v1/chat/completions  (truncated after 1.2KB)`,
    /// or the same shape with the level and message of a log record.
    fn render(&self, model_width: usize) -> String {
        match self {
            Trouble::Request {
                ts,
                status,
                model,
                method,
                path,
                received,
                complete,
            } => {
                let cut = if *complete {
                    String::new()
                } else {
                    format!(
                        "  (truncated after {})",
                        logfmt::human((*received).max(0) as u64)
                    )
                };
                format!(
                    "{}  {status}  {:<model_width$}  {} {}{cut}",
                    logfmt::datetime(*ts),
                    sanitize(model),
                    sanitize(method),
                    sanitize(path),
                )
            }
            Trouble::Log { ts, level, message } => format!(
                "{}  {}  {}",
                logfmt::datetime(*ts),
                logfmt::Level::from_stored(*level).name(),
                sanitize(message),
            ),
        }
    }
}

/// Both sources are read newest first, merged oldest first, and cut to the
/// most recent `TROUBLE` lines — the tail is the part that is still news.
fn trouble(
    connection: &Connection,
    from: f64,
    to: f64,
    model: Option<&str>,
) -> Result<Vec<TroubleLine>, String> {
    let mut entries: Vec<Trouble> = Vec::new();

    let mut statement = connection.prepare(TROUBLE_REQUESTS).map_err(db_error)?;
    let rows = statement
        .query_map(params![from, to, model], |row| {
            Ok(Trouble::Request {
                ts: row.get(0)?,
                status: row.get(1)?,
                model: row.get(2)?,
                method: row.get(3)?,
                path: row.get(4)?,
                received: row.get(5)?,
                complete: row.get(6)?,
            })
        })
        .map_err(db_error)?;
    for row in rows {
        entries.push(row.map_err(db_error)?);
    }

    let mut statement = connection.prepare(TROUBLE_LOGS).map_err(db_error)?;
    let rows = statement
        .query_map(params![from, to], |row| {
            Ok(Trouble::Log {
                ts: row.get(0)?,
                level: row.get(1)?,
                message: row.get(2)?,
            })
        })
        .map_err(db_error)?;
    for row in rows {
        entries.push(row.map_err(db_error)?);
    }

    entries.sort_by(|a, b| a.ts().total_cmp(&b.ts()));
    let entries = entries.split_off(entries.len().saturating_sub(TROUBLE));
    let width = entries.iter().map(Trouble::model_width).max().unwrap_or(0);
    Ok(entries
        .into_iter()
        .map(|entry| TroubleLine {
            text: entry.render(width),
            entry,
        })
        .collect())
}

/// Left-aligns the first column, right-aligns every other cell, two spaces
/// apart. Widths come from the content, so the tables stay aligned whatever
/// the model names are.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|cell| cell.chars().count()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < widths.len() {
                widths[index] = widths[index].max(cell.chars().count());
            }
        }
    }
    let line = |cells: &[String]| -> String {
        let mut text = String::new();
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                text.push_str("  ");
            }
            let width = widths.get(index).copied().unwrap_or(0);
            if index == 0 {
                text.push_str(&format!("{cell:<width$}"));
            } else {
                text.push_str(&format!("{cell:>width$}"));
            }
        }
        text.trim_end().to_string()
    };

    let mut out = String::new();
    let head: Vec<String> = header.iter().map(|cell| cell.to_string()).collect();
    out.push_str(&line(&head));
    out.push('\n');
    for row in rows {
        out.push_str(&line(row));
        out.push('\n');
    }
    out
}

fn db_error(err: rusqlite::Error) -> String {
    format!("sqlite: {err}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use http::Method;

    use super::*;
    use crate::forwarder::Coding;
    use crate::logfmt::Level;
    use crate::telemetry::{Event, RequestRecord};

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("portway-report-test-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(model: &str, status: u16, complete: bool) -> RequestRecord {
        RequestRecord {
            stamp: "23:41:02".to_string(),
            upstream: model.to_string(),
            model: model.to_string(),
            tier: None,
            method: Method::POST,
            path: "/v1/chat/completions".to_string(),
            status,
            dns: Some(0.001),
            tcp: Some(0.029),
            tls: Some(0.047),
            body_len: 2048,
            wire_len: 512,
            coding: Coding::Zstd,
            upload: Some(0.010),
            tcp_stats: None,
            ttfb: 0.5,
            received: 1024,
            received_wire: 256,
            received_agent: 1024,
            upstream_encoding: "gzip".to_string(),
            agent_encoding: None,
            download: Some(0.020),
            max_gap: None,
            stream_timing: None,
            complete,
            usage: None,
            flight: None,
        }
    }

    /// Every row for `label`, as the whitespace-separated cells the tables
    /// drew — the volume table's first, the timing table's second.
    fn rows(text: &str, label: &str) -> Vec<Vec<String>> {
        let found: Vec<Vec<String>> = text
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(label))
            .map(|line| line.split_whitespace().map(str::to_string).collect())
            .collect();
        assert!(!found.is_empty(), "no {label} row in:\n{text}");
        found
    }

    fn row(text: &str, label: &str) -> Vec<String> {
        rows(text, label).remove(0)
    }

    fn populated(name: &str) -> std::path::PathBuf {
        let dir = dir(name);
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        sender
            .send(Event::Request(Arc::new(record("model-alpha", 200, true))))
            .unwrap();
        let mut reused = record("model-alpha", 200, true);
        reused.dns = None;
        reused.tcp = None;
        reused.tls = None;
        reused.upload = None;
        reused.body_len = 7_000_000;
        reused.wire_len = 2_000_000;
        sender.send(Event::Request(Arc::new(reused))).unwrap();
        sender
            .send(Event::Request(Arc::new(record("model-zeta", 500, false))))
            .unwrap();
        sender
            .send(Event::Log {
                stamp: "23:41:02".to_string(),
                level: Level::Warning,
                message: "/health.request_encodings missing: api.example.test".to_string(),
            })
            .unwrap();
        // INFO is the traffic log: recorded, but never part of the trouble
        // list.
        sender
            .send(Event::Log {
                stamp: "23:41:02".to_string(),
                level: Level::Info,
                message: "model-alpha: zstd negotiated".to_string(),
            })
            .unwrap();
        store.shutdown();
        dir
    }

    #[test]
    fn tcp_totals_group_measured_uploads_by_route_and_respect_model_filters() {
        use crate::telemetry::TcpStats;

        let dir = dir("tcp-by-route");
        let path = dir.join(store::DB_FILE);
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        let measured = TcpStats {
            retrans_segments: 2,
            retrans_bytes: Some(256),
            rwnd_limited_us: 1500,
            busy_us: 3000,
        };
        let zero = TcpStats {
            retrans_bytes: Some(0),
            ..TcpStats::default()
        };
        for (upstream, model, stats) in [
            ("one", "model-a", Some(measured)),
            ("one", "model-a", None),
            (
                "one",
                "model-b",
                Some(TcpStats {
                    retrans_bytes: None,
                    busy_us: 7000,
                    ..zero
                }),
            ),
            ("two", "model-a", Some(zero)),
            ("unmeasured", "model-a", None),
        ] {
            let mut request = record(model, 200, true);
            request.upstream = upstream.into();
            request.tcp_stats = stats;
            sender.send(Event::Request(Arc::new(request))).unwrap();
        }
        store.shutdown();
        let since = Duration::from_secs(60);
        let all = load(&path, since, None).unwrap();
        assert_eq!(all.tcp_by_upstream.len(), 2);
        let text = render_text(&all);
        assert_eq!(
            row(&text, "one"),
            ["one", "2", "2", "-", "1.500", "10.000", "15.0%"]
        );
        assert_eq!(
            row(&text, "two"),
            ["two", "1", "0", "0", "0.000", "0.000", "-"]
        );
        let filtered = render(&path, since, Some("model-a")).unwrap();
        assert_eq!(
            row(&filtered, "one"),
            ["one", "1", "2", "256", "1.500", "3.000", "50.0%"]
        );

        let db = Connection::open(&path).unwrap();
        store::simulate_v9(&db);
        assert!(load(&path, since, None).unwrap().tcp_by_upstream.is_empty());
        assert_eq!(store::schema_version(&db).unwrap(), 9);
    }

    #[test]
    fn an_unsent_body_has_no_compression_saving() {
        assert_eq!(percent_saved(1_024, 0), "-");
        assert_eq!(percent_saved(1_024, 1), "99%");
        assert_eq!(percent_saved(1_024, 1_025), "0%");
    }

    #[test]
    fn savings_compare_only_transmitted_bodies_even_when_a_dial_fails() {
        let dir = dir("mixed-uploads");
        let store = store::spawn(&dir, 0).unwrap();
        let sender = store.sender();
        let mut identity = record("plain", 504, false);
        identity.wire_len = identity.body_len;
        identity.coding = Coding::None;
        let unsent = |model| RequestRecord {
            wire_len: 0,
            upload: None,
            ..record(model, 502, false)
        };
        for request in [
            record("mixed", 200, true),
            unsent("mixed"),
            unsent("offline"),
            identity,
        ] {
            sender.send(Event::Request(Arc::new(request))).unwrap();
        }
        store.shutdown();

        let report = load(&dir.join(store::DB_FILE), Duration::from_secs(3600), None).unwrap();
        let text = render_text(&report);
        // A dial failure still counts towards raw traffic. A response timeout
        // after the upload still counts towards savings, whatever the status.
        assert_eq!(&rows(&text, "mixed")[1][1..4], ["4KB", "0.5KB", "75%"]);
        assert_eq!(&rows(&text, "offline")[1][1..4], ["2KB", "0B", "-"]);
        assert_eq!(&rows(&text, "plain")[1][1..4], ["2KB", "2KB", "0%"]);
        let total = report.total.unwrap();
        assert_eq!((total.counts.body, total.counts.wire), (8192, 2560));
        assert_eq!(total.saved(), "37%");
    }

    #[test]
    fn the_report_sums_a_window() {
        let dir = populated("window");
        let text = render(&dir.join(store::DB_FILE), Duration::from_secs(86_400), None).unwrap();

        assert!(text.contains("window  "), "{text}");
        assert!(text.contains("(24h, all models)"), "{text}");

        // reqs 2xx 3xx 4xx 5xx trunc reused
        assert_eq!(
            row(&text, "model-alpha"),
            ["model-alpha", "2", "2", "0", "0", "0", "0", "1"]
        );
        assert_eq!(
            row(&text, "model-zeta"),
            ["model-zeta", "1", "0", "0", "0", "1", "1", "0"]
        );
        assert_eq!(
            row(&text, "total"),
            ["total", "3", "2", "0", "0", "1", "1", "1"]
        );

        // up raw from the body sizes, and the pooled percentiles behind it.
        let timing = rows(&text, "total");
        assert_eq!(timing.len(), 2, "{timing:?}");
        let timing = &timing[1];
        assert_eq!(timing.len(), 12, "{timing:?}");
        assert_eq!(timing[1], logfmt::human(2048 + 7_000_000 + 2048));
        assert_eq!(timing[3], "71%");

        // The one 4xx/5xx/trouble row is the truncated 500.
        assert!(text.contains("trouble (last 20 in the window)"), "{text}");
        assert!(text.contains("500  model-zeta"), "{text}");
        assert!(text.contains("(truncated after 1KB)"), "{text}");
        assert!(
            text.contains("WARNING  /health.request_encodings missing"),
            "{text}"
        );
        assert!(
            !text.contains("INFO  model-alpha: zstd negotiated"),
            "an INFO line reached the trouble list:\n{text}"
        );
    }

    /// The whole text, byte for byte, with only what the clock and the temp
    /// directory decide masked out. Pins the layout so that any change to how
    /// the report is loaded or assembled shows up here as a diff.
    #[test]
    fn the_report_text_is_pinned() {
        let dir = populated("golden");
        let db = dir.join(store::DB_FILE);
        let text = render(&db, Duration::from_secs(86_400), None).unwrap();
        let stamp = regex::Regex::new(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}").unwrap();
        let text = stamp
            .replace_all(&text.replace(&db.display().to_string(), "<db>"), "<when>")
            .into_owned();
        assert_eq!(text, GOLDEN, "\n{text}");
    }

    const GOLDEN: &str = "\
portway — <db>
window  <when> .. <when>  (24h, all models)

model        reqs  2xx  3xx  4xx  5xx  trunc  reused
model-alpha     2    2    0    0    0      0       1
model-zeta      1    0    0    0    1      1       0
total           3    2    0    0    1      1       1

model        up raw  up wire  up saved  down  down wire  down saved  ttfb p50  ttfb p95  up p50  up p95  conn mean
model-alpha   6.7MB    1.9MB       71%   2KB      0.5KB         75%     500ms     500ms    10ms    10ms       77ms
model-zeta      2KB    0.5KB       75%   1KB      0.2KB         75%     500ms     500ms    10ms    10ms       77ms
total         6.7MB    1.9MB       71%   3KB      0.8KB         75%     500ms     500ms    10ms    10ms       77ms

trouble (last 20 in the window)
<when>  500  model-zeta  POST /v1/chat/completions  (truncated after 1KB)
<when>  WARNING  /health.request_encodings missing: api.example.test
";

    /// A plain-HTTP upstream is dialed without TLS: the connect time is dns
    /// plus tcp, not a NULL that fails the whole report.
    #[test]
    fn a_dial_without_tls_still_has_a_connect_time() {
        let dir = dir("plain-http");
        let store = store::spawn(&dir, 0).unwrap();
        let mut plain = record("model-plain", 200, true);
        plain.tls = None;
        store
            .sender()
            .send(Event::Request(Arc::new(plain)))
            .unwrap();
        store.shutdown();
        let text = render(&dir.join(store::DB_FILE), Duration::from_secs(86_400), None).unwrap();
        // The second row the model has is the timing table's.
        let timing = &rows(&text, "model-plain")[1];
        assert_eq!(timing.last().unwrap(), "30ms", "\n{text}");
    }

    #[test]
    fn a_model_filter_leaves_one_row_plus_the_total() {
        let dir = populated("filter");
        let text = render(
            &dir.join(store::DB_FILE),
            Duration::from_secs(86_400),
            Some("model-zeta"),
        )
        .unwrap();

        assert!(text.contains("(24h, model-zeta)"), "{text}");
        assert_eq!(
            row(&text, "model-zeta"),
            ["model-zeta", "1", "0", "0", "0", "1", "1", "0"]
        );
        assert_eq!(
            row(&text, "total"),
            ["total", "1", "0", "0", "0", "1", "1", "0"]
        );
        assert!(
            !text.lines().any(|line| line.starts_with("model-alpha")),
            "{text}"
        );
    }

    #[test]
    fn an_empty_database_says_so() {
        let dir = dir("empty");
        store::spawn(&dir, 0).unwrap().shutdown();
        let text = render(&dir.join(store::DB_FILE), Duration::from_secs(3600), None).unwrap();
        assert!(
            text.contains("no requests recorded in this window"),
            "{text}"
        );
        assert!(text.contains("(1h, all models)"), "{text}");
        assert!(text.trim_end().ends_with("  none"), "{text}");
    }

    #[test]
    fn a_missing_database_names_the_path() {
        let dir = dir("missing");
        let db = dir.join(store::DB_FILE);
        let err = render(&db, Duration::from_secs(3600), None).unwrap_err();
        assert!(err.contains("no database at"), "{err}");
        assert!(err.contains(&db.display().to_string()), "{err}");
        assert!(
            !db.exists(),
            "the report created the file it was asked to read"
        );
    }
}
