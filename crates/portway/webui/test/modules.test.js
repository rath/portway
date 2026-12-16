import { displayModel, setModelAliases, displayNotes } from "../static/js/modelnames.js";
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { desktopNotification, requestNotifications } from "../static/js/dom.js";
import { ALL_COLUMNS, decodeRate, detailFields, eventLine, lineText, parseColumns } from "../static/js/eventline.js";
import { CELLS, HAND_MAX, PATH_FLOOR, Widths, cellsOf, handWidth, parseHand, rowCells, shown, template } from "../static/js/eventtable.js";
import { ALL, TROUBLE, compile, inUse, modeAccepts, modeLabel, nextMode, tokenize } from "../static/js/filter.js";
import { EventStore } from "../static/js/ring.js";
import { Bars, Traffic, rate } from "../static/js/series.js";
import { Flights, describe } from "../static/js/flights.js";
import { cell, toCsv } from "../static/js/export.js";
import { MONOCHROME, THEMES, TOKENS, contrast, css, deltaE, resolve } from "../static/js/themes.js";

const request = (overrides = {}) => ({
  seq: 1, kind: "request", ts: 1727000000, stamp: "12:34:56",
  upstream: "model-alpha", model: "model-alpha", method: "POST", path: "/v1/chat/completions",
  route: "POST ../completions", route_known: true, status: 200,
  dns: null, tcp: null, tls: null, reused: true, handshake: null,
  body_len: 471859, wire_len: 113246, coding: "zstd", upload: 0.012, ttfb: 0.84,
  received: 2048, received_wire: 900, received_agent: 2048,
  upstream_encoding: "gzip", agent_encoding: null, download: 1.5, max_gap: 0.4, complete: true,
  stream_timing: { span: 1.5, max_gap: 0.4, chunks: 42 }, decode: { rate: 594, approx: false },
  usage: { prompt: 91234, cached: 91100, completion: 891, reasoning: null },
  trouble: false, flight: 7,
  ...overrides,
});

const log = (overrides = {}) => ({
  seq: 2, kind: "log", ts: 1727000001, stamp: "12:34:57", level: "WARNING",
  message: "origin 415: retrying identity once", trouble: true, ...overrides,
});

const every = new Set(ALL_COLUMNS);

test("a request line reads like the terminal's", () => {
  assert.equal(
    lineText(eventLine(request(), every)),
    "12:34:56 200 model-alpha POST ../completions 461KB→111KB -76% 12ms ttfb 840ms down 2KB→0.9KB -56% 1.50s tok 91.2K(99% cached)→891 594 tok/s",
  );
  assert.deepEqual(
    eventLine(request(), new Set(["decode"])),
    [{ text: "594", tone: "good" }, { text: " ", tone: null }, { text: "tok/s", tone: "dim" }],
  );
  for (const decode of [null, undefined]) {
    const unmeasured = request({ decode, download: 10, stream_timing: null });
    assert.equal(decodeRate(unmeasured), null);
    assert.deepEqual(eventLine(unmeasured, new Set(["decode"])), []);
    assert.equal(CELLS.find((cell) => cell.key === "decode").read(unmeasured), null);
    assert.equal(compile("decode:>0").test(unmeasured), false);
  }
  const shortGemini = request({ path: "/v1internal:streamGenerateContent", download: 4.5, decode: { rate: 594, approx: true } });
  assert.deepEqual(
    eventLine(shortGemini, new Set(["decode"])),
    [{ text: "~594", tone: "dim" }, { text: " ", tone: null }, { text: "tok/s", tone: "dim" }],
  );
  assert.equal(Object.fromEntries(detailFields(shortGemini)).decode, "~594 tok/s (estimate; 1.50s, 42 chunks)");
  assert.equal(
    Object.fromEntries(detailFields(request({ decode: { rate: 594, approx: true }, stream_timing: { span: 1.5, max_gap: 0.4, chunks: 0 } }))).decode,
    "~594 tok/s (estimate; 1.50s)",
  );
  assert.equal(
    Object.fromEntries(detailFields(request({ decode: { rate: 594, approx: true }, stream_timing: null }))).decode,
    "~594 tok/s (estimate)",
  );
  assert.equal(Object.fromEntries(detailFields(request())).decode, "594 tok/s");
  const approxCell = CELLS.find((c) => c.key === "decode").read(shortGemini);
  assert.equal(approxCell.text, "~594");
  assert.equal(approxCell.tone, "dim");
  assert.match(approxCell.title, /891 out \/ 1\.50s/);
  assert.match(approxCell.title, /estimate, final usage only/);
  assert.match(approxCell.title, /before the first body chunk/);
  const noTiming = CELLS.find((c) => c.key === "decode").read(request({ decode: { rate: 594, approx: true }, stream_timing: null }));
  assert.match(noTiming.title, /891 out \/ not measured/);
});

test("decode tooltips explain the interval used for the rate", () => {
  const cell = CELLS.find((c) => c.key === "decode");
  const measured = request({
    usage: { prompt: 20, completion: 120 },
    stream_timing: {
      span: 7.5, max_gap: 1.3, chunks: 9,
      token_progress: { start_at: 0.2, start_tokens: 20, end_at: 1.2, end_tokens: 120 },
    },
    decode: { rate: 100, approx: false },
  });
  assert.equal(cell.read(measured).title, "100 out / 1.00s (100.0 tok/s)");
  // A replayed event may have stale progress that the server has rejected.
  const estimate = { ...measured, decode: { rate: 16, approx: true } };
  assert.match(cell.read(estimate).title, /^120 out \/ 7\.50s \(~16\.0 tok\/s/);
});

test("positive sub-millisecond decode intervals never read as zero", () => {
  const cell = CELLS.find((c) => c.key === "decode");
  const estimate = request({
    stream_timing: { span: 0.0001, chunks: 2 },
    decode: { rate: 8910000, approx: true },
  });
  assert.match(Object.fromEntries(detailFields(estimate)).decode, /<1ms, 2 chunks/);
  assert.match(cell.read(estimate).title, /891 out \/ <1ms/);
  const measured = request({
    stream_timing: {
      span: 0.1, chunks: 3,
      token_progress: { start_at: 0, start_tokens: 890, end_at: 0.0005, end_tokens: 891 },
    },
    decode: { rate: 2000, approx: false },
  });
  assert.equal(cell.read(measured).title, "1 out / <1ms (2000.0 tok/s)");
});

test("marks take a separator's place, and off fields close their gap", () => {
  const cut = request({ complete: false, handshake: 0.03, dns: 0.01, tcp: 0.01, tls: 0.01, reused: false });
  assert.equal(
    lineText(eventLine(cut, new Set(["time", "status", "cut", "model", "route"]))),
    "12:34:56 200✂model-alpha POST ../completions.",
  );
  assert.equal(lineText(eventLine(request(), new Set(["status", "ttfb"]))), "200 ttfb 840ms");
  const bare = request({ body_len: 0, wire_len: 0, coding: null, usage: null, decode: null });
  assert.equal(lineText(eventLine(bare, new Set(["sizes", "tokens", "status"]))), "200");
});

test("a coded upstream hop pairs the answer with what it carried", () => {
  // Behind a receiver: what the tunnel carried, though the agent got it decoded.
  const line = lineText(eventLine(request({ download: null }), new Set(["down"])));
  assert.equal(line, "down 2KB→0.9KB -56%");
  const both = lineText(eventLine(request({ received_agent: 512, download: null }), new Set(["down"])));
  assert.equal(both, "down 2KB→0.9KB -56%", "the upstream hop wins");
  const fields = Object.fromEntries(detailFields(request()));
  assert.equal(fields.download, "0.9KB on the wire -> 2KB decoded (gzip, -56%)");
});

test("the detail names the tier a request asked for beside its model", () => {
  assert.equal(Object.fromEntries(detailFields(request())).model, "model-alpha");
  assert.equal(Object.fromEntries(detailFields(request({ tier: "tier-a" }))).model, "model-alpha · tier-a");
  assert.equal(Object.fromEntries(detailFields(request({ model: "", tier: "tier-a" }))).model, "- · tier-a");
});

test("a re-encoded download shows what the agent got", () => {
  const identity = { upstream_encoding: "identity", received_wire: 2048 };
  const line = lineText(eventLine(request({ ...identity, received_agent: 512, download: null }), new Set(["down"])));
  assert.equal(line, "down 2KB→0.5KB -75%");
  assert.equal(lineText(eventLine(request({ ...identity, download: null }), new Set(["down"]))), "down 2KB");
});

test("a log line names the level from WARNING up", () => {
  assert.equal(lineText(eventLine(log(), every)), "12:34:57 WARNING origin 415: retrying identity once");
  assert.equal(lineText(eventLine(log({ level: "INFO", message: "hi" }), every)), "12:34:57 hi");
});

test("the detail popup's fields are the terminal's", () => {
  const fields = Object.fromEntries(detailFields(request()));
  assert.equal(fields.connection, "reused from the pool");
  assert.equal(fields.upload, "461KB -> 111KB (zstd, -76%)");
  assert.equal(fields.tokens, "91234 in (91100 cached) -> 891 out");
  assert.equal(fields.decode, "594 tok/s");
  assert.equal(Object.fromEntries(detailFields(request({ decode: null }))).decode, "not measured");
  assert.equal(fields["longest gap"], "400ms");
  assert.equal(Object.fromEntries(detailFields(request({ max_gap: null })))["longest gap"], "not measured");
  assert.equal(fields.ended, "upstream body finished");
});

test("the table spells the route out, one cell per field", () => {
  const widths = new Widths();
  widths.add(request());
  const cells = shown(every, widths);
  const row = Object.fromEntries(rowCells(request({ path: "/openai/deployments/gpt/chat/completions", route_known: false }), cells)
    .map((cell) => [cell.key, cell]));
  assert.equal(row.method.text, "POST");
  assert.equal(row.path.text, "/openai/deployments/gpt/chat/completions");
  assert.equal(row.path.tone, "bold");
  assert.equal(row.raw.text, "461KB");
  assert.equal(row.wire.text, "111KB");
  assert.equal(row.saved.text, "-76%");
  assert.equal(row.prompt.text, "91.2K");
  assert.equal(row.cached.text, "99%");
  assert.equal(row.cached.title, "91100 cached");
  assert.equal(row.completion.text, "891");
  assert.equal(row.decode.text, "594");
  assert.ok(row.decode.numeric);
  assert.ok(row.ttfb.numeric && !row.path.numeric);
  const blank = rowCells(request({ body_len: 0, wire_len: 0, coding: null, usage: null, decode: null }), cells);
  assert.equal(blank.length, cells.length, "a blank cell still holds its place");
  assert.equal(blank.find((cell) => cell.key === "raw").text, "");
});

test("a cell takes room once some event fills it", () => {
  const widths = new Widths();
  const keys = () => shown(every, widths).map((cell) => cell.key);
  assert.deepEqual(keys(), ["time", "status", "model", "method", "path", "ttfb", "down"]);
  assert.equal(widths.add(log()), true, "a log record's stamp sizes the time");
  assert.equal(widths.chars.time, "12:34:57".length);
  assert.equal(widths.add(log({ message: "x".repeat(300) })), false, "its message runs across the row");
  assert.equal(widths.add(request()), true);
  assert.ok(!keys().includes("cut") && !keys().includes("dial") && !keys().includes("agent"));
  widths.add(request({ complete: false, handshake: 0.031, dns: 0.01, tcp: 0.01, tls: 0.011, received_agent: 512 }));
  assert.ok(keys().includes("cut") && keys().includes("dial") && keys().includes("agent"));
  assert.deepEqual(shown(new Set(["time", "route"]), widths).map((cell) => cell.key), ["time", "method", "path", "dial"]);
});

test("widths fit the widest text, never shrink, and stop at a cap", () => {
  const widths = new Widths();
  assert.equal(widths.chars.status, "status".length, "the header is the least");
  widths.add(request({ path: `/${"a".repeat(200)}` }));
  assert.equal(widths.chars.path, 120);
  widths.add(request({ path: "/v1/models" }));
  assert.equal(widths.chars.path, 120);
  const { tracks, least, gaps } = template(shown(new Set(["status", "route"]), widths), widths);
  assert.equal(tracks, `6ch 6ch minmax(${PATH_FLOOR}ch, 120ch) minmax(0, 1fr)`);
  assert.equal(least, 6 + 6 + PATH_FLOOR);
  assert.equal(gaps, 3);
  const short = new Widths();
  short.add(request());
  assert.equal(template(shown(new Set(["route"]), short), short).tracks, "6ch minmax(20ch, 20ch) minmax(0, 1fr)");
  assert.deepEqual(template([], short), { tracks: "minmax(0, 1fr)", least: 0, gaps: 0 });
});

test("a width set by hand wins, is bounded, and survives only when valid", () => {
  const widths = new Widths();
  widths.add(request());
  const cells = shown(new Set(["model", "route"]), widths);
  const { tracks, least } = template(cells, widths, { model: 30, path: 12 });
  assert.equal(tracks, "30ch 6ch 12ch minmax(0, 1fr)", "a hand-set path no longer flexes");
  assert.equal(least, 30 + 6 + 12);
  assert.equal(handWidth(0.4), 2);
  assert.equal(handWidth(17.6), 18);
  assert.equal(handWidth(1e6), HAND_MAX);
  assert.deepEqual(parseHand('{"model":30,"path":12.5,"nope":9,"ttfb":1}'), { model: 30 });
  assert.deepEqual(parseHand("not json"), {});
  assert.deepEqual(parseHand(null), {});
  assert.deepEqual(parseHand("[1,2]"), {});
});

test("every table cell belongs to a picker column, and every column has one", () => {
  assert.ok(CELLS.every((cell) => ALL_COLUMNS.includes(cell.column)));
  assert.ok(ALL_COLUMNS.every((name) => CELLS.some((cell) => cell.column === name)));
});

test("the column picker names the cells each column holds, from the table", () => {
  assert.deepEqual(cellsOf("down").map((cell) => cell.label), ["down", "↓ wire", "↓ saved", "to agent", "↓ time", "↓ gap"]);
  assert.deepEqual(cellsOf("model").map((cell) => cell.label), ["model", "upstream"]);
  assert.deepEqual(cellsOf("ttfb").map((cell) => cell.label), ["ttfb"]);
  assert.deepEqual(cellsOf("decode").map((cell) => cell.label), ["tok/s"]);
});

test("column lists are validated", () => {
  assert.deepEqual([...parseColumns(" time , route ")], ["time", "route"]);
  assert.throws(() => parseColumns("time,uri"), /uri/);
});

test("search terms, phrases and negation", () => {
  assert.deepEqual(tokenize('a -b "c d"').map((t) => [t.negated, t.text, t.phrase]),
    [[false, "a", false], [true, "b", false], [false, "c d", true]]);
  const events = [request(), request({ seq: 3, model: "beta", status: 502, trouble: true, max_gap: 21.3, decode: null }), log()];
  const run = (query) => events.filter(compile(query).test).map((e) => e.seq);
  assert.deepEqual(run(""), [1, 3, 2]);
  assert.deepEqual(run("status:5xx"), [3]);
  assert.deepEqual(run("status:>=400"), [3]);
  assert.deepEqual(run("model:alpha"), [1]);
  assert.deepEqual(run("-model:alpha is:request"), [3]);
  assert.deepEqual(run("is:trouble"), [3, 2]);
  assert.deepEqual(run("level:warning"), [2]);
  assert.deepEqual(run('"retrying identity"'), [2]);
  assert.deepEqual(run("ttfb:>500ms size:>400KB"), [1, 3]);
  assert.deepEqual(run("gap:>20s"), [3]);
  assert.deepEqual(run("gap:<1s"), [1]);
  assert.deepEqual(compile("gap:soon").errors.length, 1);
  assert.deepEqual(run("tok:>90K"), [1, 3]);
  assert.deepEqual(run("decode:>500"), [1]);
  assert.deepEqual(run("decode:500"), [1]);
  assert.deepEqual(run("decode:=500"), []);
  assert.deepEqual(run("decode:=594"), [1]);
  assert.deepEqual(run("ttfb:=500ms"), []);
  assert.deepEqual(run("ttfb:500ms"), [1, 3]);
  assert.deepEqual(run("decode:<500"), []);
  assert.deepEqual(compile("decode:fast").errors.length, 1);
  assert.deepEqual(run("completions"), [1, 3]);
  assert.deepEqual(compile("status:abc").errors.length, 1);
  assert.deepEqual(compile("status:").errors.length, 1);
  assert.deepEqual(compile("status:>").errors.length, 1);
  assert.deepEqual(compile("is:>cut").errors.length, 1);
  assert.deepEqual(run('route:"POST /v1/chat"'), [1, 3]);
  assert.deepEqual(tokenize('route:"a b" http://x').map((t) => t.text), ["route:a b", "http://x"]);
});

test("an upstream nothing has used yet is left out", () => {
  const models = [
    { name: "anthropic", requests: 26, in_flight: 0 },
    { name: "spare", requests: 0, in_flight: 0 },
    { name: "codex", requests: 0, in_flight: 1 },
  ];
  assert.deepEqual(inUse(models).map((model) => model.name), ["anthropic", "codex"]);
  assert.deepEqual(inUse([]), []);
});

test("a catalog, background request, or background disconnect log is hidden unless asked for", () => {
  const fetch = { method: "GET", path: "/codex/models", route: "GET /codex/models", route_known: false, catalog: true, model: "", upstream: "codex", body_len: 0, wire_len: 0, usage: null };
  const startup = { method: "POST", path: "/v1internal:fetchAvailableModels", route: "POST /v1internal:fetchAvailableModels", route_known: false, catalog: true, quiet: true, model: "", upstream: "agy", body_len: 0, wire_len: 0, usage: null };
  const bgAbort = log({ seq: 9, level: "INFO", message: "GET /backend-api/ps/plugins/tooling-state/turtle -> upstream=chatgpt reason=client_disconnect", trouble: false, quiet: true });
  const turnAbort = log({ seq: 10, level: "INFO", message: "POST /responses -> 200 | upstream=codex reason=client_disconnect", trouble: false, quiet: false });
  const events = [
    request(), request({ seq: 4, ...fetch }), request({ seq: 5, ...fetch, status: 503, trouble: true, quiet: false }),
    request({ seq: 6, ...fetch, status: 302, quiet: false }),
    request({ seq: 7, ...startup }), request({ seq: 8, ...startup, status: 502, trouble: true, quiet: false }),
    bgAbort, turnAbort,
  ];
  const run = (query, opts) => events.filter(compile(query, opts).test).map((e) => e.seq);
  assert.deepEqual(run(""), [1, 5, 6, 8, 10]);
  assert.deepEqual(run("", { showBackground: true }), [1, 4, 5, 6, 7, 8, 9, 10]);
  assert.deepEqual(run("upstream:codex"), [5, 6]);
  assert.deepEqual(run("upstream:codex", { showBackground: true }), [4, 5, 6]);
  assert.deepEqual(run("upstream:agy"), [8]);
  assert.deepEqual(run("is:catalog"), [4, 5, 6, 7, 8]);
  assert.deepEqual(run("is:background"), [4, 5, 6, 7, 8, 9]);
  assert.deepEqual(run("-is:catalog"), [1, 10]);
  assert.deepEqual(run("-is:background"), [1, 10]);
});

test("model-less request lines fall back to dim upstream while table and detail keep dash", () => {
  const unnamed = request({ model: "", upstream: "chatgpt" });
  assert.deepEqual(eventLine(unnamed, new Set(["model"])), [{ text: "chatgpt", tone: "dim" }]);
  assert.deepEqual(eventLine(request({ model: "", upstream: "" }), new Set(["model"])), [{ text: "-", tone: "dim" }]);
  assert.deepEqual(
    CELLS.find((c) => c.key === "model").read(unnamed),
    { text: "-", tone: "dim", title: "no model named" },
  );
  assert.equal(Object.fromEntries(detailFields(unnamed)).model, "-");
  assert.equal(Object.fromEntries(detailFields(unnamed)).upstream, "chatgpt");
});

test("the cycle filter walks all, trouble, then each upstream", () => {
  assert.equal(nextMode(ALL, ["a", "b"]), TROUBLE);
  assert.equal(nextMode(TROUBLE, ["a", "b"]), "a");
  assert.equal(nextMode("a", ["a", "b"]), "b");
  assert.equal(nextMode("b", ["a", "b"]), ALL);
  assert.equal(nextMode(TROUBLE, []), ALL);
  assert.ok(modeAccepts("model-alpha", request()));
  assert.ok(!modeAccepts("model-alpha", log()));
  // The mode is the upstream's name, which is the model's only under [models].
  assert.ok(modeAccepts("codex", request({ upstream: "codex", model: "gpt-x" })));
  assert.ok(!modeAccepts("gpt-x", request({ upstream: "codex", model: "gpt-x" })));
});

test("upstream IDs may be the names of built-in filters", () => {
  const events = [request({ upstream: "all" }), request({ upstream: "trouble" }), log()];
  const matches = (mode) => events.filter((event) => modeAccepts(mode, event));
  assert.deepEqual(matches("all"), [events[0]]);
  assert.deepEqual(matches("trouble"), [events[1]]);
  assert.deepEqual(matches(ALL), events);
  assert.deepEqual(matches(TROUBLE), [events[2]]);
  const upstreams = ["all", "trouble"];
  assert.equal(nextMode(TROUBLE, upstreams), "all");
  assert.equal(nextMode("all", upstreams), "trouble");
  assert.equal(nextMode("trouble", upstreams), ALL);
  assert.equal(modeLabel("all"), "upstream all");
  assert.equal(modeLabel("trouble"), "upstream trouble");
});

test("the store evicts, filters and resumes without duplicates", () => {
  const store = new EventStore(3);
  for (let seq = 1; seq <= 5; seq++) store.push(request({ seq, trouble: seq % 2 === 0 }));
  assert.equal(store.push(request({ seq: 4 })), false);
  assert.deepEqual(store.items.map((e) => e.seq), [3, 4, 5]);
  store.setFilter((e) => e.trouble);
  assert.deepEqual(store.filtered, [4]);
  store.push(request({ seq: 6, trouble: true }));
  assert.deepEqual(store.filtered, [4, 6]);
  store.push(request({ seq: 7 }));
  store.push(request({ seq: 8 }));
  assert.deepEqual(store.filtered, [6]);
  assert.equal(store.position(7), 0);
  const big = new EventStore(10);
  big.reset([request({ seq: 5 }), request({ seq: 6 })]);
  assert.equal(big.epoch, 1, "a reset tells measurements to start over");
  assert.equal(big.prepend([request({ seq: 3 }), request({ seq: 4 }), request({ seq: 6 })]), 2);
  assert.deepEqual(big.items.map((e) => e.seq), [3, 4, 5, 6]);
});

test("bars append only what this page has not counted", () => {
  const bars = new Bars();
  bars.load([[10, 5], [20, 5]], 2);
  bars.push([[20, 5], [30, 5]], 3);
  assert.deepEqual(bars.items, [[10, 5], [20, 5], [30, 5]]);
  bars.push([], 3);
  assert.equal(bars.items.length, 3);
});

test("traffic tails overwrite, append and zero-fill by second", () => {
  const traffic = new Traffic();
  traffic.load({ end: 10, up: [1, 2, 3], down: [0, 0, 0] });
  traffic.merge({ end: 12, up: [30, 4, 5], down: [0, 0, 0] });
  assert.deepEqual(traffic.up, [1, 2, 30, 4, 5]);
  traffic.merge({ end: 15, up: [9], down: [1] });
  assert.deepEqual(traffic.up, [1, 2, 30, 4, 5, 0, 0, 9]);
  assert.equal(traffic.end, 15);
});

test("rate is the terminal's: right-aligned integer means", () => {
  assert.deepEqual(rate([10, 20, 30], 1, 3), [10, 20, 30]);
  assert.deepEqual(rate([40], 1, 3), [0, 0, 40]);
  assert.deepEqual(rate([1, 2, 3, 4, 5], 2, 4), [0, 1, 3, 2]);
  assert.deepEqual(rate([1, 2], 0, 4), []);
});

test("flights age locally and leave when their record arrives", () => {
  const flights = new Flights();
  flights.load({ at_unix: 100, total: 2, more: 0, list: [
    { id: 1, phase: "prefill", age_s: 31, idle_s: 1, status: null, ttfb: null, received: 0, retries: 0 },
    { id: 2, phase: "stream", age_s: 5, idle_s: 61, status: 200, ttfb: 0.5, received: 4096, retries: 1 },
  ] });
  const [slow, stuck] = flights.list;
  assert.equal(describe(slow, flights.times(slow, 102)).warn, "slow prefill");
  assert.equal(flights.times(slow, 102).age, 33);
  const stream = describe(stuck, flights.times(stuck, 100));
  assert.equal(stream.text, "stream 200 ttfb 500ms ↓4KB 5.00s · retried 1×");
  assert.equal(stream.warn, "stalled");
  assert.ok(flights.finish(1));
  assert.equal(flights.total, 1);
  // Monotonic receipt time decouples local aging from server/browser clock skew.
  flights.load({ at_unix: 99999, total: 1, more: 0, list: [
    { id: 3, phase: "prefill", age_s: 2, idle_s: 2, status: null, ttfb: null, received: 0, retries: 0 },
  ] }, 50);
  assert.equal(flights.times(flights.list[0], 55).age, 7);
  flights.load(null);
  assert.equal(flights.available, false);
});

test("CSV quotes, and keeps spreadsheets from running cells", () => {
  assert.equal(cell("a,b"), '"a,b"');
  assert.equal(cell('say "hi"'), '"say ""hi"""');
  assert.equal(cell("=1+1"), "'=1+1");
  assert.equal(cell("-cmd"), "'-cmd");
  assert.equal(cell(" =1+1"), "' =1+1");
  assert.equal(cell("\n=1+1"), "\"'\n=1+1\"");
  assert.equal(cell(-5), "-5");
  const csv = toCsv([request(), log(), request({ ts: NaN })]);
  assert.ok(csv.startsWith("seq,time,kind,"));
  assert.equal(csv.split("\r\n").length, 5);
});

test("optional notification failures never interrupt background event processing", async (t) => {
  const original = globalThis.Notification;
  t.after(() => { globalThis.Notification = original; });
  globalThis.Notification = class {
    static permission = "default";
    static async requestPermission() { throw new Error("permission request refused"); }
    constructor() { throw new TypeError("service worker required"); }
  };
  assert.equal(await requestNotifications(), false);
  Notification.permission = "granted";
  assert.equal(await requestNotifications(), true);
  assert.equal(desktopNotification("Trouble", { body: "503" }), null);
  globalThis.Notification = class {
    static permission = "granted";
    constructor(title, options) { this.title = title; this.body = options.body; }
  };
  assert.equal(desktopNotification("Trouble", { body: "503" }).body, "503");
  Notification.permission = "denied";
  assert.equal(desktopNotification("Trouble", { body: "503" }), null);
});

test("tokens.css holds exactly the palettes themes.js lists", () => {
  const sheet = readFileSync(new URL("../static/css/tokens.css", import.meta.url), "utf8");
  assert.ok(sheet.endsWith(css()), "regenerate tokens.css from themes.js");
  assert.equal(new Set(THEMES.map((t) => t.id)).size, THEMES.length);
  assert.ok(THEMES.length >= 15);
});

test("every palette is readable", () => {
  for (const theme of THEMES) {
    const color = theme.tokens;
    for (const token of TOKENS) assert.match(color[token], /^#[0-9a-f]{6}$/, `${theme.id} ${token}`);
    for (const ground of ["bg", "surface", "surface-2"]) {
      for (const ink of ["text", "text-dim", "good", "warn", "bad", "model", "raw", "wire", "accent"]) {
        const ratio = contrast(color[ink], color[ground]);
        assert.ok(ratio >= 4.5, `${theme.id}: ${ink} on ${ground} is ${ratio.toFixed(2)}:1`);
      }
    }
    for (const ground of ["bg", "surface"]) {
      assert.ok(contrast(color.focus, color[ground]) >= 3, `${theme.id}: focus ring`);
    }
    assert.ok(contrast(color["on-accent"], color.accent) >= 4.5, `${theme.id}: on-accent`);
    if (!MONOCHROME.has(theme.id)) {
      assert.ok(deltaE(color.raw, color.wire) >= 15, `${theme.id}: raw and wire too alike`);
    }
  }
});

test("system follows the OS between the two Portway themes", () => {
  assert.equal(resolve("system", true), "portway-dark");
  assert.equal(resolve("system", false), "portway-light");
  assert.equal(resolve("nord", false), "nord");
  assert.equal(resolve("gone", true), "portway-dark");
});


test("aliases rename old events, search both identities, and leave exports and filters raw", () => {
  const event = request({ model: "vendor/long-name", upstream: "vendor/long-name" });
  const original = structuredClone(event);
  const store = new EventStore();
  store.push(event);
  // Populate the search cache before changing names.
  assert.equal(compile("friendly").test(event), false);
  try {
    assert.equal(setModelAliases({ "vendor/long-name": "friendly", "vendor/other": "friendly", friendly: "not-recursive" }), true);
    assert.equal(displayModel(event.model), "friendly");
    assert.equal(displayModel("toString"), "toString");
    assert.equal(lineText(eventLine(event, new Set(["model"]))), "friendly");
    const cell = CELLS.find((c) => c.key === "model").read(event);
    assert.deepEqual(cell, { text: "friendly", tone: "model", title: "vendor/long-name" });
    assert.equal(Object.fromEntries(detailFields(event))["model ID"], event.model);
    for (const query of ["friendly", "vendor/long-name", "model:friendly", "model:vendor/long-name"]) {
      assert.equal(compile(query).test(event), true, query);
    }
    assert.equal(modeAccepts("vendor/other", event), false);
    assert.ok(toCsv([event]).includes("vendor/long-name"));
    assert.deepEqual(event, original);
    assert.deepEqual(displayNotes({ rows: [{ model: event.model }], notes: [`${event.model}: no cache detail reported`] }), ["friendly: no cache detail reported"]);
    setModelAliases({ "vendor/long-name": "changed" });
    assert.equal(compile("friendly").test(event), false);
    assert.equal(compile("changed").test(event), true);
  } finally {
    setModelAliases({});
  }
  assert.equal(lineText(eventLine(event, new Set(["model"]))), event.model);
  assert.equal(compile("changed").test(event), false);
});

test("cache writes preserve total, lifetimes and unknown values in details and exports", () => {
  const event = request({ usage: { prompt: 17812, cached: 17000, completion: 431,
    cache_write: 800, cache_write_5m: 500, cache_write_1h: 300, cache_write_30m: null, cache_write_12h: null } });
  assert.equal(Object.fromEntries(detailFields(event))["cache writes"], "800 (5m: 500, 1h: 300)");
  assert.match(lineText(eventLine(event, every)), /800 written/);
  const lines = toCsv([event]).trim().split("\r\n");
  const headers = lines[0].split(",");
  const values = lines[1].split(",");
  assert.equal(values[headers.indexOf("cache_write_tokens")], "800");
  assert.equal(values[headers.indexOf("cache_write_1h_tokens")], "300");
  assert.equal(values[headers.indexOf("cache_write_12h_tokens")], "");
  assert.equal(Object.fromEntries(detailFields(request()))["cache writes"], "not reported");
  const zero = request({ usage: { ...event.usage, cache_write: 0, cache_write_5m: null, cache_write_1h: null } });
  assert.equal(Object.fromEntries(detailFields(zero))["cache writes"], "0");
  assert.doesNotMatch(lineText(eventLine(zero, every)), /written/);
});
