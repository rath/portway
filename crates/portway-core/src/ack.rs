//! Upload timing that ends at the peer's acknowledgement, not at `write()`.
//!
//! `write()` returning only proves the local kernel took the bytes, which is
//! why small bodies used to read 0ms. The kernel's unACKed send-queue counter
//! draining to zero proves the far end's TCP has them all. That is still the
//! peer's *kernel*, not its application — the response proves that.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use crate::clock::PhaseClock;

/// Give up rather than hold a dup'd fd forever on a stalled path.
const DEADLINE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(2);
/// A shorter head start skips only a handful of polls, and its margin
/// shrinks toward the timer's own 1ms granularity.
const MIN_HEAD_START: Duration = Duration::from_millis(10);

const UNSET: u64 = u64::MAX;

/// The shortest acknowledgement round trip seen on one connection.
///
/// A send queue cannot empty sooner than one round trip after its last byte
/// was written, so looking at it before then only costs wakeups: at 2ms, a
/// 300ms path took 150 of them per request. The floor is the smallest of the
/// connection's handshake times and of every drain measured on it. Each of
/// those spans at least one round trip, so the watcher leaves the queue alone
/// for the first three quarters of the floor and polls from there.
///
/// The floor only falls, so a path that got slower costs polls and never
/// accuracy. The quarter is the margin for a path that got faster. When even
/// that is not enough, one upload reads as long as its head start and the
/// floor is measured again from scratch.
#[derive(Debug)]
pub(crate) struct AckFloor(AtomicU64);

impl Default for AckFloor {
    fn default() -> Self {
        AckFloor(AtomicU64::new(UNSET))
    }
}

impl AckFloor {
    /// A span on this connection that contained at least one round trip.
    pub(crate) fn observe(&self, round_trip: Duration) {
        let nanos = round_trip.as_nanos().min(u128::from(UNSET - 1)) as u64;
        self.0.fetch_min(nanos, Ordering::Relaxed);
    }

    fn forget(&self) {
        self.0.store(UNSET, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn seen(&self) -> Option<Duration> {
        match self.0.load(Ordering::Relaxed) {
            UNSET => None,
            nanos => Some(Duration::from_nanos(nanos)),
        }
    }

    /// How long after a flush the queue cannot be empty yet.
    fn head_start(&self) -> Option<Duration> {
        let head = match self.0.load(Ordering::Relaxed) {
            UNSET => return None,
            nanos => Duration::from_nanos(nanos / 4 * 3),
        };
        (head >= MIN_HEAD_START).then_some(head)
    }
}

/// Bytes this socket has written but the far end has not yet acknowledged.
///
/// Darwin reports them as `SO_NWRITE`; Linux as `SIOCOUTQ`, which `libc`
/// exports under its kernel alias `TIOCOUTQ` (same 0x5411 request).
fn unacked(fd: RawFd) -> std::io::Result<i32> {
    let mut value: libc::c_int = 0;
    #[cfg(target_vendor = "apple")]
    // SAFETY: `value` is a live c_int and `len` matches its size; getsockopt
    // writes at most that many bytes.
    let rc = unsafe {
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NWRITE,
            (&raw mut value).cast(),
            &mut len,
        )
    };
    #[cfg(not(target_vendor = "apple"))]
    // SAFETY: SIOCOUTQ takes a pointer to a single int, which `value` is.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &raw mut value) };

    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

/// Watch the send queue until it hits zero, i.e. the last byte was ACKed.
///
/// Capture the socket synchronously, while the caller still owns it. Waiting
/// until this future is polled could instead capture a reused fd after the
/// connection closes. Invalid descriptors simply leave the timing unset.
pub fn watch_drain(clock: Arc<PhaseClock>) -> impl Future<Output = ()> + Send {
    watch_drain_after(clock, None)
}

/// [`watch_drain`] for a connection with a known [`AckFloor`]. Call it where
/// the flush completes: the head start counts from this call, not from the
/// returned future's first poll.
pub(crate) fn watch_drain_after(
    clock: Arc<PhaseClock>,
    floor: Option<Arc<AckFloor>>,
) -> impl Future<Output = ()> + Send {
    let flushed = Instant::now();
    let dup = clock.fd().and_then(|raw| {
        // SAFETY: fcntl validates the integer descriptor; it borrows no Rust
        // object and returns a new owned descriptor on success.
        let fd = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            None
        } else {
            // SAFETY: this successful fcntl created a unique owned descriptor.
            Some(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    });
    async move {
        if let Some(dup) = dup {
            let fd = dup.as_raw_fd();
            if drained(|| unacked(fd), flushed, floor.as_deref()).await {
                clock.mark_drained();
                clock.finish_tcp(fd);
            }
        }
    }
}

/// True once the queue is empty; false when the connection went away or the
/// queue outlasted [`DEADLINE`], and the log falls back to the write time.
///
/// `unacked` is the kernel's counter. It is a parameter so the timing can be
/// tested without a path that takes a real round trip to acknowledge.
async fn drained(
    mut unacked: impl FnMut() -> std::io::Result<i32>,
    flushed: Instant,
    floor: Option<&AckFloor>,
) -> bool {
    // A peer on this host or this LAN has usually acknowledged already.
    match unacked() {
        Ok(0) => {
            if let Some(floor) = floor {
                floor.observe(flushed.elapsed());
            }
            return true;
        }
        Ok(_) => {}
        Err(_) => return false,
    }
    if let Some(floor) = floor
        && let Some(head) = floor.head_start()
    {
        tokio::time::sleep_until(flushed + head).await;
        match unacked() {
            // Sooner than this connection has ever answered, so when it
            // drained is not known: now is the closest stamp there is. The
            // floor no longer describes the path.
            Ok(0) => {
                floor.forget();
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    let deadline = flushed + DEADLINE;
    loop {
        tokio::time::sleep(POLL).await;
        if Instant::now() >= deadline {
            return false;
        }
        match unacked() {
            Ok(0) => {
                if let Some(floor) = floor {
                    floor.observe(flushed.elapsed());
                }
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

/// Fire the watcher as a detached task: the request must not wait on it, and
/// the response arriving is what actually ends the request.
pub fn spawn_watch(clock: Arc<PhaseClock>) {
    let _ = spawn_watch_abortable(clock, None);
}

/// Like [`spawn_watch`], returning an abort handle so connection cancellation
/// or pool return can drop the dup'd descriptor immediately.
pub(crate) fn spawn_watch_abortable(
    clock: Arc<PhaseClock>,
    floor: Option<Arc<AckFloor>>,
) -> Option<tokio::task::AbortHandle> {
    clock
        .fd()
        .is_some()
        .then(|| tokio::spawn(watch_drain_after(clock, floor)).abort_handle())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    /// The kernel counter of a path that acknowledges `after` the flush, and
    /// how often it was read.
    fn acknowledging(
        after: Duration,
        flushed: Instant,
        looks: &Cell<u32>,
    ) -> impl FnMut() -> std::io::Result<i32> {
        move || {
            looks.set(looks.get() + 1);
            Ok(i32::from(flushed.elapsed() < after))
        }
    }

    fn floor_at(round_trip: Duration) -> AckFloor {
        let floor = AckFloor::default();
        floor.observe(round_trip);
        floor
    }

    fn millis(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_with_no_floor_is_polled_from_the_flush() {
        let (flushed, looks) = (Instant::now(), Cell::new(0));
        let floor = AckFloor::default();
        assert!(
            drained(
                acknowledging(millis(310), flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        assert!((150..=160).contains(&looks.get()), "{} looks", looks.get());
        // The first measured drain is where the next upload starts from.
        let head = floor.head_start().expect("a measured drain sets the floor");
        assert!((millis(232)..=millis(235)).contains(&head), "{head:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn polling_starts_three_quarters_into_the_shortest_round_trip_seen() {
        let (flushed, looks) = (Instant::now(), Cell::new(0));
        // Both handshakes were timed at dial; the shorter one is the floor.
        let floor = floor_at(millis(330));
        floor.observe(millis(300));
        assert_eq!(floor.head_start(), Some(millis(225)));

        assert!(
            drained(
                acknowledging(millis(310), flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        let elapsed = flushed.elapsed();
        // One look at the flush, one after the head start, then every 2ms.
        assert!((40..=48).contains(&looks.get()), "{} looks", looks.get());
        // The stamp is as exact as it was without the head start.
        assert!(
            (millis(310)..=millis(313)).contains(&elapsed),
            "{elapsed:?}"
        );
        // A slower acknowledgement does not raise the floor.
        assert_eq!(floor.head_start(), Some(millis(225)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_inside_the_head_start_makes_the_next_upload_measure_again() {
        let (flushed, looks) = (Instant::now(), Cell::new(0));
        // A lost SYN, or a path that has since become four times shorter.
        let floor = floor_at(millis(400));
        assert!(
            drained(
                acknowledging(millis(100), flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        // Seen only when the head start ended: this one upload reads long.
        assert_eq!(looks.get(), 2);
        assert_eq!(flushed.elapsed(), millis(300));
        assert_eq!(floor.head_start(), None);

        let (flushed, looks) = (Instant::now(), Cell::new(0));
        assert!(
            drained(
                acknowledging(millis(100), flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        let elapsed = flushed.elapsed();
        assert!(
            (millis(100)..=millis(103)).contains(&elapsed),
            "{elapsed:?}"
        );
        let head = floor
            .head_start()
            .expect("the exact drain is the new floor");
        assert!((millis(75)..=millis(78)).contains(&head), "{head:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_round_trip_too_short_to_skip_is_polled_as_before() {
        let (flushed, looks) = (Instant::now(), Cell::new(0));
        let floor = floor_at(millis(12));
        assert_eq!(floor.head_start(), None);
        assert!(
            drained(
                acknowledging(millis(13), flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        assert!((7..=9).contains(&looks.get()), "{} looks", looks.get());

        // A queue that is already empty costs one look and no timer, and it
        // says the round trip is not worth skipping.
        let (flushed, looks) = (Instant::now(), Cell::new(0));
        let floor = floor_at(millis(300));
        assert!(
            drained(
                acknowledging(Duration::ZERO, flushed, &looks),
                flushed,
                Some(&floor)
            )
            .await
        );
        assert_eq!((looks.get(), flushed.elapsed()), (1, Duration::ZERO));
        assert_eq!(floor.head_start(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_socket_or_a_stalled_path_ends_the_watch_without_a_stamp() {
        let flushed = Instant::now();
        let floor = floor_at(millis(300));
        let mut looks = 0;
        let gone_after_the_head_start = || {
            looks += 1;
            if looks == 1 {
                Ok(1)
            } else {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        };
        assert!(!drained(gone_after_the_head_start, flushed, Some(&floor)).await);
        assert_eq!(flushed.elapsed(), millis(225));

        let flushed = Instant::now();
        assert!(!drained(|| Ok(1), flushed, Some(&floor)).await);
        let elapsed = flushed.elapsed();
        assert!(
            (DEADLINE..=DEADLINE + POLL).contains(&elapsed),
            "{elapsed:?}"
        );
        // Neither end taught the floor anything.
        assert_eq!(floor.head_start(), Some(millis(225)));
    }

    /// Over real sockets: loopback acknowledges at once, so a floor learned
    /// on a slower path must not hold the stamp back.
    #[tokio::test]
    async fn an_acknowledged_upload_is_stamped_without_waiting_out_the_head_start() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_server, _) = listener.accept().unwrap();
        let clock = Arc::new(PhaseClock::new());
        clock.set_fd(client.as_raw_fd());
        clock.mark_upload_started();
        let floor = Arc::new(floor_at(Duration::from_secs(20)));
        let started = Instant::now();
        watch_drain_after(Arc::clone(&clock), Some(Arc::clone(&floor))).await;
        assert!(clock.upload_wall().is_some());
        assert!(started.elapsed() < Duration::from_secs(5));
        // What the path really took replaces what it was thought to take.
        assert!(floor.seen().unwrap() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_socket_is_captured_before_the_watcher_is_polled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let clock = Arc::new(PhaseClock::new());
        clock.set_fd(client.as_raw_fd());
        clock.mark_upload_started();
        let watch = watch_drain(Arc::clone(&clock));
        drop(client);
        let err = server
            .read(&mut [0])
            .expect_err("the watcher owns the socket before its first poll");
        assert!(matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        watch.await;
        assert!(clock.upload_wall().is_some());
        assert_eq!(server.read(&mut [0]).unwrap(), 0);
    }

    #[tokio::test]
    async fn aborting_spawned_watcher_closes_duped_socket_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let clock = Arc::new(PhaseClock::new());
        clock.set_fd(client.as_raw_fd());
        let handle = spawn_watch_abortable(Arc::clone(&clock), None).expect("watcher spawned");
        drop(client);
        handle.abort();
        tokio::task::yield_now().await;
        assert_eq!(server.read(&mut [0]).unwrap(), 0);
    }
}
