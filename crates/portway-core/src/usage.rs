//! Token counts read back out of the upstream's own answer.
//!
//! vLLM and SGLang both report a `usage` object: in the JSON body of a
//! buffered answer, and — for a stream that asked with
//! `stream_options.include_usage` — in the last SSE chunk. Either way it
//! arrives in the decoded byte stream the relay already passes through, so the
//! counts are lifted from there: no body is buffered to find them, and the
//! request is not inspected to know which shape to expect.
//!
//! What is searched for is the key, not a parse of the whole response: a
//! stream has no whole response to parse, and a megabyte of generated text
//! does not need one. An escaped `\"usage\"` is inside a string, and an object
//! that does not read back as counts is dropped, so prose that happens to look
//! like usage cannot become a number in the record.
//!
//! The object is read as it streams past, keeping only what the counts can
//! be: its own fields and the `…_details` objects beside them. Anything
//! nested deeper is skipped except the cache-write lifetime breakdown; its
//! brackets are kept so what is held still parses.
//! That is what makes the size of the object irrelevant: the ChatGPT backend
//! attributes the turn to every item of the conversation inside its `usage`,
//! about 250 bytes an item, so a long Codex session reports counts in an
//! object of tens of kilobytes that any chunk boundary may cut.

use serde_json::{Map, Value};

/// What one answer cost, in the numbers every engine here agrees on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// `prompt_tokens`: the context this turn's prefill read, cache included.
    /// For Anthropic, `input_tokens` plus the cache read and cache write
    /// counts it reports beside it.
    pub prompt: u64,
    /// `prompt_tokens_details.cached_tokens`: the part a prefix cache served.
    /// `None` when the engine reported counts without that detail.
    pub cached: Option<u64>,
    /// Tokens written to cache; None means the provider did not report them.
    pub cache_write: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub cache_write_30m: Option<u64>,
    pub cache_write_12h: Option<u64>,

    /// `completion_tokens`: what the decode generated.
    pub completion: u64,
    /// `completion_tokens_details.reasoning_tokens` (the Responses API's
    /// `output_tokens_details`), or the top-level `reasoning_tokens`: the
    /// thinking inside `completion`, which on these models is most of it and
    /// is not part of the answer. `None` when the engine did not break it out.
    pub reasoning: Option<u64>,
}

impl Usage {
    /// Bad provider partitions must not charge tokens twice. Preserve the
    /// total input/output and leave the inconsistent cache counts unknown.
    fn normalized(mut self) -> Self {
        if self.cached.is_some_and(|n| n > self.prompt) {
            self.cached = None;
        }
        if self
            .cache_write
            .is_some_and(|n| n > self.prompt - self.cached.unwrap_or(0))
        {
            self.cache_write = None;
            self.cache_write_5m = None;
            self.cache_write_1h = None;
            self.cache_write_30m = None;
            self.cache_write_12h = None;
        }
        self
    }

    /// Headers split a write total the body reported. They never invent a
    /// total, never replace a split the body carried, and are dropped when
    /// they do not add up to the total.
    fn with_header_writes(mut self, [five_minutes, one_hour]: [Option<u64>; 2]) -> Self {
        let Some(total) = self.cache_write else {
            return self;
        };
        let reported = [
            self.cache_write_5m,
            self.cache_write_1h,
            self.cache_write_30m,
            self.cache_write_12h,
        ];
        if reported.iter().any(Option::is_some) || (five_minutes.is_none() && one_hour.is_none()) {
            return self;
        }
        let sum = five_minutes.unwrap_or(0).checked_add(one_hour.unwrap_or(0));
        let complete = five_minutes.is_some() && one_hour.is_some();
        if sum.is_none_or(|sum| sum > total || (complete && sum != total)) {
            return self;
        }
        self.cache_write_5m = five_minutes;
        self.cache_write_1h = one_hour;
        self
    }
}

/// Response headers in which Kimi's Chat Completions API splits a cache write
/// by lifetime. Its body carries only the total.
pub const WRITE_5M_HEADER: &str = "msh-usage-cache-write-tokens-5m";
pub const WRITE_1H_HEADER: &str = "msh-usage-cache-write-tokens-1h";

/// The fields the counts live under, quotes included. Both share the `"usage`
/// prefix, so one byte-by-byte matcher finds either without backtracking.
const KEY_USAGE_LEN: usize = 6; // b"\"usage"
const KEY_GEMINI: &[u8] = b"\"usageMetadata\"";

#[derive(Clone, Copy)]
enum KeyKind {
    Usage,
    UsageMetadata,
}

/// How deep inside the usage object a byte may sit and still be kept: its own
/// fields are at depth 1, the fields of a `…_details` object at depth 2.
const KEEP_DEPTH: usize = 2;

/// How much of one candidate may be kept. A real usage object's shallow part
/// is a few hundred bytes; one that outgrows this is content that merely
/// looks like a field, and holding it would be a leak in a process that
/// outlives agent sessions by design.
const HOLD: usize = 8 * 1024;

/// Finds the counts in a response as it is relayed. One per relay, fed every
/// decoded chunk in order.
#[derive(Default)]
pub struct Scanner {
    state: State,
    /// The last byte of the previous chunk: the escaped-key check for a key
    /// that starts a chunk.
    prev: Option<u8>,
    /// The latest complete counts, including partial cumulative updates.
    last: Option<Usage>,
    /// Anthropic streams report input and output counts in separate events.
    input_counts: InputCounts,
    /// Timing can start before the input count needed for accounting arrives.
    output: OutputCount,
    /// The 5-minute and 1-hour writes the response headers reported.
    header_writes: [Option<u64>; 2],
}

/// Check every report, even if one decoded chunk contains several events.
/// After a correction we can still use the final usage for accounting, but
/// the observations no longer describe a single increasing counter.
#[derive(Default)]
enum OutputCount {
    #[default]
    Missing,
    Tokens(u64),
    Revised,
}

impl OutputCount {
    fn observe(&mut self, tokens: u64) {
        *self = match *self {
            Self::Revised => return,
            Self::Tokens(previous) if tokens < previous => Self::Revised,
            _ => Self::Tokens(tokens),
        };
    }
}

#[derive(Default)]
struct InputCounts {
    input: Option<u64>,
    cache_read: Option<u64>,
    anthropic: bool,
    writes: Writes,
    cached: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
}

/// Where the scan is. Every state survives a chunk boundary, so a key or an
/// object cut anywhere reads the same as one that arrived whole.
enum State {
    /// Looking for the key, this many of its bytes just seen.
    Search(usize),
    /// After the key: whitespace, then the colon.
    Colon(KeyKind),
    /// After the colon: whitespace, then the object.
    Open(KeyKind),
    /// Inside the object.
    Object(KeyKind, Candidate),
}

impl Default for State {
    fn default() -> Self {
        State::Search(0)
    }
}

/// A usage object being read, reduced to its shallow part.
struct Candidate {
    kept: Vec<u8>,
    depth: usize,
    in_string: bool,
    escaped: bool,
    input_details: bool,
    write_details: bool,
}

enum Step {
    More,
    Closed,
    /// Its shallow part outgrew `HOLD`.
    Abandoned,
}

impl Candidate {
    fn new() -> Self {
        Candidate {
            kept: vec![b'{'],
            depth: 1,
            in_string: false,
            escaped: false,
            input_details: false,
            write_details: false,
        }
    }

    fn ends_with_key(&self, key: &str) -> bool {
        let mut bytes = self.kept.as_slice();
        while bytes.last().is_some_and(u8::is_ascii_whitespace) {
            bytes = &bytes[..bytes.len() - 1];
        }
        let Some(mut bytes) = bytes.strip_suffix(b":") else {
            return false;
        };
        while bytes.last().is_some_and(u8::is_ascii_whitespace) {
            bytes = &bytes[..bytes.len() - 1];
        }
        bytes
            .strip_suffix(b"\"")
            .and_then(|b| b.strip_suffix(key.as_bytes()))
            .is_some_and(|b| b.ends_with(b"\""))
    }

    fn take(&mut self, byte: u8) -> Step {
        // The depth the byte sits at: a bracket belongs to the container
        // around it, not to the one it opens or closes.
        let mut at = self.depth;
        if self.in_string {
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
            } else if byte == b'"' {
                self.in_string = false;
            }
        } else {
            match byte {
                b'"' => self.in_string = true,
                b'{' | b'[' => {
                    if self.depth == 1 {
                        self.input_details = self.ends_with_key("input_tokens_details")
                            || self.ends_with_key("prompt_tokens_details");
                    }
                    if self.depth == 2 {
                        self.write_details =
                            self.input_details && self.ends_with_key("cache_write_tokens_details");
                    }
                    self.depth += 1;
                }
                b'}' | b']' => {
                    self.depth -= 1;
                    at = self.depth;
                }
                _ => {}
            }
        }
        if at <= KEEP_DEPTH || (self.write_details && at == 3) {
            self.kept.push(byte);
        }
        if self.depth == 0 {
            Step::Closed
        } else if self.kept.len() > HOLD {
            Step::Abandoned
        } else {
            Step::More
        }
    }
}

impl Scanner {
    /// Feed decoded response bytes, in the order they are relayed.
    pub fn push(&mut self, data: &[u8]) {
        let mut i = 0;
        while i < data.len() {
            if matches!(self.state, State::Search(0)) {
                // Nothing is under way, and only a quote can start the key.
                match data[i..].iter().position(|&byte| byte == b'"') {
                    Some(skip) => i += skip,
                    None => break,
                }
            }
            let before = if i == 0 { self.prev } else { Some(data[i - 1]) };
            self.step(data[i], before);
            i += 1;
        }
        if let Some(&last) = data.last() {
            self.prev = Some(last);
        }
    }

    /// The latest counts, once both input and output have been reported.
    pub fn usage(&self) -> Option<Usage> {
        self.last
            .map(|usage| usage.with_header_writes(self.header_writes))
    }

    /// The running output count, while the stream remains monotonic.
    pub(crate) fn cumulative_output(&self) -> Option<u64> {
        match self.output {
            OutputCount::Tokens(n) => Some(n),
            OutputCount::Missing | OutputCount::Revised => None,
        }
    }

    /// The values of `WRITE_5M_HEADER` and `WRITE_1H_HEADER`, if the response
    /// carried them. A value that is not a count is ignored.
    pub fn header_writes(&mut self, five_minutes: Option<&str>, one_hour: Option<&str>) {
        let count = |value: Option<&str>| value.and_then(|v| v.trim().parse::<u64>().ok());
        self.header_writes = [count(five_minutes), count(one_hour)];
    }

    /// Advance by one byte, which `before` preceded.
    fn step(&mut self, byte: u8, before: Option<u8>) {
        match &mut self.state {
            State::Search(seen) => {
                // `\"usage\"` and `\"usageMetadata\"` are generated content, not
                // fields: an escaped quote never opens the key.
                let opens = byte == b'"' && before != Some(b'\\');
                if *seen == KEY_USAGE_LEN && byte == b'"' {
                    self.state = State::Colon(KeyKind::Usage);
                } else if *seen > 0 && byte == KEY_GEMINI[*seen] {
                    *seen += 1;
                    if *seen == KEY_GEMINI.len() {
                        self.state = State::Colon(KeyKind::UsageMetadata);
                    }
                } else {
                    *seen = usize::from(opens);
                }
            }
            State::Colon(_) | State::Open(_) if byte.is_ascii_whitespace() => {}
            State::Colon(kind) if byte == b':' => self.state = State::Open(*kind),
            State::Open(kind) if byte == b'{' => {
                self.state = State::Object(*kind, Candidate::new())
            }
            // `null`, a string, or another field: this byte may itself start
            // the next key.
            State::Colon(_) | State::Open(_) => {
                self.state = State::Search(0);
                self.step(byte, before);
            }
            State::Object(kind, candidate) => match candidate.take(byte) {
                Step::More => {}
                Step::Closed => {
                    let parsed = match *kind {
                        KeyKind::Usage => {
                            read(&candidate.kept, &mut self.input_counts, &mut self.output)
                        }
                        KeyKind::UsageMetadata => {
                            read_gemini(&candidate.kept, &mut self.input_counts, &mut self.output)
                        }
                    };
                    if let Some(usage) = parsed {
                        self.last = Some(usage.normalized());
                    }
                    self.state = State::Search(0);
                }
                Step::Abandoned => self.state = State::Search(0),
            },
        }
    }
}

/// Read the counts out of one usage object. Anything else — another field's
/// object, an error body, content that looks like this one — is `None`.
fn read(object: &[u8], input: &mut InputCounts, output: &mut OutputCount) -> Option<Usage> {
    let Value::Object(map) = serde_json::from_slice::<Value>(object).ok()? else {
        return None;
    };
    let count = |name: &str| map.get(name).and_then(Value::as_u64);
    if !map.contains_key("prompt_tokens") && !map.contains_key("completion_tokens") {
        if ![
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "cache_creation",
            "input_tokens_details",
            "output_tokens_details",
            "reasoning_tokens",
            "cache_write_tokens",
        ]
        .iter()
        .any(|key| map.contains_key(*key))
        {
            return None;
        }
        // These are cumulative totals, not increments. Missing fields keep
        // their previous value; explicit zeroes replace it.
        input.input = count("input_tokens").or(input.input);
        if let Some(tokens) = count("output_tokens") {
            output.observe(tokens);
            input.output = Some(tokens);
        }
        input.cache_read = count("cache_read_input_tokens").or(input.cache_read);
        input.anthropic |= map.contains_key("cache_creation_input_tokens")
            || map.contains_key("cache_read_input_tokens")
            || map.contains_key("cache_creation");
        input.writes.update(&map);
        input.cached = nested(&map, "input_tokens_details", "cached_tokens")
            .or_else(|| count("cached_tokens"))
            .or(input.cached);
        input.reasoning = nested(&map, "output_tokens_details", "reasoning_tokens")
            .or_else(|| count("reasoning_tokens"))
            .or(input.reasoning);
        return Some(Usage {
            // Anthropic reports cache reads and writes beside input_tokens;
            // Responses includes its cache in input_tokens already.
            prompt: input
                .input?
                .checked_add(input.cache_read.unwrap_or(0))?
                .checked_add(if input.anthropic {
                    input.writes.usage().cache_write.unwrap_or(0)
                } else {
                    0
                })?,
            cached: input.cached.or(input.cache_read),
            completion: input.output?,
            reasoning: input.reasoning,
            ..input.writes.usage()
        });
    }
    let completion = count("completion_tokens")?;
    output.observe(completion);
    let prompt = count("prompt_tokens")?;
    // Chat Completions supplies complete objects. Do not merge its fields
    // with an input/output schema from another candidate.
    *input = InputCounts::default();
    let mut writes = Writes::default();
    writes.update(&map);
    Some(Usage {
        prompt,
        cached: nested(&map, "prompt_tokens_details", "cached_tokens")
            .or_else(|| nested(&map, "input_tokens_details", "cached_tokens"))
            .or_else(|| count("cached_tokens"))
            .or_else(|| count("cache_read_input_tokens")),
        completion,
        // vLLM breaks thinking out under `completion_tokens_details`, the
        // Responses API under `output_tokens_details`; SGLang reports it
        // beside the totals.
        reasoning: nested(&map, "completion_tokens_details", "reasoning_tokens")
            .or_else(|| nested(&map, "output_tokens_details", "reasoning_tokens"))
            .or_else(|| count("reasoning_tokens")),
        ..writes.usage()
    })
}

/// Read the counts out of a Gemini `usageMetadata` object.
///
/// Gemini reports `thoughtsTokenCount` beside `candidatesTokenCount` (rather
/// than inside it) and bills output pricing on their sum, while
/// `promptTokenCount` already includes `cachedContentTokenCount` and sits
/// beside optional `toolUsePromptTokenCount`.
fn read_gemini(object: &[u8], input: &mut InputCounts, output: &mut OutputCount) -> Option<Usage> {
    let Value::Object(map) = serde_json::from_slice::<Value>(object).ok()? else {
        return None;
    };
    let count = |name: &str| map.get(name).and_then(Value::as_u64);
    let candidates = count("candidatesTokenCount");
    let thoughts = count("thoughtsTokenCount");
    if candidates.is_none() && thoughts.is_none() {
        return None;
    }
    let completion = candidates.unwrap_or(0).checked_add(thoughts.unwrap_or(0))?;
    output.observe(completion);
    let prompt =
        count("promptTokenCount")?.checked_add(count("toolUsePromptTokenCount").unwrap_or(0))?;
    // Gemini supplies complete cumulative objects; do not merge with
    // partial input/output counts from another candidate.
    *input = InputCounts::default();
    Some(Usage {
        prompt,
        cached: count("cachedContentTokenCount"),
        completion,
        reasoning: thoughts,
        ..Usage::default()
    })
}

/// Cumulative provider counts. Duration fields are disjoint parts of total.
#[derive(Default)]
struct Writes {
    total: Option<u64>,
    periods: [Option<u64>; 4],
}
impl Writes {
    fn update(&mut self, map: &Map<String, Value>) {
        let details = map
            .get("input_tokens_details")
            .or_else(|| map.get("prompt_tokens_details"));
        let total = map
            .get("cache_creation_input_tokens")
            .or_else(|| details.and_then(|v| v.get("cache_write_tokens")))
            .or_else(|| map.get("cache_write_tokens"))
            .and_then(Value::as_u64);
        let creation = map.get("cache_creation");
        let ttl = details.and_then(|v| v.get("cache_write_tokens_details"));
        let periods = [
            creation.and_then(|v| v.get("ephemeral_5m_input_tokens")),
            creation.and_then(|v| v.get("ephemeral_1h_input_tokens")),
            ttl.and_then(|v| v.get("ttl_30m_tokens")),
            ttl.and_then(|v| v.get("ttl_12h_tokens")),
        ]
        .map(|v| v.and_then(Value::as_u64));
        self.total = total.or(self.total);
        for (old, new) in self.periods.iter_mut().zip(periods) {
            *old = new.or(*old);
        }
    }

    fn usage(&self) -> Usage {
        let mut periods = self.periods;
        let sum = periods
            .iter()
            .flatten()
            .try_fold(0u64, |a, b| a.checked_add(*b));
        let complete = (periods[0].is_some() && periods[1].is_some())
            || (periods[2].is_some() && periods[3].is_some());
        let total = self.total.or_else(|| complete.then_some(sum).flatten());
        if total.is_none()
            || sum.is_none()
            || total.is_some_and(|t| sum.is_some_and(|s| s > t || (complete && s != t)))
        {
            periods = [None; 4];
        }
        Usage {
            cache_write: total,
            cache_write_5m: periods[0],
            cache_write_1h: periods[1],
            cache_write_30m: periods[2],
            cache_write_12h: periods[3],
            ..Usage::default()
        }
    }
}

/// One number inside a `…_details` object.
fn nested(map: &Map<String, Value>, name: &str, field: &str) -> Option<u64> {
    map.get(name)?.get(field)?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_all(chunks: &[&[u8]]) -> Option<Usage> {
        let mut scanner = Scanner::default();
        for chunk in chunks {
            scanner.push(chunk);
        }
        scanner.usage()
    }

    /// The shape a buffered answer carries, and the one the edge's own gzip
    /// turns into arbitrary chunk boundaries.
    const ANSWER: &[u8] = br#"{"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":"hello"}}],"usage":{"prompt_tokens":18234,"prompt_tokens_details":{"cached_tokens":18200},"completion_tokens":891,"completion_tokens_details":{"reasoning_tokens":742},"total_tokens":19125}}"#;

    #[test]
    fn a_buffered_answer_reports_its_counts() {
        assert_eq!(
            scan_all(&[ANSWER]),
            Some(Usage {
                prompt: 18234,
                cached: Some(18200),
                completion: 891,
                reasoning: Some(742),
                cache_write: None,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        );
    }

    /// Nothing about a chunk boundary is known in advance, so a feed that cuts
    /// every byte is the honest test: SSE chunks arrive on their own framing,
    /// not the codec's.
    #[test]
    fn a_stream_split_anywhere_still_reports_them() {
        for cut in 1..ANSWER.len() {
            let (head, tail) = ANSWER.split_at(cut);
            assert_eq!(
                scan_all(&[head, tail]),
                Some(Usage {
                    prompt: 18234,
                    cached: Some(18200),
                    completion: 891,
                    reasoning: Some(742),
                    cache_write: None,
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                }),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_streamed_answer_reports_the_last_usage_it_carried() {
        let stream = [
            &b"data: {\"choices\":[{\"delta\":{\"content\":\"tok\"}}]}\n\n"[..],
            // SGLang-style `null` on the way through.
            &b"data: {\"choices\":[],\"usage\":null}\n\n"[..],
            &b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"reasoning_tokens\":1}}\n\n"
                [..],
            &b"data: [DONE]\n\n"[..],
        ];
        assert_eq!(
            scan_all(&stream),
            Some(Usage {
                prompt: 10,
                cached: None,
                completion: 2,
                reasoning: Some(1),
                cache_write: None,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        );
    }

    #[test]
    fn a_later_usage_replaces_an_earlier_one() {
        let first = br#"{"usage":{"prompt_tokens":10,"completion_tokens":2}}"#;
        let second = br#"{"usage":{"prompt_tokens":10,"completion_tokens":40}}"#;
        assert_eq!(
            scan_all(&[first, second]).map(|usage| usage.completion),
            Some(40)
        );
    }

    #[test]
    fn content_that_merely_looks_like_usage_is_not_counted() {
        // The word escaped inside generated content, and a field-like object
        // in that content: neither is a usage object.
        let escaped = br#"{"choices":[{"message":{"content":"a \"usage\" field"}}]}"#;
        let object_in_text = br#"{"choices":[{"message":{"content":"{\"usage\":{\"prompt_tokens\":999,\"completion_tokens\":1}}"}}]}"#;
        let other_field = br#"{"echo":{"usage":{"prompt_tokens":1,"completion_tokens":1}}}"#;
        let unterminated = br#"{"usage":{"prompt_tokens":1,"completion_tokens":1"#;

        assert_eq!(scan_all(&[escaped]), None);
        assert_eq!(scan_all(&[object_in_text]), None);
        assert_eq!(scan_all(&[unterminated]), None);
        // A nested object that is not the usage field still reads as counts —
        // it is the key's own object, and every engine here means that key.
        assert_eq!(scan_all(&[other_field]).map(|usage| usage.prompt), Some(1));
    }

    #[test]
    fn a_usage_object_that_never_closes_is_abandoned() {
        let mut stream = b"data: {\"usage\":{\"prompt_tokens\":1,".to_vec();
        stream.resize(HOLD + 4096, b'x');
        assert_eq!(scan_all(&[&stream]), None);

        // The next real one is still read: the abandoned candidate did not
        // wedge the scanner.
        let mut scanner = Scanner::default();
        scanner.push(&stream);
        scanner.push(br#"{"usage":{"prompt_tokens":7,"completion_tokens":3}}"#);
        assert_eq!(scanner.usage().map(|usage| usage.prompt), Some(7));
    }

    /// Anthropic reports the cached and the newly cached prefix beside
    /// `input_tokens`; the prompt is all three, so `cached` never exceeds it.
    #[test]
    fn an_anthropic_prompt_includes_what_its_cache_served_and_wrote() {
        let answer = br#"{"type":"message","usage":{"input_tokens":12,"cache_creation_input_tokens":800,"cache_read_input_tokens":17000,"output_tokens":431}}"#;
        assert_eq!(
            scan_all(&[answer]),
            Some(Usage {
                prompt: 17_812,
                cached: Some(17_000),
                completion: 431,
                reasoning: None,
                cache_write: Some(800),
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        );

        // A stream: `message_start` opens with a placeholder output count, and
        // the closing `message_delta` carries the cumulative totals.
        let stream = [
            &br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":12,"cache_creation_input_tokens":800,"cache_read_input_tokens":17000,"output_tokens":1}}}

"#[..],
            &br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":431}}

"#[..],
        ];
        assert_eq!(
            scan_all(&stream).map(|usage| (usage.prompt, usage.cached, usage.completion)),
            Some((17_812, Some(17_000), 431))
        );
        let joined = stream.concat();
        for size in [1, 7, 31, joined.len()] {
            assert_eq!(
                scan_all(&joined.chunks(size).collect::<Vec<_>>()),
                scan_all(&stream)
            );
        }
    }

    #[test]
    fn partial_counts_preserve_input_and_replace_cumulative_output() {
        let mut scanner = Scanner::default();
        scanner.push(br#"{"usage":{"output_tokens":2}}"#);
        assert_eq!(scanner.usage(), None);
        assert_eq!(scanner.cumulative_output(), Some(2));
        scanner.push(br#"{"usage":{"input_tokens":10,"cache_read_input_tokens":20}}"#);
        assert_eq!(scanner.usage().unwrap().prompt, 30);
        assert_eq!(scanner.cumulative_output(), Some(2));
        scanner.push(br#"{"usage":{"output_tokens":40}}"#);
        assert_eq!(scanner.usage().unwrap().completion, 40);
        assert_eq!(scanner.cumulative_output(), Some(40));
        scanner.push(
            br#"{"usage":{"input_tokens":0,"cache_creation_input_tokens":5,"output_tokens":0}}"#,
        );
        assert_eq!(scanner.cumulative_output(), None);
        assert_eq!(
            scanner.usage(),
            Some(Usage {
                prompt: 25,
                cached: Some(20),
                completion: 0,
                reasoning: None,
                cache_write: Some(5),
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        );
    }

    #[test]
    fn early_output_is_timed_without_inventing_billable_usage() {
        for (early, final_counts) in [
            (
                r#"{"usage":{"output_tokens":10}}"#,
                r#"{"usage":{"input_tokens":20,"output_tokens":120}}"#,
            ),
            (
                r#"{"usage":{"completion_tokens":10}}"#,
                r#"{"usage":{"prompt_tokens":20,"completion_tokens":120}}"#,
            ),
            (
                r#"{"usageMetadata":{"candidatesTokenCount":3,"thoughtsTokenCount":7}}"#,
                r#"{"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":113,"thoughtsTokenCount":7}}"#,
            ),
        ] {
            let mut scanner = Scanner::default();
            for byte in early.as_bytes().chunks(1) {
                scanner.push(byte);
            }
            assert_eq!(scanner.cumulative_output(), Some(10));
            assert_eq!(scanner.usage(), None);
            scanner.push(final_counts.as_bytes());
            assert_eq!(scanner.cumulative_output(), Some(120));
            let usage = scanner.usage().unwrap();
            assert_eq!((usage.prompt, usage.completion), (20, 120));
        }
    }

    #[test]
    fn a_correction_inside_one_chunk_invalidates_the_whole_interval() {
        let mut scanner = Scanner::default();
        scanner.push(br#"{"usage":{"input_tokens":20,"output_tokens":10}}"#);
        scanner.push(
            br#"{"usage":{"output_tokens":120}}
                         {"usage":{"output_tokens":20}}
                         {"usage":{"output_tokens":130}}"#,
        );
        assert_eq!(scanner.cumulative_output(), None);
        scanner.push(br#"{"usage":{"output_tokens":140}}"#);
        assert_eq!(scanner.cumulative_output(), None);
        assert_eq!(scanner.usage().unwrap().completion, 140);
    }

    /// The Responses API's `input_tokens` already counts its cache.
    #[test]
    fn a_responses_prompt_is_not_counted_twice() {
        let answer = br#"{"usage":{"input_tokens":5000,"input_tokens_details":{"cached_tokens":4096},"output_tokens":20}}"#;
        assert_eq!(
            scan_all(&[answer]).map(|usage| (usage.prompt, usage.cached)),
            Some((5000, Some(4096)))
        );
    }

    /// The ChatGPT backend's `usage` attributes the turn to every item of the
    /// conversation, so a long Codex session reports its counts in an object
    /// far larger than `HOLD`. Only its shallow part is kept, so its size does
    /// not matter, nor where a chunk boundary cuts it.
    #[test]
    fn a_usage_object_of_any_size_is_read_wherever_it_is_cut() {
        let items = (0..2_000)
            .map(|item| {
                format!(
                    r#""at_{item:04}":{{"cache_write_tokens":0,"cached_tokens":96,"input_tokens":96,"output_tokens":0}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let event = format!(
            "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"tools\":[],\"usage\":{{\"attribution\":{{\"items\":{{{items}}}}},\"input_tokens\":204339,\"input_tokens_details\":{{\"cache_write_tokens\":0,\"cached_tokens\":203392}},\"output_tokens\":737,\"output_tokens_details\":{{\"reasoning_tokens\":516}},\"total_tokens\":205076}},\"user\":null}}}}\n\n"
        );
        assert!(event.len() > 20 * HOLD, "{}", event.len());

        for size in [1, 7, 1_000, 4_096, 16_384, 65_536, event.len()] {
            let chunks = event.as_bytes().chunks(size).collect::<Vec<_>>();
            assert_eq!(
                scan_all(&chunks),
                Some(Usage {
                    prompt: 204_339,
                    cached: Some(203_392),
                    completion: 737,
                    reasoning: Some(516),
                    cache_write: Some(0),
                    cache_write_5m: None,
                    cache_write_1h: None,
                    cache_write_30m: None,
                    cache_write_12h: None,
                }),
                "chunks of {size}"
            );
        }
    }

    #[test]
    fn counts_without_both_numbers_are_not_a_usage_object() {
        assert_eq!(scan_all(&[br#"{"usage":{"total_tokens":12}}"#]), None);
        assert_eq!(
            scan_all(&[br#"{"usage":{"prompt_tokens":12,"completion_tokens":0}}"#]),
            Some(Usage {
                prompt: 12,
                reasoning: None,
                cached: None,
                completion: 0,
                cache_write: None,
                cache_write_5m: None,
                cache_write_1h: None,
                cache_write_30m: None,
                cache_write_12h: None,
            })
        );
    }

    #[test]
    fn lifetime_writes_survive_chunk_boundaries_and_cumulative_updates() {
        let cases: &[(&[u8], Usage)] = &[
            (br#"{"usage":{"input_tokens":12,"cache_read_input_tokens":17000,"cache_creation_input_tokens":800,"cache_creation":{"ephemeral_5m_input_tokens":500,"ephemeral_1h_input_tokens":300},"output_tokens":431}}"#,
                Usage { prompt: 17812, cached: Some(17000), completion: 431, cache_write: Some(800), cache_write_5m: Some(500), cache_write_1h: Some(300), ..Usage::default() }),
            (br#"{"usage":{"input_tokens":12000,"input_tokens_details":{"cached_tokens":4000,"cache_write_tokens":7000,"cache_write_tokens_details":{"ttl_30m_tokens":3000,"ttl_12h_tokens":4000}},"output_tokens":20}}"#,
                Usage { prompt: 12000, cached: Some(4000), completion: 20, cache_write: Some(7000), cache_write_30m: Some(3000), cache_write_12h: Some(4000), ..Usage::default() }),
            (br#"{"usage":{"prompt_tokens":12000,"prompt_tokens_details":{"cached_tokens":4000,"cache_write_tokens":7000},"completion_tokens":20}}"#,
                Usage { prompt: 12000, cached: Some(4000), completion: 20, cache_write: Some(7000), ..Usage::default() }),
        ];
        for (bytes, expected) in cases {
            for cut in 0..bytes.len() {
                assert_eq!(
                    scan_all(&[&bytes[..cut], &bytes[cut..]]),
                    Some(*expected),
                    "cut {cut}"
                );
            }
        }
        let mut scanner = Scanner::default();
        scanner.push(cases[0].0);
        scanner.push(br#"data: {"usage":{"output_tokens":500}}"#);
        assert_eq!(
            scanner.usage(),
            Some(Usage {
                completion: 500,
                ..cases[0].1
            })
        );
        scanner.push(br#"data: {"usage":{"cache_creation_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0},"output_tokens":0}}"#);
        let usage = scanner.usage().unwrap();
        assert_eq!(
            (
                usage.prompt,
                usage.cache_write,
                usage.cache_write_5m,
                usage.cache_write_1h,
                usage.completion
            ),
            (17012, Some(0), Some(0), Some(0), 0)
        );
    }

    #[test]
    fn a_details_only_update_preserves_cumulative_counts() {
        let mut scanner = Scanner::default();
        scanner.push(br#"{"usage":{"input_tokens":100,"output_tokens":10}}"#);
        scanner.push(br#"{"usage":{"input_tokens_details":{"cache_write_tokens":40,"cache_write_tokens_details":{"ttl_30m_tokens":30,"ttl_12h_tokens":10}}}}"#);
        let usage = scanner.usage().unwrap();
        assert_eq!(usage.prompt, 100);
        assert_eq!(usage.completion, 10);
        assert_eq!(usage.cache_write, Some(40));
        assert_eq!(usage.cache_write_30m, Some(30));
        assert_eq!(usage.cache_write_12h, Some(10));
    }

    #[test]
    fn invalid_partitions_are_unknown_instead_of_double_billed() {
        let scan = |s: &str| scan_all(&[s.as_bytes()]).unwrap();
        let inconsistent = scan(
            r#"{"usage":{"input_tokens":100,"input_tokens_details":{"cache_write_tokens":80,"cache_write_tokens_details":{"ttl_30m_tokens":50,"ttl_12h_tokens":50}},"output_tokens":1}}"#,
        );
        assert_eq!(inconsistent.cache_write, Some(80));
        assert_eq!(
            (inconsistent.cache_write_30m, inconsistent.cache_write_12h),
            (None, None)
        );
        let too_many = scan(
            r#"{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":50,"cache_write_tokens":80},"output_tokens":1}}"#,
        );
        assert_eq!(too_many.cache_write, None);
        let incomplete = scan(
            r#"{"usage":{"input_tokens":100,"input_tokens_details":{"cache_write_tokens_details":{"ttl_30m_tokens":50}},"output_tokens":1}}"#,
        );
        assert_eq!(
            (incomplete.cache_write, incomplete.cache_write_30m),
            (None, None)
        );
        let derived = scan(
            r#"{"usage":{"input_tokens":10,"cache_creation":{"ephemeral_5m_input_tokens":50,"ephemeral_1h_input_tokens":0},"output_tokens":1}}"#,
        );
        assert_eq!((derived.prompt, derived.cache_write), (60, Some(50)));
        let overflow = scan(
            r#"{"usage":{"input_tokens":100,"input_tokens_details":{"cache_write_tokens":80,"cache_write_tokens_details":{"ttl_30m_tokens":18446744073709551615,"ttl_12h_tokens":1}},"output_tokens":1}}"#,
        );
        assert_eq!(
            (overflow.cache_write_30m, overflow.cache_write_12h),
            (None, None)
        );
    }

    #[test]
    fn header_lifetimes_split_only_a_reported_total() {
        const KIMI: &[u8] = br#"{"usage":{"prompt_tokens":12000,"prompt_tokens_details":{"cached_tokens":4000,"cache_write_tokens":7000},"completion_tokens":20}}"#;
        const ANTHROPIC: &[u8] = br#"{"usage":{"input_tokens":12,"cache_read_input_tokens":17000,"cache_creation_input_tokens":800,"cache_creation":{"ephemeral_5m_input_tokens":500,"ephemeral_1h_input_tokens":300},"output_tokens":431}}"#;
        let scan = |five: Option<&str>, hour: Option<&str>, body: &[u8]| {
            let mut scanner = Scanner::default();
            scanner.header_writes(five, hour);
            scanner.push(body);
            let usage = scanner.usage().unwrap();
            (
                usage.cache_write,
                usage.cache_write_5m,
                usage.cache_write_1h,
            )
        };
        assert_eq!(
            scan(Some("3000"), Some(" 4000 "), KIMI),
            (Some(7000), Some(3000), Some(4000))
        );
        assert_eq!(
            scan(Some("7000"), None, KIMI),
            (Some(7000), Some(7000), None)
        );
        // A split that does not add up, or is not a count, stays unknown.
        for (five, hour) in [
            (Some("3000"), Some("3000")),
            (Some("8000"), None),
            (Some("18446744073709551615"), Some("1")),
            (Some("x"), Some("-1")),
            (None, None),
        ] {
            assert_eq!(
                scan(five, hour, KIMI),
                (Some(7000), None, None),
                "{five:?} {hour:?}"
            );
        }
        // Headers invent no total, and the body's own split wins.
        assert_eq!(scan(Some("0"), Some("0"), ANSWER), (None, None, None));
        assert_eq!(
            scan(Some("800"), Some("0"), ANTHROPIC),
            (Some(800), Some(500), Some(300))
        );
    }

    #[test]
    fn deep_attribution_does_not_hide_the_lifetime_breakdown() {
        let attribution = (0..2000)
            .map(|i| format!(r#""item{i}":{{"tokens":123}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let answer = format!(
            r#"{{"usage":{{"attribution":{{"items":{{{attribution}}}}},"input_tokens":100,"input_tokens_details":{{"cache_write_tokens":80,"cache_write_tokens_details":{{"ttl_30m_tokens":30,"ttl_12h_tokens":50}}}},"output_tokens":1}}}}"#
        );
        for size in [1, 7, 4096, answer.len()] {
            let usage = scan_all(&answer.as_bytes().chunks(size).collect::<Vec<_>>()).unwrap();
            assert_eq!(
                (usage.cache_write_30m, usage.cache_write_12h),
                (Some(30), Some(50))
            );
        }
    }

    #[test]
    fn bogus_prompt_tokens_does_not_wipe_prior_input_and_reasoning_only_updates_apply() {
        let mut scanner = Scanner::default();
        scanner.push(br#"{"usage":{"input_tokens":100,"output_tokens":1}}"#);
        scanner.push(br#"{"usage":{"prompt_tokens":"not-a-number"}}"#);
        scanner.push(br#"{"usageMetadata":{"promptTokenCount":"bad"}}"#);
        scanner.push(br#"{"usage":{"output_tokens_details":{"reasoning_tokens":15}}}"#);
        scanner.push(br#"{"usage":{"output_tokens":42}}"#);
        let usage = scanner.usage().unwrap();
        assert_eq!(usage.prompt, 100);
        assert_eq!(usage.completion, 42);
        assert_eq!(usage.reasoning, Some(15));
    }

    #[test]
    fn gemini_usage_metadata_reads_buffered_sse_and_json_array_streams_across_any_cut() {
        let buffered = br#"{"candidates":[{"content":{"parts":[{"text":"hello"}]}}],"usageMetadata":{"promptTokenCount":18234,"cachedContentTokenCount":16000,"candidatesTokenCount":149,"thoughtsTokenCount":742,"toolUsePromptTokenCount":50,"totalTokenCount":19175,"promptTokensDetails":[{"modality":"TEXT","tokenCount":18234}],"candidatesTokensDetails":[{"modality":"TEXT","tokenCount":149}]}}"#;
        let expected = Usage {
            prompt: 18_284,
            cached: Some(16_000),
            completion: 891,
            reasoning: Some(742),
            ..Usage::default()
        };
        for cut in 0..=buffered.len() {
            assert_eq!(
                scan_all(&[&buffered[..cut], &buffered[cut..]]),
                Some(expected),
                "cut at {cut}"
            );
        }

        // SSE stream: early chunk has only promptTokenCount, middle has thoughts only,
        // final has cumulative candidates + thoughts.
        let sse = [
            &b"data: {\"candidates\":[],\"usageMetadata\":{\"promptTokenCount\":500,\"totalTokenCount\":500}}\n\n"[..],
            &b"data: {\"candidates\":[],\"usageMetadata\":{\"promptTokenCount\":500,\"thoughtsTokenCount\":120,\"totalTokenCount\":620}}\n\n"[..],
            &b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":500,\"cachedContentTokenCount\":400,\"candidatesTokenCount\":30,\"thoughtsTokenCount\":120,\"totalTokenCount\":650}}\n\n"[..],
        ];
        assert_eq!(
            scan_all(&sse),
            Some(Usage {
                prompt: 500,
                cached: Some(400),
                completion: 150,
                reasoning: Some(120),
                ..Usage::default()
            })
        );

        // JSON array stream (default streamGenerateContent without ?alt=sse) and thoughts-only turn.
        let array = br#"[{"candidates":[],"usageMetadata":null},{"candidates":[],"usageMetadata":{"promptTokenCount":100,"thoughtsTokenCount":64,"totalTokenCount":164}}]"#;
        assert_eq!(
            scan_all(&[array]),
            Some(Usage {
                prompt: 100,
                cached: None,
                completion: 64,
                reasoning: Some(64),
                ..Usage::default()
            })
        );

        // Escaped text, incomplete metadata, inconsistent cache, and overflow are rejected or normalized.
        assert_eq!(
            scan_all(&[
                br#"{"text":"{\"usageMetadata\":{\"promptTokenCount\":99,\"candidatesTokenCount\":1}}"}"#
            ]),
            None
        );
        assert_eq!(
            scan_all(&[br#"{"usageMetadata":{"promptTokenCount":100,"totalTokenCount":100}}"#]),
            None
        );
        assert_eq!(
            scan_all(&[
                br#"{"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":200,"candidatesTokenCount":10}}"#
            ]),
            Some(Usage {
                prompt: 100,
                cached: None,
                completion: 10,
                ..Usage::default()
            })
        );
        assert_eq!(
            scan_all(&[
                br#"{"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":18446744073709551615,"thoughtsTokenCount":1}}"#
            ]),
            None
        );
    }
}
