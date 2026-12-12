//! `--daemon`, against the real binary: the launcher's readiness handshake,
//! the control flags, and the rows the whole session leaves behind.
//!
//! The upstream is the loopback mock from `common`, aimed at the child through
//! `PORTWAY_UPSTREAMS`, so nothing here needs the internet. The
//! launcher forks, so this test drives three processes: the forwarder, its
//! parent (which exits right away) and the mock, which lives in this one.

mod common;

use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use common::{Fwd, Health, Reply, free_port, upstream};
use portway::store::{DB_FILE, PID_FILE};
use rusqlite::{Connection, OpenFlags};

const BIN: &str = env!("CARGO_BIN_EXE_portway");

/// One data dir per test: the daemon and the assertions never share a file
/// with another test, and a rerun starts clean.
fn data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("portway-daemon-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn write_config(dir: &Path, upstreams: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let config = dir.join("test.toml");
    let models: std::collections::BTreeMap<_, _> = upstreams
        .split(',')
        .map(|entry| entry.split_once('=').unwrap())
        .collect();
    std::fs::write(
        &config,
        format!(
            "[models]\n{}",
            models
                .iter()
                .map(|(k, v)| format!("{k:?} = {v:?}\n"))
                .collect::<String>()
        ),
    )
    .unwrap();
    config
}

fn launch(dir: &Path, port: u16, upstreams: &str) -> Output {
    let config = write_config(dir, upstreams);
    Command::new(BIN)
        .arg("--config")
        .arg(config)
        .arg("--daemon")
        .arg("--data-dir")
        .arg(dir)
        .arg("--port")
        .arg(port.to_string())
        .output()
        .expect("the forwarder binary runs")
}

/// The one-shot flags, which take the pid file and nothing else.
fn oneshot(dir: &Path, flag: &str) -> Output {
    Command::new(BIN)
        .arg(flag)
        .arg("--data-dir")
        .arg(dir)
        .output()
        .expect("the forwarder binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// `daemon started (pid N), logging to …` → N.
fn launched_pid(output: &Output) -> i32 {
    let line = stdout(output);
    let pid = line
        .split_once("daemon started (pid ")
        .and_then(|(_, rest)| rest.split_once(')'))
        .unwrap_or_else(|| panic!("no pid in {line:?}"))
        .0;
    pid.parse().unwrap_or_else(|_| panic!("no pid in {line:?}"))
}

/// Whether `pid` still runs. A daemon that has exited stays a zombie until
/// init reaps it — its parent is init, not this test — and `kill -0` succeeds
/// on a zombie on both Linux and macOS, so the state is read instead.
fn running(pid: i32) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("run ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// The daemon releases its pid file's lock *before* its last instructions run:
/// `--stop` returns on that release, and the process only goes after `main`
/// returns. On a loaded machine that tail outlives the stop, so waiting it out
/// is this helper's job — bounded, so a daemon that really hangs still fails.
async fn wait_for_exit(pid: i32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if !running(pid) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pid {pid} is still running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The daemon binds its listener before it reports ready, so this is normally
/// instant; the loop is for a slow machine, not for a race.
async fn wait_for_listener(port: u16) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon never bound port {port}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The log file is written by the daemon's own thread; a line appears shortly
/// after whatever produced it.
async fn wait_for_log(dir: &Path, needle: &str) -> String {
    let path = dir.join(portway::store::LOG_FILE);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no {needle:?} in {}:\n{text}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn open_db(dir: &Path) -> Connection {
    Connection::open_with_flags(dir.join(DB_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("the recorder created db.sqlite3")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_starts_serves_records_and_stops() {
    let upstream = upstream(Health::Json(vec!["zstd"]), Reply::Ok).await;
    let dir = data_dir("lifecycle");
    let port = free_port();
    let upstreams = format!("model-zeta={}", upstream.base);

    let launched = launch(&dir, port, &upstreams);
    assert!(
        launched.status.success(),
        "launcher: {} / {}",
        stdout(&launched),
        stderr(&launched)
    );
    let pid = launched_pid(&launched);
    let _cleanup = Cleanup(dir.clone());
    assert!(
        stdout(&launched).contains(&dir.join(portway::store::LOG_FILE).display().to_string()),
        "the launcher names the log file: {}",
        stdout(&launched)
    );

    // The pid file holds the pid the launcher was told about.
    let stored: i32 = std::fs::read_to_string(dir.join(PID_FILE))
        .expect("the daemon wrote its pid file")
        .trim()
        .parse()
        .unwrap();
    assert_eq!(stored, pid);

    wait_for_listener(port).await;
    let forwarder = Fwd {
        base: format!("http://127.0.0.1:{port}"),
    };
    let health = forwarder.get("/__portway/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["mode"], "router");

    // Comfortably over --min-bytes, so the negotiated coding is exercised too.
    let body = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": "model-zeta",
            "messages": [{"role": "user", "content": "daemon test ".repeat(200)}],
        }))
        .unwrap(),
    );
    let answer = forwarder.post("/v1/chat/completions", body).await;
    assert_eq!(answer.status, 200, "{:?}", answer.json());
    assert_eq!(upstream.calls().len(), 1, "the mock upstream saw the relay");

    let status = oneshot(&dir, "--status");
    assert!(status.status.success(), "{}", stderr(&status));
    assert_eq!(stdout(&status), format!("portway: running (pid {pid})"));

    let reload = oneshot(&dir, "--reload");
    assert!(reload.status.success(), "{}", stderr(&reload));
    wait_for_log(&dir, "SIGHUP: log reopened").await;

    let stop = oneshot(&dir, "--stop");
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert_eq!(stdout(&stop), format!("portway: stopped (pid {pid})"));
    assert!(
        !dir.join(PID_FILE).exists(),
        "the pid file outlived the daemon"
    );
    wait_for_exit(pid).await;

    let not_running = oneshot(&dir, "--status");
    assert!(!not_running.status.success());
    assert!(
        stderr(&not_running).contains("not running"),
        "{}",
        stderr(&not_running)
    );

    // What the session left behind: the relay, and the lines the log printed.
    let db = open_db(&dir);
    let (model, code, complete, body_len, wire_len, received, coding): (
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = db
        .query_row(
            "SELECT model, status, complete, body_len, wire_len, received, coding FROM requests",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .expect("the relay is recorded");
    assert_eq!(model, "model-zeta");
    assert_eq!(code, 200);
    assert_eq!(complete, 1);
    assert!(body_len > 1024, "body_len {body_len}");
    assert!(wire_len < body_len, "{body_len} went out as {wire_len}");
    assert!(received > 0, "received {received}");
    assert_eq!(coding, "zstd");

    let logs: Vec<(i64, String)> = db
        .prepare("SELECT level, message FROM logs ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!logs.is_empty(), "the log lines were recorded");
    assert!(
        logs.iter()
            .any(|(_, message)| message.contains("SIGHUP: log reopened")),
        "{logs:?}"
    );
    assert!(
        logs.iter().any(|(_, message)| message.contains("stopping")),
        "{logs:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_replaces_routes_from_the_config_file() {
    let first = upstream(Health::Json(vec!["zstd"]), Reply::Ok).await;
    let second = upstream(Health::Json(vec!["zstd"]), Reply::Ok).await;
    let dir = data_dir("reload-routes");
    let port = free_port();
    let first_routes = format!("model-old={}", first.base);

    let launched = launch(&dir, port, &first_routes);
    assert!(
        launched.status.success(),
        "launcher: {} / {}",
        stdout(&launched),
        stderr(&launched)
    );
    let pid = launched_pid(&launched);
    let _cleanup = Cleanup(dir.clone());
    wait_for_listener(port).await;
    let forwarder = Fwd {
        base: format!("http://127.0.0.1:{port}"),
    };

    let old = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": "model-old",
            "messages": [{"role": "user", "content": "before reload ".repeat(200)}],
        }))
        .unwrap(),
    );
    assert_eq!(
        forwarder.post("/v1/chat/completions", old).await.status,
        200
    );
    assert_eq!(first.calls().len(), 1);

    let second_routes = format!("model-new={}", second.base);
    write_config(&dir, &second_routes);
    let reload = oneshot(&dir, "--reload");
    assert!(reload.status.success(), "{}", stderr(&reload));
    wait_for_log(&dir, "SIGHUP: configuration reloaded (1 route(s))").await;

    let models = forwarder.get("/v1/models").await.json();
    assert_eq!(models["data"][0]["id"], "model-new");

    let new = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": "model-new",
            "messages": [{"role": "user", "content": "after reload ".repeat(200)}],
        }))
        .unwrap(),
    );
    assert_eq!(
        forwarder.post("/v1/chat/completions", new).await.status,
        200
    );
    assert_eq!(second.calls().len(), 1);

    let stale = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model": "model-old",
            "messages": [],
        }))
        .unwrap(),
    );
    assert_eq!(
        forwarder
            .post("/v1/chat/completions", stale)
            .await
            .status
            .as_u16(),
        400
    );
    assert_eq!(first.calls().len(), 1);

    let stop = oneshot(&dir, "--stop");
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert_eq!(stdout(&stop), format!("portway: stopped (pid {pid})"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_daemon_on_the_same_data_dir_is_refused() {
    let upstream = upstream(Health::JsonBare, Reply::Ok).await;
    let dir = data_dir("second");
    let upstreams = format!("model-zeta={}", upstream.base);

    let first = launch(&dir, free_port(), &upstreams);
    assert!(first.status.success(), "{}", stderr(&first));
    let pid = launched_pid(&first);

    let second = launch(&dir, free_port(), &upstreams);
    assert!(!second.status.success(), "a second daemon started");
    let refused = stderr(&second);
    assert!(
        refused.contains(&format!("already running (pid {pid})")),
        "{refused}"
    );
    assert!(
        refused.contains(PID_FILE),
        "the pid file is named: {refused}"
    );

    let stop = oneshot(&dir, "--stop");
    assert!(stop.status.success(), "{}", stderr(&stop));
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_without_a_daemon_exits_nonzero() {
    let dir = data_dir("no-pid");

    let stop = oneshot(&dir, "--stop");
    assert_eq!(stop.status.code(), Some(1), "{}", stdout(&stop));
    assert!(stderr(&stop).contains("no pid file"), "{}", stderr(&stop));

    let status = oneshot(&dir, "--status");
    assert_eq!(status.status.code(), Some(1));
    assert!(
        stderr(&status).contains("no pid file"),
        "{}",
        stderr(&status)
    );
}

/// A daemon unlinks its pid file on the way out and releases the lock only
/// once the rest of its shutdown is done. `--stop` must wait for the second: a
/// stop that returns on the first lets the next launch overlap the old
/// process. This test stands in for the daemon, so the two moments can be told
/// apart.
#[tokio::test(flavor = "multi_thread")]
async fn stop_waits_for_the_lock_not_the_pid_file() {
    let dir = data_dir("stop-lock");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(PID_FILE);
    // Something for --stop to signal that is not this test process, spawned
    // before the pid file is open so the child never holds a copy of it.
    let mut target = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = target.id();

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{pid}").unwrap();
    assert_eq!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );

    // Once signalled, the path goes at once and the lock only after the rest
    // of the shutdown, three of --stop's polls later.
    let released = Arc::new(AtomicBool::new(false));
    let exiting = {
        let (path, released) = (path.clone(), Arc::clone(&released));
        std::thread::spawn(move || {
            target.wait().unwrap();
            std::fs::remove_file(&path).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            released.store(true, Ordering::SeqCst);
            drop(file);
        })
    };

    let stop = oneshot(&dir, "--stop");
    assert!(
        released.load(Ordering::SeqCst),
        "--stop returned before the lock was released"
    );
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert_eq!(stdout(&stop), format!("portway: stopped (pid {pid})"));
    exiting.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = oneshot(&self.0, "--stop");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_reload_updates_origin_policy_and_decoder_limits_together() {
    let origin = upstream(Health::JsonBare, Reply::RejectEncoded).await;
    let dir = data_dir("reload-origin");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("receive.toml");
    let write = |mode: &str, limits: &str| {
        std::fs::write(
            &path,
            format!(
                "upstream={:?}\n{limits}\n[receiver.origin_compression]\nmode={mode:?}\n",
                origin.base
            ),
        )
        .unwrap();
    };
    write("off", "");
    let port = free_port();
    let launched = Command::new(BIN)
        .arg("receive")
        .arg("--config")
        .arg(&path)
        .arg("--daemon")
        .arg("--data-dir")
        .arg(&dir)
        .arg("--port")
        .arg(port.to_string())
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", stderr(&launched));
    let _cleanup = Cleanup(dir.clone());
    wait_for_listener(port).await;
    let client = Fwd {
        base: format!("http://127.0.0.1:{port}"),
    };
    let body = Bytes::from("reload receiver ".repeat(1000));
    assert_eq!(client.post("/v1/messages", body.clone()).await.status, 200);
    assert!(!origin.calls()[0].has("content-encoding"));
    let reload = async |mode: &str, limits: &str| {
        write(mode, limits);
        assert!(oneshot(&dir, "--reload").status.success());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let stats = client.get("/__portway/stats").await.json();
                if stats["upstreams"]["upstream"]["origin_compression"]["mode"] == mode {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    for mode in ["auto", "off"] {
        reload(mode, "").await;
        assert_eq!(client.post("/v1/messages", body.clone()).await.status, 200);
    }
    let calls = origin.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1].header("content-encoding"), Some("gzip"));
    assert!(!calls[2].has("content-encoding"));
    assert!(!calls[3].has("content-encoding"));
    assert_eq!(origin.probes(), 0);

    // Once the new origin policy is visible, both limits must be in effect.
    reload(
        "auto",
        "[receiver]\ndictionary_bytes=0\nmax_body_bytes=8192\n\
         min_dictionary_bytes=1024\nmax_dictionary_bytes=8192",
    )
    .await;
    let capabilities = client.get("/__portway/capabilities").await;
    assert_eq!(capabilities.status, 200);
    assert_eq!(capabilities.header("x-request-dictionary"), None);
    assert_eq!(client.post("/v1/messages", body).await.status, 413);
    assert_eq!(origin.calls().len(), 4);
}

/// A daemon told to stop while it is still negotiating with an upstream that
/// does not answer stops the orderly way, at once: the probe is abandoned,
/// not waited out, and the signal is handled rather than killing the process
/// before it can flush its recorder and say so in its log.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_stopped_while_negotiating_stops_the_orderly_way() {
    // Takes connections and never answers them: the /health probe hangs.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let upstreams = format!("model-zeta=http://{}", silent.local_addr().unwrap());
    let dir = data_dir("negotiating");
    let port = free_port();

    let launched = launch(&dir, port, &upstreams);
    assert!(
        launched.status.success(),
        "launcher: {} / {}",
        stdout(&launched),
        stderr(&launched)
    );
    let pid = launched_pid(&launched);
    let _cleanup = Cleanup(dir.clone());

    let started = std::time::Instant::now();
    let stop = oneshot(&dir, "--stop");
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the stop waited {:?} for the probe",
        started.elapsed()
    );
    wait_for_exit(pid).await;
    wait_for_log(&dir, "stopping").await;
    drop(silent);
}
