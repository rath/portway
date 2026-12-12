// The `u` screen: tokens and cost per model over a local-day window, read
// from the recorder's database and re-read every 5s while it is up.

import { displayModel, displayNotes } from "../modelnames.js";
import { $, fill, h } from "../dom.js";
import { dollars, humanCount, label, percent } from "../format.js";
import { openCosts } from "./dialogs.js";

export const REFRESH_MS = 5000;
const RANGES = ["today", "yesterday", "week", "month"];

export class UsageView {
  constructor(ctx) {
    this.ctx = ctx;
    this.root = $("#view-usage");
    this.range = "today";
    this.table = null;
    this.error = null;
    this.timer = 0;
    this.loading = null;
  }

  show() {
    this.load();
    clearInterval(this.timer);
    this.timer = setInterval(() => {
      if (!document.hidden && !this.ctx.state?.stopped && document.querySelector("#gate")?.hidden !== false) {
        this.load();
      }
    }, REFRESH_MS);
  }

  hide() {
    clearInterval(this.timer);
    this.timer = 0;
    // Invalidate a pending response even if we return to the same range.
    this.loading = null;
  }

  step(delta) {
    const at = RANGES.indexOf(this.range);
    this.range = RANGES[(at + delta + RANGES.length) % RANGES.length];
    this.load();
  }

  costs() {
    if (this.table?.rows?.length) openCosts(this.table);
  }

  async load() {
    if (this.loading?.range === this.range) return;
    const request = { range: this.range };
    this.loading = request;
    const switching = this.table?.range !== this.range;
    if (switching) {
      this.table = null;
      if (!this.error) this.render();
    }
    try {
      const table = await this.ctx.api.usage(request.range);
      if (this.loading !== request) return;
      this.table = table;
      this.error = null;
    } catch (err) {
      if (this.loading !== request) return;
      this.table = null;
      this.error = err.message;
      if (err.status === 401) {
        this.hide();
        this.ctx.expired?.();
      }
    } finally {
      if (this.loading === request) this.loading = null;
    }
    this.render();
  }

  ensureShell() {
    if (this.shell) return;
    this.rangeButtons = RANGES.map((key) =>
      h("button", {
        type: "button",
        dataset: { range: key },
        onclick: () => {
          this.range = key;
          this.load();
        },
        text: key,
      }));
    this.costsButton = h("button", {
      type: "button",
      class: "ghost",
      onclick: () => this.costs(),
      text: "Costs (p)",
    });
    const head = h("div", { class: "controls" },
      h("div", { class: "segmented", role: "group", "aria-label": "Window" }, this.rangeButtons),
      h("span", { class: "note", text: "←→ window" }),
      h("div", { class: "grow" }),
      this.costsButton);
    this.mainBody = h("div");
    this.notesPanel = h("section", { class: "panel", hidden: true });
    this.shell = [h("section", { class: "panel" }, head, this.mainBody), this.notesPanel];
    fill(this.root, this.shell);
  }

  render() {
    this.ensureShell();
    const table = this.table;
    const labels = new Map((table?.ranges ?? []).map((range) => [range.key, range.label]));
    for (const button of this.rangeButtons) {
      const key = button.dataset.range;
      button.setAttribute("aria-pressed", key === this.range ? "true" : "false");
      const labelText = labels.get(key);
      if (labelText && button.textContent !== labelText) button.textContent = labelText;
    }
    this.costsButton.disabled = !table?.rows?.length;
    if (this.error) {
      this.notesPanel.hidden = true;
      fill(this.mainBody, h("p", { class: "error-box", text: this.error }));
      return;
    }
    if (!table) {
      this.notesPanel.hidden = true;
      fill(this.mainBody, h("p", { class: "note", text: "reading…" }));
      return;
    }
    const names = ["model", "reqs", "prompt", "cached", "written", "hit", "output", "in$", "read$", "write$", "out$", "total$"];
    const roomy = new Set(["in$", "read$", "write$", "out$"]);
    const body = table.rows.length
      ? h("div", { class: "table-wrap models" }, h("table", { class: "data" },
        h("thead", {}, h("tr", {}, names.map((name) => h("th", { class: roomy.has(name) ? "roomy" : "", scope: "col", text: name })))),
        h("tbody", {}, table.rows.map((row) => usageRow(row, false)), usageRow(table.total, true))))
      : h("p", { class: "note", text: "no usage recorded in this window" });
    fill(this.mainBody, h("h2", { class: "window-title", text: table.title }), body);
    this.notesPanel.hidden = false;
    fill(this.notesPanel,
      h("h2", { class: "panel-head", text: "What these numbers are not" }),
      h("ul", { class: "notes" }, displayNotes(table).map((note) => h("li", { text: note }))),
      h("p", { class: "note", text: `re-read every ${REFRESH_MS / 1000}s while this view is open` }));
  }
}

function usageRow(row, total) {
  const unreported = !total && row.requests > 0 && row.unreported === row.requests;
  const hit = row.hit_rate;
  const part = (name) => (row.charge ? dollars(row.charge[name]) : "-");
  const cells = [
    [label(total ? row.model : displayModel(row.model), row.tier), total ? "good" : "model"],
    [String(row.requests)],
    [humanCount(row.prompt)],
    [unreported ? "-" : humanCount(row.cached), unreported ? "dim" : null],
    [row.write_unreported === row.requests && row.requests > 0 ? "-" : humanCount(row.cache_write ?? 0)],
    [percent(hit), hit == null ? "dim" : hit >= 0.5 ? "good" : "time"],
    [humanCount(row.completion)],
    [part("input"), null, "roomy"],
    [part("cache_read"), null, "roomy"],
    [part("cache_write"), null, "roomy"],
    [part("output"), null, "roomy"],
    [row.cost == null ? "unpriced" : dollars(row.cost), "good t-bold"],
  ];
  return h("tr", { class: total ? "total" : "" }, cells.map(([text, tone, extra], at) => h("td", {
    class: [tone ? tone.split(" ").map((name) => (name.startsWith("t-") ? name : `t-${name}`)).join(" ") : "", extra || ""].filter(Boolean).join(" "),
    title: at === 0 && !total ? row.model : undefined,
    text,
  })));
}
