//! Socket-level tests for sender tuning options: large-body first-sighting
//! seeding, sender ring limits and LRU touch, and warm idle pool limits that
//! belong to one router rather than to the process.

use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full};
use portway_core::pool::PoolConfig;
use portway_core::{ForwarderConfig, Receiver, ReceiverConfig, Router, relay::OutBody, server};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Barrier;

struct Chain {
    receiver: Arc<Receiver>,
    sender: Arc<Router>,
    origin_bodies: Arc<Mutex<Vec<Bytes>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Chain {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

/// A sender, a receiver and an origin on loopback. With `together`, the
/// origin answers its POSTs only once that many are waiting, so that many
/// requests are in flight at the same moment whatever the scheduler does.
async fn chain(config: &ForwarderConfig, together: Option<usize>) -> Chain {
    let gate = together.map(|requests| Arc::new(Barrier::new(requests)));
    let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_url = format!("http://{}", origin_listener.local_addr().unwrap());
    let origin_bodies = Arc::new(Mutex::new(Vec::new()));
    let sink = origin_bodies.clone();
    let origin_task = tokio::spawn(server::serve_with(
        origin_listener,
        Arc::default(),
        move |request| {
            let sink = sink.clone();
            let gate = gate.clone();
            async move {
                let (parts, body) = request.into_parts();
                let raw = portway_core::body::collect_raw(body, 64 << 20)
                    .await
                    .unwrap();
                if parts.method == http::Method::POST {
                    sink.lock().unwrap().push(raw.clone());
                    if let Some(gate) = gate {
                        gate.wait().await;
                    }
                }
                Response::builder()
                    .status(200)
                    .body(OutBody::fixed(raw))
                    .unwrap()
            }
        },
    ));

    let next = Router::single(
        &ForwarderConfig {
            level: config.level,
            coding: config.coding,
            ..ForwarderConfig::default()
        },
        &origin_url,
        None,
    )
    .unwrap();
    let receiver = Receiver::new(ReceiverConfig {
        min_dictionary_bytes: 32,
        ..ReceiverConfig::default()
    })
    .unwrap();
    let recv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let recv_url = format!("http://{}", recv_listener.local_addr().unwrap());
    let recv_task = tokio::spawn(server::serve_receiver(
        recv_listener,
        next,
        receiver.clone(),
    ));

    let sender = Router::single(config, &recv_url, None).unwrap();
    sender.negotiate_all().await;
    Chain {
        receiver,
        sender,
        origin_bodies,
        tasks: vec![origin_task, recv_task],
    }
}

async fn send(router: &Arc<Router>, body: Bytes) -> Bytes {
    let response = router
        .clone()
        .handle(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("authorization", "Bearer test-key")
                .body(Full::new(body))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), 200);
    response.into_body().collect().await.unwrap().to_bytes()
}

/// Builds a valid chat JSON body with `messages` grown by one user item per turn.
fn turn_body(extra_turns: &str) -> Bytes {
    let shared = "common-context-block-0123456789abcdef-".repeat(60_000);
    Bytes::from(format!(
        "{{\"model\":\"model-a\",\"messages\":[{{\"role\":\"user\",\"content\":\"{shared}\"}}{extra_turns}]}}"
    ))
}

fn hits(receiver: &Receiver) -> u64 {
    receiver.snapshot()["dict_hits"].as_u64().unwrap()
}

#[tokio::test]
async fn seed_large_first_turn_applies_per_router() {
    // Stock default: first large sighting is not stored, so the second turn is
    // still not a delta hit; the third turn hits.
    let cfg_stock = ForwarderConfig {
        level: 3,
        seed_large_first_turn: false,
        ..ForwarderConfig::default()
    };
    let stock = chain(&cfg_stock, None).await;
    let first = turn_body("");
    assert_eq!(send(&stock.sender, first.clone()).await, first);
    assert_eq!(hits(&stock.receiver), 0);
    send(
        &stock.sender,
        turn_body(",{\"role\":\"user\",\"content\":\"t2\"}"),
    )
    .await;
    assert_eq!(hits(&stock.receiver), 0);
    send(
        &stock.sender,
        turn_body(",{\"role\":\"user\",\"content\":\"t2\"},{\"role\":\"user\",\"content\":\"t3\"}"),
    )
    .await;
    assert!(hits(&stock.receiver) >= 1);
    let expected_stock: Vec<Bytes> = (0..3)
        .map(|t| {
            turn_body(match t {
                0 => "",
                1 => ",{\"role\":\"user\",\"content\":\"t2\"}",
                _ => {
                    ",{\"role\":\"user\",\"content\":\"t2\"},{\"role\":\"user\",\"content\":\"t3\"}"
                }
            })
        })
        .collect();
    assert_eq!(
        stock.origin_bodies.lock().unwrap().as_slice(),
        expected_stock.as_slice()
    );

    // New router built in the same process with seed_large_first_turn=true:
    // turn 2 already hits. Proves per-instance settings rather than global state.
    let cfg_seed = ForwarderConfig {
        level: 3,
        seed_large_first_turn: true,
        ..ForwarderConfig::default()
    };
    let seeded = chain(&cfg_seed, None).await;
    assert_eq!(send(&seeded.sender, turn_body("")).await, turn_body(""));
    send(
        &seeded.sender,
        turn_body(",{\"role\":\"user\",\"content\":\"t2\"}"),
    )
    .await;
    assert_eq!(hits(&seeded.receiver), 1);
    assert_eq!(seeded.receiver.snapshot()["dict_misses"], 0);
}

/// Sixteen requests that the origin holds until all of them have arrived, so
/// the sender has sixteen connections open at once and returns all of them.
const BURST: usize = 16;

async fn burst(router: &Arc<Router>) {
    let mut requests = tokio::task::JoinSet::new();
    for i in 0..BURST {
        let router = router.clone();
        requests.spawn(async move {
            let body = Bytes::from(format!("payload-{i}-{}", "x".repeat(512)));
            assert_eq!(send(&router, body.clone()).await, body);
        });
    }
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(request) = requests.join_next().await {
            request.unwrap();
        }
    })
    .await
    .expect("the origin releases a full burst");
}

/// A connection returns to its pool just after its response ends, so wait for
/// the count rather than for a fixed time.
async fn idle_conns(router: &Router, expected: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let idle = router.idle_conns();
        if idle == expected || Instant::now() >= deadline {
            return idle;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn pool_limits_belong_to_one_router() {
    // The wide pool is built first: a process-wide limit would leak into the
    // routers built after it.
    let wide = chain(
        &ForwarderConfig {
            pool: PoolConfig {
                max_idle: 32,
                idle_timeout_seconds: 600,
            },
            ..ForwarderConfig::default()
        },
        Some(BURST),
    )
    .await;
    let stock = chain(&ForwarderConfig::default(), Some(BURST)).await;

    burst(&wide.sender).await;
    burst(&stock.sender).await;
    assert_eq!(idle_conns(&wide.sender, BURST).await, BURST);
    assert_eq!(idle_conns(&stock.sender, 8).await, 8);

    let later = chain(&ForwarderConfig::default(), Some(BURST)).await;
    burst(&later.sender).await;
    assert_eq!(idle_conns(&later.sender, 8).await, 8);
}

#[tokio::test]
async fn ring_limits_preserve_exact_round_trips() {
    let cfg = ForwarderConfig {
        level: 3,
        min_bytes: 64,
        ring_max_entries: Some(4),
        ring_max_entries_per_scope: Some(2),
        ring_max_bytes: Some(16 << 20),
        ring_ttl_seconds: Some(600),
        ..ForwarderConfig::default()
    };
    let c = chain(&cfg, None).await;
    for turn in 0..12u32 {
        let extra_turns: String = (0..=turn)
            .map(|t| {
                format!(
                    ",{{\"role\":\"user\",\"content\":\"turn-{t}-{}\"}}",
                    "history".repeat(256)
                )
            })
            .collect();
        let body = Bytes::from(format!(
            "{{\"model\":\"model-a\",\"messages\":[{{\"role\":\"user\",\"content\":\"seed\"}}{extra_turns}]}}"
        ));
        assert_eq!(send(&c.sender, body.clone()).await, body);
    }
    assert_eq!(c.receiver.snapshot()["dict_misses"], 0);
    assert!(
        hits(&c.receiver) >= 8,
        "snapshot={:?} stats={:?}",
        c.receiver.snapshot(),
        c.sender.routes()[0].1.view()
    );
}
