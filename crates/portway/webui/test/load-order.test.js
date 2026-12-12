import test from "node:test";
import assert from "node:assert/strict";
import { HistoryView } from "../static/js/views/history.js";
import { UsageView } from "../static/js/views/usage.js";

// These tests exercise async view state without browser layout or timers.
globalThis.document = { querySelector: () => ({}) };

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test("history keeps the latest selection when older requests finish last", async () => {
  for (const staleError of [false, true]) {
    const pending = [deferred(), deferred()];
    let calls = 0, expired = 0;
    const view = new HistoryView({ api: { report: () => pending[calls++].promise }, expired: () => expired++ });
    view.render = view.renderControls = () => {};
    const old = view.load();
    view.since = "1h";
    const current = view.load();
    pending[1].resolve({ span: "1h" });
    await current;
    if (staleError) pending[0].reject(Object.assign(new Error("old request"), { status: 401 }));
    else pending[0].resolve({ span: "24h" });
    await old;
    assert.equal(view.report.span, "1h");
    assert.equal(view.error, null);
    assert.equal(expired, 0);
  }
});

test("usage loads a changed range while an earlier range is pending", async () => {
  const pending = [deferred(), deferred()];
  const ranges = [];
  const view = new UsageView({ api: { usage: (range) => { ranges.push(range); return pending[ranges.length - 1].promise; } } });
  view.render = () => {};
  const old = view.load();
  view.range = "month";
  const current = view.load();
  await view.load(); // A timer must not duplicate the same pending range.
  assert.deepEqual(ranges, ["today", "month"]);
  pending[1].resolve({ range: "month" });
  await current;
  pending[0].resolve({ range: "today" });
  await old;
  assert.equal(view.table.range, "month");
});

test("a hidden view cannot expire a later session or reuse its pending read", async () => {
  for (const View of [UsageView, HistoryView]) {
    const pending = deferred();
    let calls = 0, expired = 0;
    const read = () => ++calls === 1 ? pending.promise : Promise.resolve({ rows: [] });
    const view = new View({ api: { usage: read, report: read }, expired: () => expired++ });
    view.render = view.renderControls = () => {};
    const old = view.load();
    view.hide();
    pending.reject(Object.assign(new Error("previous session"), { status: 401 }));
    await old;
    assert.equal(expired, 0);
    assert.equal(view.error, null);
    await view.load();
    assert.equal(calls, 2);
  }
});

test("returning to usage can read the same range before a previous response arrives", async () => {
  const pending = deferred();
  let calls = 0;
  const usage = () => ++calls === 1 ? pending.promise : Promise.resolve({ range: "today", total: 2 });
  const view = new UsageView({ api: { usage } });
  view.render = () => {};
  const old = view.load();
  view.hide();
  const current = view.load();
  pending.resolve({ range: "today", total: 1 });
  await Promise.all([old, current]);
  assert.equal(calls, 2);
  assert.equal(view.table.total, 2);
});

test("a history query makes the prior report unavailable to the new selection", async () => {
  const pending = deferred();
  const view = new HistoryView({ api: { report: () => pending.promise } });
  view.render = view.renderControls = () => {};
  view.report = { model: "alpha", text: "previous report" };
  view.model = "beta";
  const reading = view.load();
  assert.equal(view.report, null);
  pending.resolve({ model: "beta", text: "current report" });
  await reading;
  assert.equal(view.report.model, "beta");
});

test("a failed refresh cannot leave stale usage costs available", async () => {
  const view = new UsageView({ api: { usage: async () => { throw new Error("offline"); } } });
  view.render = () => {};
  view.table = { range: "today", rows: [{ cost: 10 }] };
  await view.load();
  assert.equal(view.table, null);
  assert.equal(view.error, "offline");
});
