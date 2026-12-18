//! The console's JSON, one builder per shape. The page reads nothing else, so
//! this file and `webui/static/js/api.js` are the whole contract between the
//! two. Durations are seconds unless explicitly suffixed, sizes are bytes,
//! and `null` is "not measured".
//! Every label the terminal dashboard words for itself — routes, codings,
//! compression status, usage notes, report lines — is worded here by the same
//! code, so the two cannot disagree.

use serde_json::{Value, json};

use crate::board::{self, Board, ModelRow};
use crate::flights::FlightView;
use crate::logfmt;
use crate::report::{self, Report, Trouble};
use crate::spend;
use crate::telemetry::{Event, RequestRecord};

/// Flights one frame carries; the rest is counted in `more`.
pub const FLIGHTS_SHOWN: usize = 200;

pub fn event(seq: u64, ts: f64, event: &Event) -> Value {
    match event {
        Event::Request(record) => request(seq, ts, record),
        Event::Log {
            stamp,
            level,
            message,
        } => json!({
            "seq": seq,
            "kind": "log",
            "ts": ts,
            "stamp": stamp,
            "level": level.name(),
            "message": message,
            "trouble": *level >= logfmt::Level::Warning,
            "quiet": board::background_disconnect_log(*level, message),
        }),
    }
}

fn request(seq: u64, ts: f64, record: &RequestRecord) -> Value {
    let (route, known) = board::route(&record.method, &record.path);
    let usage = record.usage.map(|usage| {
        json!({
            "prompt": usage.prompt,
            "cached": usage.cached,
            "cache_write": usage.cache_write,
            "cache_write_5m": usage.cache_write_5m,
            "cache_write_1h": usage.cache_write_1h,
            "cache_write_30m": usage.cache_write_30m,
            "cache_write_12h": usage.cache_write_12h,

            "completion": usage.completion,
            "reasoning": usage.reasoning,
        })
    });
    json!({
        "seq": seq,
        "kind": "request",
        "ts": ts,
        "stamp": record.stamp,
        "upstream": record.upstream,
        "model": record.model,
        "tier": record.tier,
        "method": record.method.as_str(),
        "path": record.path.split('?').next().unwrap_or(&record.path),
        "route": route,
        "route_known": known,
        "catalog": board::background_lookup(record),
        "quiet": board::is_quiet(record),
        "status": record.status,
        "dns": record.dns,
        "tcp": record.tcp,
        "tls": record.tls,
        "reused": record.reused(),
        "handshake": record.handshake(),
        "body_len": record.body_len,
        "wire_len": record.wire_len,
        "coding": record.coding.name(),
        "upload": record.upload,
        "tcp_stats": record.tcp_stats,
        "ttfb": record.ttfb,
        "received": record.received,
        "received_wire": record.received_wire,
        "received_agent": record.received_agent,
        "upstream_encoding": record.upstream_encoding,
        "agent_encoding": record.agent_encoding,
        "download": record.download,
        "max_gap": record.max_gap,
        "stream_timing": record.stream_timing,
        "decode": board::decode_rate(record),
        "complete": record.complete,
        "usage": usage,
        "trouble": record.status >= 400 || !record.complete,
        "flight": record.flight,
    })
}

pub fn flight(view: &FlightView) -> Value {
    let (route, known) = board::route(&view.method, &view.path);
    json!({
        "id": view.id,
        "upstream": view.upstream,
        "model": view.model,
        "method": view.method.as_str(),
        "path": view.path,
        "route": route,
        "route_known": known,
        "started_unix": view.started_unix,
        "age_s": view.age,
        "idle_s": view.idle,
        "phase": view.phase.name(),
        "body_len": view.body_len,
        "wire_len": view.wire_len,
        "coding": view.coding.name(),
        "status": view.status,
        "ttfb": view.ttfb,
        "received": view.received,
        "received_wire": view.received_wire,
        "received_agent": view.received_agent,
        "retries": view.retries,
        "upload_s": view.upload,
    })
}

/// The oldest `FLIGHTS_SHOWN`, which are the ones worth looking at.
pub fn flights(at_unix: f64, total: usize, views: &[FlightView]) -> Value {
    json!({
        "at_unix": at_unix,
        "total": total,
        "more": total.saturating_sub(views.len()),
        "list": views.iter().map(flight).collect::<Vec<_>>(),
    })
}

pub fn totals(board: &Board) -> Value {
    let totals = &board.totals;
    json!({
        "requests": totals.requests,
        "encoded": totals.encoded,
        "in_flight": totals.in_flight,
        "body_bytes": totals.body_bytes,
        "unsent_body_bytes": totals.unsent_body_bytes,
        "wire_bytes": totals.wire_bytes,
        "down_bytes": totals.down_bytes,
        "down_wire_bytes": totals.down_wire_bytes,
        "agent_bytes": totals.agent_bytes,
        "retried_identity": totals.retried_identity,
        "aborts": totals.aborts,
        "upstream_errors": totals.upstream_errors,
        "idle_conns": totals.idle_conns,
    })
}

pub fn counts(board: &Board) -> Value {
    json!({
        "seen": board.seen,
        "ok": board.ok,
        "redirected": board.redirected,
        "client_errors": board.client_errors,
        "server_errors": board.server_errors,
        "reused": board.reused,
        "truncated": board.truncated,
    })
}

/// The HUD's rolling percentiles, by the dashboard's rule rather than the
/// report's: the two are different questions and stay answered apart.
pub fn latency(board: &Board) -> Value {
    json!({
        "ttfb": {
            "p50": board::percentile(&board.ttfb, 0.50),
            "p95": board::percentile(&board.ttfb, 0.95),
            "n": board.ttfb.len(),
        },
        "upload": {
            "p50": board::percentile(&board.upload, 0.50),
            "p95": board::percentile(&board.upload, 0.95),
            "n": board.upload.len(),
        },
        "handshake_mean": board::mean(&board.handshake),
    })
}

pub fn model(row: &ModelRow) -> Value {
    let view = &row.view;
    json!({
        "name": row.name,
        "coding": view.coding.name(),
        "dict": view.dict,
        "coding_label": board::coding_label(view.coding, view.dict),
        "requests": view.requests,
        "encoded": view.encoded_requests,
        "in_flight": view.in_flight,
        "body": view.body_bytes,
        "unsent_body_bytes": view.unsent_body_bytes,
        "wire": view.wire_bytes,
        "saved": view.saved_bytes().max(0),
        "down": view.down_bytes,
        "down_wire": view.down_wire_bytes,
        "down_saved": view.down_saved_bytes().max(0),
        "agent": view.agent_bytes,
        "idle": view.idle_conns,
        "errors": view.upstream_errors,
        "aborts": view.client_aborts,
        "retried_identity": view.retried_identity,
        "status": board::compression_status(view),
    })
}

pub fn models(board: &Board) -> Value {
    Value::Array(board.models.iter().map(model).collect())
}

/// The last `count` bars, oldest first.
pub fn bars(board: &Board, count: usize) -> Value {
    let skip = board.bars.len().saturating_sub(count);
    Value::Array(
        board
            .bars
            .iter()
            .skip(skip)
            .map(|(raw, wire)| json!([raw, wire]))
            .collect(),
    )
}

/// The last `count` one-second buckets, ending at the second `end` names.
pub fn traffic(board: &Board, count: usize) -> Value {
    let (up, down) = board.traffic.buckets();
    let tail = |buckets: &std::collections::VecDeque<u64>| {
        let skip = buckets.len().saturating_sub(count);
        buckets.iter().skip(skip).copied().collect::<Vec<_>>()
    };
    json!({
        "end": board.traffic.second(),
        "up": tail(up),
        "down": tail(down),
    })
}

pub fn usage_ranges() -> Value {
    Value::Array(
        spend::Range::ALL
            .iter()
            .map(|range| json!({"key": range.key(), "label": range.label()}))
            .collect(),
    )
}

pub fn usage(range: spend::Range, table: &spend::Table) -> Value {
    json!({
        "range": range.key(),
        "ranges": usage_ranges(),
        "since": table.since,
        "until": table.until,
        "first": table.first,
        // Both ends carry their date, as on the terminal's usage screen, and
        // today begins at its first request rather than at midnight.
        "title": format!(
            "usage — {} .. {}",
            logfmt::datetime(table.starts(range)),
            logfmt::datetime(table.until)
        ),
        "rows": table.rows.iter().map(usage_row).collect::<Vec<_>>(),
        "total": usage_row(&table.total),
        "unpriced": table.unpriced,
        "blind": table.blind,
        "cut": table.cut,
        "notes": spend::notes(table),
    })
}

fn usage_row(row: &spend::Row) -> Value {
    json!({
        "model": row.model,
        "tier": row.tier,
        "requests": row.requests,
        "prompt": row.prompt,
        "cached": row.cached,
        "cache_write": row.cache_write,
        "cache_write_5m": row.cache_write_5m,
        "cache_write_1h": row.cache_write_1h,
        "cache_write_30m": row.cache_write_30m,
        "cache_write_12h": row.cache_write_12h,
        "write_unreported": row.write_unreported,
        "write_unknown": row.write_unknown,
        "write_fallback": row.write_fallback,

        "unreported": row.unreported,
        "completion": row.completion,
        "reasoning": row.reasoning,
        "long": row.long,
        "uncached": row.uncached(),
        "hit_rate": row.hit_rate(),
        "charge": row.charge.map(|charge| json!({
            "input": charge.input,
            "cache_read": charge.cache_read,
            "cache_write": charge.cache_write,
            "cache_write_5m": charge.cache_write_5m,
            "cache_write_1h": charge.cache_write_1h,
            "cache_write_30m": charge.cache_write_30m,
            "cache_write_12h": charge.cache_write_12h,

            "output": charge.output,
            "total": charge.total(),
        })),
        "cost": row.cost(),
    })
}

/// The report as data, and as the exact `--report` text when asked for.
pub fn report(report: &Report, text: bool) -> Value {
    json!({
        "db": report.db.display().to_string(),
        "from": report.from,
        "to": report.to,
        "window": format!(
            "{} .. {}",
            logfmt::datetime(report.from),
            logfmt::datetime(report.to)
        ),
        "span": logfmt::span(report.since),
        "model": report.model,
        "rows": report.rows.iter().map(report_row).collect::<Vec<_>>(),
        "total": report.total.as_ref().map(report_row),
        "tcp_by_upstream": report.tcp_by_upstream,
        "trouble": report.trouble.iter().map(|line| {
            let mut entry = match &line.entry {
                Trouble::Request { ts, status, model, method, path, received, complete } => json!({
                    "ts": ts,
                    "kind": "request",
                    "status": status,
                    "model": model,
                    "method": method,
                    "path": path,
                    "received": received,
                    "complete": complete,
                }),
                Trouble::Log { ts, level, message } => json!({
                    "ts": ts,
                    "kind": "log",
                    "level": logfmt::Level::from_stored(*level).name(),
                    "message": message,
                }),
            };
            entry["text"] = Value::String(line.text.clone());
            entry
        }).collect::<Vec<_>>(),
        "text": text.then(|| report::render_text(report)),
    })
}

/// Timings are stored in milliseconds; the page gets seconds like everywhere.
fn report_row(row: &report::Row) -> Value {
    let seconds = |ms: Option<f64>| ms.map(|ms| ms / 1000.0);
    let counts = &row.counts;
    json!({
        "model": counts.model,
        "requests": counts.requests,
        "ok": counts.ok,
        "redirect": counts.redirect,
        "client": counts.client,
        "server": counts.server,
        "truncated": counts.truncated,
        "reused": counts.reused,
        "body": counts.body,
        "wire": counts.wire,
        "received": counts.received,
        "received_wire": counts.received_wire,
        "saved": row.saved(),
        "down_saved": row.down_saved(),
        "ttfb_p50": seconds(row.ttfb_p50),
        "ttfb_p95": seconds(row.ttfb_p95),
        "up_p50": seconds(row.up_p50),
        "up_p95": seconds(row.up_p95),
        "conn_mean": seconds(row.conn_mean),
    })
}

pub fn error(message: &str) -> Value {
    json!({ "error": message })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forwarder::Coding;
    use http::Method;
    use std::sync::Arc;

    fn sample(method: Method, path: &str, model: &str) -> Event {
        Event::Request(Arc::new(RequestRecord {
            stamp: "12:00:00".into(),
            upstream: "agy".into(),
            model: model.into(),
            tier: None,
            method,
            path: path.into(),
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
            upstream_encoding: "identity".into(),
            agent_encoding: None,
            download: None,
            max_gap: None,
            stream_timing: None,
            complete: true,
            usage: None,
            flight: None,
        }))
    }

    #[cfg(feature = "tui")]
    #[test]
    fn remote_upload_counters_round_trip_and_accept_older_consoles() {
        use crate::remote::wire::Metrics;

        let mut board = Board::new();
        board.recorded = true;
        for wire_len in [0, 1_024] {
            let mut turn = sample(Method::POST, "/completions", "mixed");
            let Event::Request(record) = &mut turn else {
                unreachable!()
            };
            let record = Arc::make_mut(record);
            record.body_len = 4_096;
            record.wire_len = wire_len;
            board.observe(&turn);
        }
        board.tick_recorded(&crate::watch::Window::default());
        let mut payload = json!({
            "totals": totals(&board),
            "counts": counts(&board),
            "latency": latency(&board),
            "models": models(&board),
        });
        assert_eq!(payload["models"][0]["saved"], 3_072);
        let decode = |data| {
            let mut metrics: Metrics = serde_json::from_value(data).unwrap();
            (
                metrics.totals,
                metrics.models.pop().unwrap().into_row().view,
            )
        };
        let (current, model) = decode(payload.clone());
        assert_eq!(current.body_bytes, 8_192);
        assert_eq!(current.unsent_body_bytes, 4_096);
        assert_eq!(model.saved_bytes(), 3_072);

        payload["totals"]
            .as_object_mut()
            .unwrap()
            .remove("unsent_body_bytes");
        payload["models"][0]
            .as_object_mut()
            .unwrap()
            .remove("unsent_body_bytes");
        let (legacy, model) = decode(payload);
        assert_eq!(legacy.unsent_body_bytes, 0);
        assert_eq!(model.unsent_body_bytes, 0);
    }

    #[test]
    fn events_preserve_optional_tcp_counters() {
        let mut request = sample(Method::POST, "/messages", "model-a");
        assert!(event(1, 1.0, &request)["tcp_stats"].is_null());
        let stats = crate::telemetry::TcpStats {
            retrans_segments: 1,
            retrans_bytes: Some(1200),
            rwnd_limited_us: 0,
            busy_us: 1456,
        };
        let Event::Request(record) = &mut request else {
            unreachable!()
        };
        Arc::make_mut(record).tcp_stats = Some(stats);
        let payload = event(2, 1.0, &request);
        assert_eq!(
            payload["tcp_stats"],
            json!({
                "retrans_segments": 1, "retrans_bytes": 1200, "rwnd_limited_us": 0, "busy_us": 1456
            })
        );
        #[cfg(feature = "tui")]
        {
            let decode = |payload| {
                let wire: crate::remote::wire::WireEvent = serde_json::from_value(payload).unwrap();
                let Event::Request(remote) = wire.into_event() else {
                    unreachable!()
                };
                remote.tcp_stats
            };
            assert_eq!(decode(payload.clone()), Some(stats));
            let mut old = payload;
            old.as_object_mut().unwrap().remove("tcp_stats");
            assert_eq!(decode(old), None);
        }
    }

    #[test]
    fn event_decode_uses_the_same_stream_clock_in_the_browser_and_remote_tui() {
        use crate::telemetry::{StreamTiming, TokenProgress};
        use crate::usage::Usage;

        let mut turn = sample(
            Method::POST,
            "/v1/endpoints/123:streamGenerateContent?alt=sse",
            "",
        );
        let Event::Request(record) = &mut turn else {
            unreachable!()
        };
        let record = Arc::make_mut(record);
        record.download = Some(0.75);
        record.stream_timing = Some(StreamTiming {
            span: 1.5,
            max_gap: 1.3,
            chunks: 7,
            token_progress: None,
        });
        record.usage = Some(Usage {
            completion: 120,
            ..Usage::default()
        });
        let json = event(1, 1.0, &turn);
        assert_eq!(json["decode"], json!({"rate": 80.0, "approx": true}));
        assert_eq!(
            json["stream_timing"],
            json!({"span": 1.5, "max_gap": 1.3, "chunks": 7})
        );

        // Measured token progress is serialized and wins over the span estimate.
        let Event::Request(record) = &mut turn else {
            unreachable!()
        };
        let record = Arc::make_mut(record);
        record.stream_timing = Some(StreamTiming {
            span: 7.5,
            max_gap: 1.3,
            chunks: 9,
            token_progress: Some(TokenProgress {
                start_at: 0.2,
                start_tokens: 20,
                end_at: 1.2,
                end_tokens: 120,
            }),
        });
        let measured = event(2, 1.0, &turn);
        assert_eq!(measured["decode"], json!({"rate": 100.0, "approx": false}));
        assert_eq!(
            measured["stream_timing"],
            json!({
                "span": 7.5,
                "max_gap": 1.3,
                "chunks": 9,
                "token_progress": {
                    "start_at": 0.2,
                    "start_tokens": 20,
                    "end_at": 1.2,
                    "end_tokens": 120,
                }
            })
        );

        #[cfg(feature = "tui")]
        {
            let remote_rate = |payload| {
                let wire: crate::remote::wire::WireEvent = serde_json::from_value(payload).unwrap();
                let Event::Request(remote) = wire.into_event() else {
                    panic!("expected a request")
                };
                serde_json::to_value(board::decode_rate(&remote)).unwrap()
            };
            assert_eq!(remote_rate(json.clone()), json["decode"]);
            assert_eq!(remote_rate(measured.clone()), measured["decode"]);
            // A console older than the new timing fields sends stream timing
            // without chunks or token_progress; serde defaults fill them in.
            let mut legacy = json.clone();
            legacy.as_object_mut().unwrap().remove("decode");
            legacy["stream_timing"]
                .as_object_mut()
                .unwrap()
                .remove("chunks");
            assert_eq!(remote_rate(legacy), json["decode"]);
            // A fully legacy event without stream timing reports no rate.
            let mut old = json;
            old.as_object_mut().unwrap().remove("decode");
            old.as_object_mut().unwrap().remove("stream_timing");
            assert_eq!(remote_rate(old), Value::Null);
        }
    }

    #[test]
    fn antigravity_events_share_tui_quiet_and_known_route_rules() {
        let startup = event(
            1,
            1.0,
            &sample(
                Method::POST,
                "/v1internal:fetchAvailableModels?alt=json",
                "",
            ),
        );
        assert_eq!(startup["catalog"], true);
        assert_eq!(startup["quiet"], true);
        assert_eq!(startup["route_known"], false);

        let analytics = event(
            2,
            1.5,
            &sample(
                Method::POST,
                "/backend-api/codex/analytics-events/events",
                "",
            ),
        );
        assert_eq!(analytics["catalog"], true);
        assert_eq!(analytics["quiet"], true);

        let turn = event(
            3,
            2.0,
            &sample(
                Method::POST,
                "/v1internal:streamGenerateContent?alt=sse",
                "gemini-4-neon-high",
            ),
        );
        assert_eq!(turn["catalog"], false);
        assert_eq!(turn["quiet"], false);
        assert_eq!(turn["route_known"], true);
        assert_eq!(turn["route"], "POST ..:streamGenerateContent");
        assert_eq!(turn["path"], "/v1internal:streamGenerateContent");

        let bg_abort = event(
            4,
            3.0,
            &Event::Log {
                stamp: "12:00:01".into(),
                level: logfmt::Level::Info,
                message: "GET /backend-api/ps/plugins/tooling-state/turtle -> upstream=chatgpt reason=client_disconnect phase=response_headers elapsed=0.128s | agent left before the first byte".into(),
            },
        );
        assert_eq!(bg_abort["quiet"], true);

        let turn_abort = event(
            5,
            4.0,
            &Event::Log {
                stamp: "12:00:02".into(),
                level: logfmt::Level::Info,
                message: "POST /responses -> 200 | upstream=codex reason=client_disconnect phase=response_body elapsed=5.000s".into(),
            },
        );
        assert_eq!(turn_abort["quiet"], false);
    }
}
