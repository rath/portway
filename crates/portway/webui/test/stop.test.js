import test from "node:test";
import assert from "node:assert/strict";
import { openStop } from "../static/js/views/dialogs.js";

// Exercise the real confirmation handler without sending a stop request.
class Element extends EventTarget {
  setAttribute() {}
  append() {}
  replaceChildren() {}
  focus() {}
  showModal() { this.open = true; }
  close() { this.open = false; }
  click() { this.dispatchEvent(new Event("click")); }
}

test("Stop requires a distinct second q and consumes the key that closes the dialog", (t) => {
  const dialog = new Element();
  const original = { document: globalThis.document, Node: globalThis.Node };
  globalThis.Node = Element;
  globalThis.document = {
    querySelector: () => dialog,
    createElement: () => new Element(),
    createTextNode: (text) => text,
  };
  t.after(() => Object.assign(globalThis, original));
  let stops = 0;
  const press = (key, repeat = false) => {
    const event = new Event("keydown", { cancelable: true, bubbles: true });
    dialog.onkeydown(Object.assign(event, { key, repeat }));
    assert.ok(event.defaultPrevented);
    assert.ok(event.cancelBubble, "closing the dialog must not trigger a dashboard shortcut");
  };
  for (const mode of ["live", "attached"]) {
    const ctx = {
      state: { header: { mode }, flights: { available: true, total: 0 } },
      stop: () => stops++,
    };
    stops = 0;
    openStop(ctx);
    press("q", true);
    assert.equal(stops, 0);
    assert.equal(dialog.open, true);
    press("r");
    assert.equal(dialog.open, false);
    assert.equal(stops, 0);
    openStop(ctx);
    press("q");
    assert.equal(stops, 1);
    assert.equal(dialog.open, false);
    ctx.state.stopped = true;
    openStop(ctx);
    assert.equal(dialog.open, false);
  }
});
