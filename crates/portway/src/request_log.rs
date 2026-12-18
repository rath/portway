use crate::logfmt::{self, BOLD, CYAN, DIM, GREEN, YELLOW};
use crate::telemetry::RequestRecord;
use crate::usage::Usage;
fn sanitize(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(raw);
    }
    std::borrow::Cow::Owned(
        raw.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect(),
    )
}

fn saved_percent(raw: u64, wire: u64) -> u64 {
    if raw == 0 {
        return 0;
    }
    (u128::from(raw.saturating_sub(wire)) * 100 / u128::from(raw)) as u64
}

pub fn render(record: &RequestRecord) -> String {
    let agent_coding = record.agent_encoding.as_deref();
    let coding = match record.coding.name() {
        _ if record.body_len > 0 && record.wire_len == 0 => "(not sent)".to_string(),
        Some(name) if record.body_len > 0 => {
            let saved = saved_percent(record.body_len, record.wire_len);
            format!("({name}, -{saved}%)")
        }
        _ => "(identity)".to_string(),
    };
    let up = format!(
        "{} {} -> {} {}",
        logfmt::c(DIM, "up"),
        logfmt::c(CYAN, &logfmt::human(record.body_len)),
        logfmt::c(CYAN, &logfmt::human(record.wire_len)),
        logfmt::c(DIM, &coding),
    );
    // Trailing time: first body byte to the last byte ACKed by the far end.
    let up = match record.upload {
        Some(upload) => format!("{up} {}", logfmt::c(YELLOW, &logfmt::human_time(upload))),
        None => up,
    };

    let phases: Vec<String> = [
        ("dns", record.dns),
        ("tcp", record.tcp),
        ("tls", record.tls),
    ]
    .into_iter()
    .filter_map(|(name, elapsed)| {
        elapsed.map(|e| format!("{name} {}", logfmt::c(YELLOW, &logfmt::human_time(e))))
    })
    .collect();
    let conn = if phases.is_empty() {
        logfmt::c(GREEN, "reused")
    } else {
        phases.join(" ")
    };

    let download = match record.download {
        None => String::new(),
        Some(first) => format!(" {}", logfmt::c(YELLOW, &logfmt::human_time(first))),
    };

    let sep = logfmt::c(DIM, " | ");
    let mut segments = vec![
        format!("{} {conn}", logfmt::c(DIM, "conn")),
        up,
        format!(
            "{} {}",
            logfmt::c(DIM, "ttfb"),
            logfmt::c(YELLOW, &logfmt::human_time(record.ttfb))
        ),
        down(record, agent_coding, &download),
    ];
    if let Some(tcp) = record.tcp_stats {
        let bytes = tcp
            .retrans_bytes
            .map_or_else(|| "-".into(), |n| n.to_string());
        segments.push(format!(
            "upstream={} retrans_segments={} retrans_bytes={bytes} rwnd_limited_us={} busy_us={}",
            sanitize(&record.upstream),
            tcp.retrans_segments,
            tcp.rwnd_limited_us,
            tcp.busy_us,
        ));
    }
    // The longest silence after the first byte, which only an answer that
    // sent one can have.
    if let Some(gap) = record.max_gap {
        segments.push(format!(
            "{} {}",
            logfmt::c(DIM, "gap"),
            logfmt::c(YELLOW, &logfmt::human_time(gap))
        ));
    }
    let mut line = format!(
        "{} {} -> {}{sep}{}",
        logfmt::c(BOLD, record.method.as_str()),
        sanitize(&record.path),
        logfmt::status(record.status),
        segments.join(&sep)
    );
    // Only an answer that carried counts gets the segment: an upstream that
    // reports none (or an agent that cut the stream short) says nothing
    // rather than printing zeroes it never saw.
    if let Some(usage) = record.usage {
        line.push_str(&sep);
        line.push_str(&tokens(usage));
    }
    line
}

/// The answer and the hops it crossed, the upload's `raw -> wire (coding,
/// -N%)` read the other way round:
///
/// - `down 95KB (identity)`: nothing coded on either side;
/// - `down 95KB <- 11KB (zstd, -88%)`: what the upstream hop carried, which
///   behind a receiver is the download it saved;
/// - `down 92KB -> 11KB (identity -> zstd)`: what the agent got, re-encoded;
/// - `down 37KB <- 5KB (zstd, -86%) -> 0.6KB (zstd)`: both.
fn down(record: &RequestRecord, agent_coding: Option<&str>, download: &str) -> String {
    let upstream_encoding = sanitize(&record.upstream_encoding);
    let agent_coding = agent_coding.map(sanitize);
    let coded = record.upstream_encoding != "identity";
    let mut out = format!(
        "{} {}",
        logfmt::c(DIM, "down"),
        logfmt::c(CYAN, &logfmt::human(record.received))
    );
    if coded {
        let saved = saved_percent(record.received, record.received_wire);
        out.push_str(&format!(
            " <- {} {}",
            logfmt::c(CYAN, &logfmt::human(record.received_wire)),
            logfmt::c(DIM, &format!("({upstream_encoding}, -{saved}%)")),
        ));
    }
    match agent_coding.as_deref() {
        Some(agent) if coded => out.push_str(&format!(
            " -> {} {}",
            logfmt::c(CYAN, &logfmt::human(record.received_agent)),
            logfmt::c(DIM, &format!("({agent})")),
        )),
        Some(agent) => out.push_str(&format!(
            " -> {} {}",
            logfmt::c(CYAN, &logfmt::human(record.received_agent)),
            logfmt::c(DIM, &format!("({upstream_encoding} -> {agent})")),
        )),
        None if coded => {}
        None => out.push_str(&format!(
            " {}",
            logfmt::c(DIM, &format!("({upstream_encoding})"))
        )),
    }
    out.push_str(download);
    out
}

/// Exact reported writes, including the lifetime breakdown when available.
pub fn write_tokens(usage: Usage) -> Option<String> {
    let total = usage.cache_write?;
    let periods = [
        ("5m", usage.cache_write_5m),
        ("1h", usage.cache_write_1h),
        ("30m", usage.cache_write_30m),
        ("12h", usage.cache_write_12h),
    ];
    let known: u64 = periods
        .iter()
        .filter_map(|(_, n)| *n)
        .fold(0u64, u64::saturating_add);
    let mut parts = periods
        .into_iter()
        .filter_map(|(ttl, n)| n.map(|n| format!("{ttl}: {n}")))
        .collect::<Vec<_>>();
    if total > known {
        parts.push(format!("unknown TTL: {}", total - known));
    }
    Some(if parts.is_empty() {
        total.to_string()
    } else {
        format!("{total} ({})", parts.join(", "))
    })
}

/// `tok N in (M cached) -> N out (N reasoning)`: what the engine said the turn
/// cost. The counts are printed whole — a token count is the thing being
/// accounted for, and 689KB-style rounding is for sizes.
fn tokens(usage: Usage) -> String {
    let cached = match usage.cached {
        Some(cached) => format!(" {}", logfmt::c(DIM, &format!("({cached} cached)"))),
        None => String::new(),
    };
    let writes = write_tokens(usage)
        .map(|s| format!(" (cache write: {s})"))
        .unwrap_or_default();
    let reasoning = match usage.reasoning {
        Some(reasoning) => format!(" {}", logfmt::c(DIM, &format!("({reasoning} reasoning)"))),
        None => String::new(),
    };
    format!(
        "{} {}{cached}{writes} -> {} out{reasoning}",
        logfmt::c(DIM, "tok"),
        logfmt::c(CYAN, &format!("{} in", usage.prompt)),
        logfmt::c(CYAN, &usage.completion.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forwarder::Coding;

    fn record(
        received_wire: u64,
        upstream: &str,
        agent: Option<&str>,
        received_agent: u64,
    ) -> RequestRecord {
        RequestRecord {
            stamp: "12:00:00".into(),
            upstream: "codex".into(),
            model: "gpt-x".into(),
            tier: None,
            method: http::Method::POST,
            path: "/responses".into(),
            status: 200,
            dns: None,
            tcp: None,
            tls: None,
            body_len: 0,
            wire_len: 0,
            coding: Coding::None,
            upload: None,
            tcp_stats: None,
            ttfb: 1.0,
            received: 100_000,
            received_wire,
            received_agent,
            upstream_encoding: upstream.into(),
            agent_encoding: agent.map(str::to_owned),
            download: None,
            max_gap: None,
            stream_timing: None,
            complete: true,
            usage: None,
            flight: None,
        }
    }

    /// The line's last segment — `down` unless a gap or the counts follow it —
    /// with ANSI codes stripped, since a terminal may have turned colour on.
    fn last_segment(record: &RequestRecord) -> String {
        let line = render(record);
        let mut plain = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                plain.push(c);
            }
        }
        plain.rsplit(" | ").next().unwrap().to_string()
    }

    #[test]
    fn tcp_upload_log_keeps_unavailable_and_zero_distinct() {
        let mut request = record(0, "identity", None, 0);
        assert!(!render(&request).contains("retrans_segments"));
        request.upstream = "origin\nname".into();
        request.tcp_stats = Some(crate::telemetry::TcpStats {
            retrans_segments: 3,
            retrans_bytes: None,
            rwnd_limited_us: 0,
            busy_us: 1056,
        });
        assert!(render(&request).contains(
            "upstream=origin name retrans_segments=3 retrans_bytes=- rwnd_limited_us=0 busy_us=1056"
        ));
        request.tcp_stats.as_mut().unwrap().retrans_bytes = Some(2048);
        assert!(render(&request).contains("retrans_bytes=2048"));
    }

    #[test]
    fn an_unsent_body_has_no_compression_saving() {
        let mut request = record(0, "identity", None, 0);
        request.body_len = 1_024;
        request.status = 502;
        request.complete = false;
        for coding in [Coding::Zstd, Coding::None] {
            request.coding = coding;
            let line = render(&request);
            assert!(line.contains("(not sent)"), "{line}");
            assert!(!line.contains("100%"), "{line}");
        }
    }

    #[test]
    fn the_down_segment_names_every_hop_that_saved_bytes() {
        assert_eq!(
            last_segment(&record(100_000, "identity", None, 0)),
            "down 98KB (identity)"
        );
        // Behind a receiver, an agent that asks for no coding: the tunnel's saving.
        assert_eq!(
            last_segment(&record(12_000, "zstd", None, 0)),
            "down 98KB <- 12KB (zstd, -88%)"
        );
        assert_eq!(
            last_segment(&record(100_000, "identity", Some("zstd"), 11_000)),
            "down 98KB -> 11KB (identity -> zstd)"
        );
        assert_eq!(
            last_segment(&record(12_000, "zstd", Some("zstd"), 11_000)),
            "down 98KB <- 12KB (zstd, -88%) -> 11KB (zstd)"
        );
    }

    /// The gap follows the download, and an answer with no first byte has
    /// none to print.
    #[test]
    fn the_longest_silence_gets_its_own_segment() {
        let mut streamed = record(100_000, "identity", None, 0);
        streamed.download = Some(31.4);
        streamed.max_gap = Some(21.25);
        assert_eq!(last_segment(&streamed), "gap 21.25s");
        assert!(!render(&record(100_000, "identity", None, 0)).contains("gap"));
    }
}
