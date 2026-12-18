//! Linux TCP counters are cumulative over a socket's lifetime. Only the
//! difference between samples bracketing one exchange belongs to that request.

use crate::telemetry::TcpStats;
use std::os::fd::RawFd;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Snapshot(TcpStats);

impl Snapshot {
    pub(crate) fn delta_since(self, start: Self) -> Option<TcpStats> {
        let (before, after) = (start.0, self.0);
        // A long-lived connection can wrap its 32-bit segment counter. More
        // than half the counter range in one request indicates a reset.
        let retrans_segments = after.retrans_segments.wrapping_sub(before.retrans_segments);
        if retrans_segments > i32::MAX as u32 {
            return None;
        }
        Some(TcpStats {
            retrans_segments,
            retrans_bytes: match (after.retrans_bytes, before.retrans_bytes) {
                (Some(end), Some(start)) => Some(end.checked_sub(start)?),
                _ => None,
            },
            busy_us: after.busy_us.checked_sub(before.busy_us)?,
            rwnd_limited_us: after.rwnd_limited_us.checked_sub(before.rwnd_limited_us)?,
        })
    }

    // uClibc's tcp_info ends at tcpi_total_retrans.
    #[cfg(not(all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))))]
    pub(crate) fn read(_fd: RawFd) -> Option<Self> {
        None
    }
}

#[cfg(all(target_os = "linux", any(target_env = "gnu", target_env = "musl")))]
mod linux {
    use super::*;
    use libc::tcp_info;
    use std::mem::offset_of;

    impl Snapshot {
        pub(crate) fn read(fd: RawFd) -> Option<Self> {
            // SAFETY: tcp_info consists of integer fields, all valid at zero.
            let mut info: tcp_info = unsafe { std::mem::zeroed() };
            let mut len = size_of::<tcp_info>() as libc::socklen_t;
            // SAFETY: both pointers are writable for the duration of the call.
            // The input length bounds the write to the size of info.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_INFO,
                    (&raw mut info).cast(),
                    &raw mut len,
                )
            };
            if rc != 0 {
                return None;
            }
            Self::from_info(&info, len as usize)
        }

        fn from_info(info: &tcp_info, len: usize) -> Option<Self> {
            // Linux appends fields to TCP_INFO. A shorter reply leaves the
            // tail zero-filled, so only report fields the kernel supplied.
            if len < offset_of!(tcp_info, tcpi_rwnd_limited) + size_of::<u64>() {
                return None;
            }
            let has_bytes = len >= offset_of!(tcp_info, tcpi_bytes_retrans) + size_of::<u64>();
            Some(Self(TcpStats {
                retrans_segments: info.tcpi_total_retrans,
                retrans_bytes: has_bytes.then_some(info.tcpi_bytes_retrans),
                busy_us: info.tcpi_busy_time,
                rwnd_limited_us: info.tcpi_rwnd_limited,
            }))
        }
    }

    #[test]
    fn short_kernel_replies_preserve_missing_counters() {
        // SAFETY: tcp_info consists of integer fields, all valid at zero.
        let mut info: tcp_info = unsafe { std::mem::zeroed() };
        info.tcpi_total_retrans = 5;
        info.tcpi_busy_time = 40_000;
        info.tcpi_rwnd_limited = 7_000;
        let window_end = offset_of!(tcp_info, tcpi_rwnd_limited) + size_of::<u64>();
        let bytes_end = offset_of!(tcp_info, tcpi_bytes_retrans) + size_of::<u64>();
        assert!(Snapshot::from_info(&info, window_end - 1).is_none());
        let shorter = Snapshot::from_info(&info, bytes_end - 1).unwrap();
        assert_eq!(shorter.0.retrans_segments, 5);
        assert_eq!(shorter.0.busy_us, 40_000);
        assert_eq!(shorter.0.rwnd_limited_us, 7_000);
        let full = Snapshot::from_info(&info, bytes_end).unwrap();
        assert_eq!(full.0.retrans_bytes, Some(0));
        assert_eq!(full.delta_since(shorter).unwrap().retrans_bytes, None);
    }

    #[test]
    fn reads_tcp_socket_counters() {
        use std::net::{TcpListener, TcpStream};
        use std::os::fd::AsRawFd;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let first = Snapshot::read(stream.as_raw_fd()).unwrap();
        let second = Snapshot::read(stream.as_raw_fd()).unwrap();
        assert!(second.delta_since(first).is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_socket_is_unmeasured() {
        assert!(Snapshot::read(-1).is_none());
    }

    #[test]
    fn subtracts_pooled_history_and_handles_segment_wrap() {
        let start = Snapshot(TcpStats {
            retrans_segments: u32::MAX - 1,
            retrans_bytes: Some(32_000),
            busy_us: 100_000,
            rwnd_limited_us: 80_000,
        });
        let end = Snapshot(TcpStats {
            retrans_segments: 1,
            retrans_bytes: Some(36_000),
            busy_us: 105_000,
            rwnd_limited_us: 81_000,
        });
        let delta = end.delta_since(start).unwrap();
        assert_eq!(delta.retrans_segments, 3);
        assert_eq!(delta.retrans_bytes, Some(4_000));
        assert_eq!(delta.busy_us, 5_000);
        assert_eq!(delta.rwnd_limited_us, 1_000);
    }

    #[test]
    fn discards_counter_resets() {
        let start = Snapshot(TcpStats {
            retrans_segments: 10,
            retrans_bytes: Some(1_000),
            busy_us: 5_000,
            rwnd_limited_us: 3_000,
        });
        let mut end = start;
        end.0.retrans_segments = 0;
        assert!(end.delta_since(start).is_none());
        end = start;
        end.0.busy_us = 0;
        assert!(end.delta_since(start).is_none());
        end = start;
        end.0.rwnd_limited_us = 0;
        assert!(end.delta_since(start).is_none());
        end = start;
        end.0.retrans_bytes = Some(0);
        assert!(end.delta_since(start).is_none());
    }
}
