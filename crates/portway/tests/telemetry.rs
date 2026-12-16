//! The structured events an in-process observer (the `--tui` dashboard) sees.
//!
//! Own test binary, and serialized inside it: the sink is process-wide, so a
//! concurrent test would find another one's events in the channel.

mod common;

use std::sync::mpsc::Receiver;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use common::{
    Health, Reply, USAGE_CACHED, USAGE_COMPLETION, USAGE_PROMPT, USAGE_REASONING, dead_base,
    forwarder, upstream,
};
use portway::forwarder::Coding;
use portway::logfmt::Level;
use portway::telemetry::{self, Event, RequestRecord, Sinks};
use portway::usage::Usage;
use std::sync::Arc;

static EVENTS: OnceLock<Mutex<Receiver<Event>>> = OnceLock::new();
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn events() -> &'static Mutex<Receiver<Event>> {
    EVENTS.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        assert!(
            telemetry::install(Sinks {
                tui: Some(sender.into()),
                ..Sinks::default()
            }),
            "the sink installs once"
        );
        Mutex::new(receiver)
    })
}

/// Everything queued right now. The guard never crosses an await.
fn drain() -> Vec<Event> {
    let receiver = events().lock().unwrap();
    let mut out = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        out.push(event);
    }
    out
}

/// Serializes the tests and hands each one an empty channel.
async fn sink() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = SERIAL.lock().await;
    let _ = drain();
    guard
}

/// The record is emitted when the relay ends, which is just after the client
/// has read the last byte — poll rather than race it.
async fn next_request() -> RequestRecord {
    for _ in 0..400 {
        for event in drain() {
            if let Event::Request(record) = event {
                return (*record).clone();
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no request record reached the sink");
}

fn chat_body(model: &str) -> Bytes {
    Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "에이전트 컨텍스트 ".repeat(5000)}],
        }))
        .unwrap(),
    )
}

#[tokio::test]
async fn a_finished_request_reaches_the_sink_with_both_sides_measured() {
    let _guard = sink().await;
    let up = upstream(Health::Json(vec!["zstd"]), Reply::GzipStream).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;

    let body = chat_body("model-alpha");
    let sent = body.len() as u64;
    fwd.post("/v1/chat/completions", body).await;
    let record = next_request().await;

    assert_eq!(record.model, "model-alpha");
    assert_eq!(record.method, http::Method::POST);
    assert_eq!(record.path, "/v1/chat/completions");
    assert_eq!(record.status, 200);
    assert_eq!(record.coding, Coding::Zstd);
    assert_eq!(record.body_len, sent);
    assert!(record.wire_len < record.body_len, "{record:?}");
    // The response arrived gzipped and left the forwarder identity, so the
    // decoded size has to exceed what came off the wire.
    assert_eq!(record.upstream_encoding, "gzip");
    assert!(record.received > record.received_wire, "{record:?}");
    assert!(record.complete, "a fully read body is complete: {record:?}");
    assert!(record.download.is_some(), "{record:?}");
    // The /health probe left a warm connection behind, so this rode it.
    assert!(record.reused(), "{record:?}");
    assert!(record.handshake().is_none(), "{record:?}");
}

#[tokio::test]
async fn an_agent_abort_leaves_the_record_incomplete() {
    let _guard = sink().await;
    let up = upstream(Health::Json(vec!["zstd"]), Reply::Endless).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;

    fwd.read_then_abort("/v1/chat/completions", chat_body("model-alpha"), 2)
        .await;
    let record = next_request().await;

    assert_eq!(record.status, 200);
    assert!(!record.complete, "an aborted stream is not complete");
    assert!(record.received > 0, "some frames did arrive: {record:?}");
}

/// The counts are lifted out of the answer itself, in both shapes an engine
/// sends them: the body of a buffered answer, and the last chunk of a stream.
#[tokio::test]
async fn the_counts_the_engine_reported_reach_the_record() {
    let _guard = sink().await;
    let buffered = upstream(Health::Json(vec!["zstd"]), Reply::UsageJson).await;
    let streamed = upstream(Health::Json(vec!["zstd"]), Reply::UsageStream).await;
    let fwd = forwarder(
        &[
            ("model-alpha", &buffered.base),
            ("model-zeta", &streamed.base),
        ],
        &[],
    )
    .await;

    let expected = Some(Usage {
        prompt: USAGE_PROMPT,
        cached: Some(USAGE_CACHED),
        completion: USAGE_COMPLETION,
        reasoning: Some(USAGE_REASONING),
        cache_write: None,
        cache_write_5m: None,
        cache_write_1h: None,
        cache_write_30m: None,
        cache_write_12h: None,
    });
    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    let buffered = next_request().await;
    assert_eq!(buffered.usage, expected, "a buffered answer");
    assert!(buffered.stream_timing.is_none());
    fwd.post("/v1/chat/completions", chat_body("model-zeta"))
        .await;
    // The streamed reply carries no cache detail, and reports the thinking
    // beside the totals instead of under `completion_tokens_details`.
    let streamed = next_request().await;
    let timing = streamed
        .stream_timing
        .expect("a streamed answer has a clock");
    assert!(timing.chunks > 0, "{streamed:?}");
    assert!(timing.token_progress.is_none(), "{streamed:?}");
    assert_eq!(
        streamed.usage,
        expected.map(|usage| Usage {
            cached: None,
            ..usage
        }),
        "a streamed answer"
    );
}

#[tokio::test]
async fn only_streaming_generation_responses_get_an_upstream_clock() {
    let _guard = sink().await;
    let vertex = "/v1/projects/p/locations/l/endpoints/123:streamGenerateContent";
    let buffered_vertex = "/v1/projects/p/locations/l/endpoints/123:generateContent";
    const OBJECT: &[&str] = &[
        r#"{"id":"stored","text":"event: response.completed\ndata: {}","#,
        r#""usage":{"prompt_tokens":20,"completion_tokens":120}}"#,
    ];
    const NDJSON: &[&str] = &[
        "{\"text\":\"hello\"}\n",
        "{\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n",
    ];
    const ARRAY: &[&str] = &[
        " \n[{\"candidates\":[]},",
        "{\"candidates\":[]},",
        "{\"usageMetadata\":{\"promptTokenCount\":20,\"candidatesTokenCount\":120}}]",
    ];
    const SSE: &[&str] = &[
        "data: {}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n\n",
    ];
    // The Codex Responses route can send named SSE events without Content-Type.
    // Both SSE field names can cross decoded body frames.
    const CODEX: &[&str] = &[
        "ev",
        "ent: response.created\r\nda",
        "ta: {}\r\n\r\nevent: response.completed\r\ndata: {\"response\":{\"usage\":{\"input_tokens\":20,\"output_tokens\":120}}}\r\n\r\n",
    ];
    for (method, path, mime, parts, measured) in [
        ("POST", "/responses", None, CODEX, true),
        ("POST", "/responses", Some("application/json"), SSE, true),
        ("POST", "/responses", None, OBJECT, false),
        ("GET", "/responses/stored", None, CODEX, false),
        (
            "POST",
            "/v1/chat/completions",
            Some("application/json"),
            OBJECT,
            false,
        ),
        (
            "GET",
            "/v1/responses/stored",
            Some("text/event-stream"),
            SSE,
            false,
        ),
        (
            "POST",
            buffered_vertex,
            Some("text/event-stream"),
            SSE,
            false,
        ),
        ("POST", vertex, Some("application/json"), OBJECT, false),
        (
            "POST",
            vertex,
            Some("application/json; charset=UTF-8"),
            ARRAY,
            true,
        ),
        (
            "POST",
            "/custom",
            Some("Application/X-Ndjson; charset=utf-8"),
            NDJSON,
            true,
        ),
    ] {
        let reply = Reply::TimedChunks {
            content_type: mime,
            parts,
            gap_ms: 600,
        };
        let up = upstream(Health::JsonBare, reply).await;
        let fwd = common::single(&up.base, &[]).await;
        let body = if method == "GET" {
            Bytes::new()
        } else {
            Bytes::from_static(b"{}")
        };
        let response = fwd.send(method, path, &[], body).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body.as_ref(), parts.concat().as_bytes());
        assert_eq!(
            response
                .headers
                .get("content-type")
                .map(|h| h.to_str().unwrap()),
            mime
        );
        let record = next_request().await;
        assert_eq!(record.usage.unwrap().completion, 120, "{record:?}");
        assert!(record.download.unwrap() >= 0.5, "{record:?}");
        assert_eq!(record.stream_timing.is_some(), measured, "{record:?}");
        if measured {
            let timing = record.stream_timing.unwrap();
            assert!(timing.span >= 0.5 && timing.max_gap >= 0.5, "{record:?}");
            assert!(timing.chunks > 0, "{record:?}");
            assert!(timing.token_progress.is_none(), "{record:?}");
        }
        #[cfg(any(feature = "tui", feature = "web"))]
        {
            let rate = portway::board::decode_rate(&record);
            assert_eq!(rate.is_some(), measured, "{record:?}");
            if let Some(rate) = rate {
                assert!(
                    rate.approx,
                    "final-only usage is estimated from the span: {record:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn usage_read_during_disconnect_grace_uses_the_whole_upstream_span() {
    let _guard = sink().await;
    let up = upstream(
        Health::JsonBare,
        Reply::TimedChunks {
            content_type: None,
            parts: &[
                "data: first\n\n",
                "data: second\n\n",
                "data: {\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n\n",
            ],
            gap_ms: 650,
        },
    )
    .await;
    let fwd = common::single(&up.base, &[]).await;
    fwd.read_then_abort("/v1/chat/completions", Bytes::from_static(b"{}"), 2)
        .await;
    let record = next_request().await;
    assert!(record.complete);
    assert_eq!(record.usage.unwrap().completion, 120);
    let delivery = record.download.unwrap();
    let stream = record.stream_timing.unwrap();
    assert!(delivery >= 0.5, "{record:?}");
    assert!(stream.span - delivery >= 0.5, "{record:?}");
    assert!(stream.chunks >= 3, "the grace chunk is counted: {record:?}");
    #[cfg(any(feature = "tui", feature = "web"))]
    {
        let rate = portway::board::decode_rate(&record).unwrap();
        assert!(rate.approx);
        assert_eq!(rate.tok_s, 120.0 / stream.span);
    }
}

/// Cumulative output tokens reported across chunks measure the decode rate.
#[tokio::test]
async fn token_progress_across_chunks_yields_a_measured_decode_rate() {
    let _guard = sink().await;
    let up = upstream(
        Health::JsonBare,
        Reply::TimedChunks {
            content_type: Some("text/event-stream"),
            parts: &[
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":10}}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n\n",
            ],
            gap_ms: 200,
        },
    )
    .await;
    let fwd = common::single(&up.base, &[]).await;
    let answer = fwd
        .post("/v1/chat/completions", Bytes::from_static(b"{}"))
        .await;
    assert_eq!(answer.status, 200);
    let record = next_request().await;
    assert!(record.complete, "{record:?}");
    let timing = record.stream_timing.expect("a stream has timing");
    assert!(timing.chunks >= 2, "{record:?}");
    let progress = timing
        .token_progress
        .expect("tokens advanced across chunks");
    assert_eq!((progress.start_tokens, progress.end_tokens), (10, 120));
    assert!(progress.end_at > progress.start_at, "{progress:?}");
    assert!(
        progress.end_at - progress.start_at < 0.5,
        "a short stream needs no cutoff: {progress:?}"
    );
    #[cfg(any(feature = "tui", feature = "web"))]
    {
        let rate = portway::board::decode_rate(&record).expect("a measured rate");
        assert!(!rate.approx, "{record:?}");
        let expected = 110.0 / (progress.end_at - progress.start_at);
        assert!(
            (rate.tok_s - expected).abs() <= expected * 1e-9,
            "rate {} vs {expected}",
            rate.tok_s
        );
    }
}

/// Output can precede the first complete usage report. The middle chunk only
/// reports input, so it must not move the clock at either end of the stream.
#[tokio::test]
async fn output_before_input_starts_the_clock_even_when_the_last_count_arrives_in_grace() {
    let _guard = sink().await;
    let up = upstream(
        Health::JsonBare,
        Reply::TimedChunks {
            content_type: Some("text/event-stream"),
            parts: &[
                "data: {\"usage\":{\"output_tokens\":10}}\n\n",
                "data: {\"usage\":{\"input_tokens\":20}}\n\n",
                "data: {\"usage\":{\"output_tokens\":120}}\n\n",
            ],
            gap_ms: 100,
        },
    )
    .await;
    let fwd = common::single(&up.base, &[]).await;
    for disconnect in [false, true] {
        let body = Bytes::from_static(b"{}");
        if disconnect {
            fwd.read_then_abort("/v1/messages", body, 2).await;
        } else {
            assert_eq!(fwd.post("/v1/messages", body).await.status, 200);
        }
        let record = next_request().await;
        let usage = record.usage.unwrap();
        assert_eq!((usage.prompt, usage.completion), (20, 120));
        let stream = record.stream_timing.unwrap();
        let progress = stream.token_progress.unwrap();
        assert_eq!((progress.start_tokens, progress.end_tokens), (10, 120));
        let elapsed = progress.end_at - progress.start_at;
        assert!((elapsed - stream.span).abs() < 1e-9, "{record:?}");
        if disconnect {
            assert!(elapsed > record.download.unwrap(), "{record:?}");
        }
        #[cfg(any(feature = "tui", feature = "web"))]
        {
            let rate = portway::board::decode_rate(&record).unwrap();
            assert!(!rate.approx);
            assert_eq!(rate.tok_s, 110.0 / elapsed);
        }
    }
}

#[tokio::test]
async fn a_downward_revision_keeps_final_usage_and_discards_measured_progress() {
    let _guard = sink().await;
    let up = upstream(
        Health::JsonBare,
        Reply::TimedChunks {
            content_type: Some("text/event-stream"),
            parts: &[
                "data: {\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":10}}\n\n",
                "data: {\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n\n",
                "data: {\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":20}}\n\n",
            ],
            gap_ms: 50,
        },
    )
    .await;
    let fwd = common::single(&up.base, &[]).await;
    fwd.post("/v1/chat/completions", Bytes::from_static(b"{}"))
        .await;
    let record = next_request().await;
    assert_eq!(record.usage.unwrap().completion, 20);
    let stream = record.stream_timing.unwrap();
    assert_eq!(stream.token_progress, None, "{record:?}");
    #[cfg(any(feature = "tui", feature = "web"))]
    {
        let rate = portway::board::decode_rate(&record).unwrap();
        assert!(rate.approx);
        assert_eq!(rate.tok_s, 20.0 / stream.span);
    }
}

/// A short stream whose usage only arrives in its last chunk gets a
/// span-based estimate: the old half-second cutoff is gone.
#[tokio::test]
async fn final_only_usage_on_a_short_stream_still_gets_an_estimated_rate() {
    let _guard = sink().await;
    let up = upstream(
        Health::JsonBare,
        Reply::TimedChunks {
            content_type: Some("text/event-stream"),
            parts: &[
                "data: {\"choices\":[]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":120}}\n\n",
            ],
            gap_ms: 100,
        },
    )
    .await;
    let fwd = common::single(&up.base, &[]).await;
    let answer = fwd
        .post("/v1/chat/completions", Bytes::from_static(b"{}"))
        .await;
    assert_eq!(answer.status, 200);
    let record = next_request().await;
    assert!(record.complete, "{record:?}");
    let timing = record.stream_timing.expect("a stream has timing");
    assert!(timing.chunks >= 2, "{record:?}");
    assert!(timing.token_progress.is_none(), "{record:?}");
    assert!(timing.span > 0.0 && timing.span < 0.5, "{record:?}");
    #[cfg(any(feature = "tui", feature = "web"))]
    {
        let rate = portway::board::decode_rate(&record).expect("an estimated rate");
        assert!(rate.approx, "{record:?}");
        assert_eq!(rate.tok_s, 120.0 / timing.span);
    }
}

#[tokio::test]
async fn the_stats_json_carries_the_live_fields_and_in_flight_settles_at_zero() {
    let _guard = sink().await;
    let up = upstream(Health::Json(vec!["zstd"]), Reply::GzipStream).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;

    let (up_before, down_before) = telemetry::core().socket_bytes();
    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    next_request().await;

    let mine = fwd.get("/__portway/stats").await.json()["upstreams"]["model-alpha"].clone();
    assert_eq!(mine["in_flight"], 0, "{mine}");
    assert_eq!(mine["requests"], 1, "{mine}");
    assert!(mine["down_bytes"].as_u64().unwrap() > 0, "{mine}");
    assert!(
        mine["down_bytes"].as_u64().unwrap() > mine["down_wire_bytes"].as_u64().unwrap(),
        "the gzipped response decodes larger: {mine}"
    );
    assert!(mine["saved_bytes"].as_i64().unwrap() > 0, "{mine}");

    let (up_after, down_after) = telemetry::core().socket_bytes();
    assert!(up_after > up_before, "upstream writes are counted");
    assert!(down_after > down_before, "upstream reads are counted");
}

#[tokio::test]
async fn log_records_go_to_the_sink_instead_of_stderr() {
    let _guard = sink().await;
    // An upstream nothing listens on: negotiation fails and warns.
    let _fwd = forwarder(&[("model-zeta", &dead_base())], &[]).await;

    let warning = drain()
        .into_iter()
        .find_map(|event| match event {
            Event::Log {
                level: Level::Warning,
                message,
                ..
            } => Some(message),
            _ => None,
        })
        .expect("the failed probe warns through the sink");
    assert!(warning.contains("/health.request_encodings"), "{warning}");
}

/// The record keeps the route and the model apart: the route is where the
/// request went, the model is what its body asked for. Under a single
/// upstream the route is `upstream` and the model is still the model, so a
/// price table keyed by model name applies; under a mount a request that
/// names no model records none.
#[tokio::test]
async fn a_record_names_its_route_and_the_model_the_body_asked_for() {
    let _serial = sink().await;
    let up = upstream(Health::JsonBare, Reply::Ok).await;

    let fwd = common::single(&up.base, &[]).await;
    fwd.post("/v1/messages", chat_body("claude-3")).await;
    let record = next_request().await;
    assert_eq!(
        (record.upstream.as_str(), record.model.as_str()),
        ("upstream", "claude-3")
    );

    let fwd = common::router(&[("codex", &up.base)], &[("model-alpha", &up.base)], &[]).await;
    fwd.post("/codex/responses", chat_body("gpt-x")).await;
    let record = next_request().await;
    assert_eq!(
        (record.upstream.as_str(), record.model.as_str()),
        ("codex", "gpt-x")
    );
    fwd.get("/codex/models?client_version=1").await;
    let record = next_request().await;
    assert_eq!(
        (record.upstream.as_str(), record.model.as_str()),
        ("codex", "")
    );
    assert_eq!(record.path, "/models");
    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    let record = next_request().await;
    assert_eq!(
        (record.upstream.as_str(), record.model.as_str()),
        ("model-alpha", "model-alpha")
    );
    let flights = Arc::new(portway::flights::Flights::default());
    let flight = flights.begin("codex", "gpt-x", &http::Method::POST, "/responses", 1);
    assert_eq!(
        (
            flight.view().upstream.as_str(),
            flight.view().model.as_str()
        ),
        ("codex", "gpt-x")
    );
}

#[tokio::test]
async fn antigravity_mount_records_model_wrapped_usage_and_quiet_startup_checks() {
    let _serial = sink().await;
    let origin = upstream(Health::JsonBare, Reply::AntigravityStream).await;
    let fwd = common::router(&[("agy", &origin.base)], &[], &[]).await;

    let body = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "project": "demo-project",
            "model": "gemini-4-neon-high",
            "request": {
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}]
            }
        }))
        .unwrap(),
    );
    let answer = fwd
        .send(
            "POST",
            "/agy/v1internal:streamGenerateContent?alt=sse",
            &[("authorization", "Bearer google-oauth-token")],
            body,
        )
        .await;
    assert_eq!(answer.status, 200);
    let sent = origin.last();
    assert_eq!(sent.path, "/v1internal:streamGenerateContent");
    assert_eq!(sent.query, "alt=sse");
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer google-oauth-token")
    );

    let turn = next_request().await;
    assert!(turn.stream_timing.is_some());
    assert_eq!(turn.upstream, "agy");
    assert_eq!(turn.model, "gemini-4-neon-high");
    assert_eq!(turn.path, "/v1internal:streamGenerateContent");
    assert_eq!(
        turn.usage,
        Some(Usage {
            prompt: USAGE_PROMPT,
            cached: Some(USAGE_CACHED),
            completion: USAGE_COMPLETION,
            reasoning: Some(USAGE_REASONING),
            ..Usage::default()
        })
    );
    #[cfg(any(feature = "tui", feature = "web"))]
    {
        assert_eq!(
            portway::board::route(&turn.method, &turn.path),
            ("POST ..:streamGenerateContent".to_string(), true)
        );
        assert!(!portway::board::background_lookup(&turn));
    }

    let lookup_origin = upstream(Health::JsonBare, Reply::Ok).await;
    let lookup_fwd = common::router(&[("agy", &lookup_origin.base)], &[], &[]).await;
    for (method, path) in [
        ("POST", "/agy/v1internal:fetchAvailableModels?alt=json"),
        ("POST", "/agy/v1internal:retrieveUserQuotaSummary"),
        ("POST", "/agy/v1internal:writeTrajectoryAcls"),
        ("GET", "/agy/v1internal/cascadeNuxes?alt=json"),
    ] {
        assert_eq!(
            lookup_fwd
                .send(method, path, &[], Bytes::from_static(b"{}"))
                .await
                .status,
            200
        );
        let record = next_request().await;
        assert_eq!(record.upstream, "agy");
        assert!(record.model.is_empty());
        #[cfg(any(feature = "tui", feature = "web"))]
        {
            assert!(portway::board::background_lookup(&record));
            assert!(portway::board::is_quiet(&record));
        }
    }
}

/// The tier a body names rides beside its model, through a mount and through
/// a `[models]` route alike, read from `service_tier` or from a `speed` that
/// outranks it; a body that names neither, as a vendor's standard class does,
/// records none.
#[tokio::test]
async fn a_record_keeps_the_tier_the_body_asked_for() {
    let _serial = sink().await;
    let up = upstream(Health::JsonBare, Reply::Ok).await;
    let fwd = common::router(&[("codex", &up.base)], &[("model-alpha", &up.base)], &[]).await;
    let tiered = |model: &str, tier: &str| {
        Bytes::from(
            serde_json::to_vec(&serde_json::json!({
                "model": model,
                "service_tier": tier,
                "input": "에이전트 컨텍스트 ".repeat(5000),
            }))
            .unwrap(),
        )
    };

    fwd.post("/codex/responses", tiered("gpt-x", "tier-a"))
        .await;
    let record = next_request().await;
    assert_eq!(
        (record.model.as_str(), record.tier.as_deref()),
        ("gpt-x", Some("tier-a"))
    );
    fwd.post("/codex/responses", chat_body("gpt-x")).await;
    assert_eq!(next_request().await.tier, None);
    let fast = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": "claude-x",
            "service_tier": "auto",
            "speed": "tier-c",
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .unwrap(),
    );
    fwd.post("/codex/v1/messages", fast).await;
    assert_eq!(next_request().await.tier.as_deref(), Some("tier-c"));
    fwd.post("/v1/chat/completions", tiered("model-alpha", "tier-b"))
        .await;
    let record = next_request().await;
    assert_eq!(
        (record.model.as_str(), record.tier.as_deref()),
        ("model-alpha", Some("tier-b"))
    );
}

/// An agent that stops reading at the answer's last event — Codex closes on
/// `response.completed` — leaves the upstream's EOF unread. The relay reads
/// on for a moment, so the answer is recorded whole, with its usage, and its
/// connection goes back to the pool. One whose body stays open past that
/// grace is cut, as an abort is.
#[tokio::test]
async fn an_answer_the_agent_stopped_reading_at_its_last_event_is_still_whole() {
    let _serial = sink().await;
    let up = upstream(Health::JsonBare, Reply::UsageStreamLingers(100)).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;
    let after_probe = up.connections();
    fwd.read_then_abort("/v1/chat/completions", chat_body("model-alpha"), 1)
        .await;
    let record = next_request().await;
    assert!(record.complete, "{record:?}");
    assert_eq!(record.usage.map(|usage| usage.prompt), Some(USAGE_PROMPT));
    // Read to its end, the connection is pooled: the next request dials nothing.
    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    let _ = next_request().await;
    assert_eq!(up.connections(), after_probe);

    let up = upstream(Health::JsonBare, Reply::UsageStreamLingers(5_000)).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;
    fwd.read_then_abort("/v1/chat/completions", chat_body("model-alpha"), 1)
        .await;
    let record = next_request().await;
    assert!(!record.complete, "{record:?}");
    assert!(record.usage.is_none(), "{record:?}");
}

/// The record keeps the longest the agent waited for the next chunk once the
/// answer had begun: here the idle gap the upstream left between its frames.
#[tokio::test]
async fn the_longest_silence_between_chunks_reaches_the_record() {
    let _serial = sink().await;
    let up = upstream(Health::JsonBare, Reply::ZstdChunks).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;
    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    let record = next_request().await;
    let gap = record.max_gap.expect("an answer that began has a gap");
    // The upstream waits 40ms after handing over its first frame; loopback
    // can only shave a little off that.
    assert!(gap >= 0.03, "{record:?}");
    assert!(gap <= record.download.unwrap(), "{record:?}");
}

/// The silence that counts is the one the agent sat through: the wait for
/// the body's end is a gap, but what the relay reads after the agent left is
/// not, however long it takes.
#[tokio::test]
async fn the_gap_ends_when_the_agent_does() {
    let _serial = sink().await;
    let up = upstream(Health::JsonBare, Reply::UsageStreamLingers(1_000)).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;

    fwd.post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    let waited = next_request().await;
    assert!(waited.max_gap.unwrap() >= 0.9, "{waited:?}");
    let stream = waited.stream_timing.unwrap();
    assert_eq!(stream.span, 0.0, "only one upstream body chunk");
    assert_eq!(stream.max_gap, 0.0);
    assert_eq!(stream.chunks, 1);
    assert!(stream.token_progress.is_none(), "{waited:?}");

    fwd.read_then_abort("/v1/chat/completions", chat_body("model-alpha"), 1)
        .await;
    let left = next_request().await;
    // Read on to its end after the agent went, so the answer is whole...
    assert!(left.complete, "{left:?}");
    // ...but the agent itself waited for none of that.
    assert!(left.max_gap.unwrap() < 0.5, "{left:?}");
}

#[tokio::test]
async fn cache_writes_survive_buffered_and_compressed_streaming_relays() {
    let _guard = sink().await;
    for reply in [Reply::CacheWriteJson, Reply::CacheWriteStream] {
        let up = upstream(Health::Json(vec!["zstd"]), reply).await;
        let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;
        fwd.post("/v1/messages", chat_body("model-alpha")).await;
        let usage = next_request().await.usage.unwrap();
        assert_eq!(
            (usage.prompt, usage.cached, usage.cache_write),
            (17812, Some(17000), Some(800))
        );
        assert_eq!(
            (usage.cache_write_5m, usage.cache_write_1h),
            (Some(500), Some(300))
        );
    }
}

#[tokio::test]
async fn kimi_header_lifetimes_split_the_body_total() {
    let _guard = sink().await;
    let up = upstream(Health::Json(vec!["zstd"]), Reply::KimiCacheWriteStream).await;
    let fwd = forwarder(&[("model-alpha", &up.base)], &[]).await;
    let answer = fwd
        .post("/v1/chat/completions", chat_body("model-alpha"))
        .await;
    // The headers still reach the agent: they are read, not consumed.
    assert_eq!(
        answer.header("msh-usage-cache-write-tokens-1h"),
        Some("4000")
    );
    let usage = next_request().await.usage.unwrap();
    assert_eq!(
        (usage.prompt, usage.cached, usage.cache_write),
        (12000, Some(4000), Some(7000))
    );
    assert_eq!(
        (usage.cache_write_5m, usage.cache_write_1h),
        (Some(3000), Some(4000))
    );
}
