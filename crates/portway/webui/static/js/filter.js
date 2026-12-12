// The event filter: the TUI's all / trouble / model cycle, and a search
// query on top of it.
//
//   words          every word must appear in the line (case-insensitive)
//   -word          and this one must not
//   "a phrase"     an exact run of words; key:"a value" quotes one too
//   status:5xx     a class; status:404, status:>=400, status:<300
//   model:alpha    the model the turn named (substring)
//   upstream:codex the upstream the turn went to (substring)
//   route:chat     method + path (substring)
//   level:warning  log level, WARNING and up with level:>=warning
//   is:cut is:trouble is:log is:request is:fresh is:reused is:coded
//   is:catalog     non-turn background requests (model catalogs, client startup,
//                  quota, analytics, plugin checks), hidden on 2xx completion
//                  unless toggled on (board::background_lookup)
//   is:background  all background requests and background client_disconnect logs
//                  (board::is_quiet / board::background_disconnect_log)
//   ttfb:>2s  gap:>20s  size:>1MB  down:>10KB  tok:>50K  decode:>100   compare a number

import { displayModel, aliasRevision } from "./modelnames.js";
import { lineText, requestLine, logLine, ALL_COLUMNS } from "./eventline.js";

const EVERY_COLUMN = new Set(ALL_COLUMNS);
const LEVELS = { INFO: 0, WARNING: 1, ERROR: 2 };

/** `2s`, `150ms`, `1m` → seconds. */
function seconds(text) {
  const match = /^(\d+(?:\.\d+)?)(ms|s|m)?$/i.exec(text);
  if (!match) return null;
  const value = Number(match[1]);
  switch ((match[2] || "s").toLowerCase()) {
    case "ms": return value / 1000;
    case "m": return value * 60;
    default: return value;
  }
}

/** `1MB`, `10KB`, `512` → bytes (1024 steps, like the sizes printed). */
function bytes(text) {
  const match = /^(\d+(?:\.\d+)?)(b|kb|k|mb|m|gb|g)?$/i.exec(text);
  if (!match) return null;
  const scale = { b: 1, k: 1024, kb: 1024, m: 1048576, mb: 1048576, g: 1073741824, gb: 1073741824 };
  return Number(match[1]) * scale[(match[2] || "b").toLowerCase()];
}

/** `50K`, `1.2M`, `900` → a count (1000 steps, like the counts printed). */
function count(text) {
  const match = /^(\d+(?:\.\d+)?)(k|m)?$/i.exec(text);
  if (!match) return null;
  return Number(match[1]) * { "": 1, k: 1e3, m: 1e6 }[(match[2] || "").toLowerCase()];
}

/** `>=2s` → [">=", "2s"]; the caller chooses the operator for a bare value. */
function comparison(text, implicit = "=") {
  const match = /^(>=|<=|>|<|=)?(.*)$/.exec(text);
  return [match[1] || implicit, match[2]];
}

function compare(op, left, right) {
  switch (op) {
    case ">": return left > right;
    case ">=": return left >= right;
    case "<": return left < right;
    case "<=": return left <= right;
    default: return left === right;
  }
}

/** Split a query into terms, keeping quoted phrases whole. */
export function tokenize(query) {
  const terms = [];
  // An optional `key:` prefix may be followed by a quoted value.
  const pattern = /(-?)([a-z]+:)?(?:"([^"]*)"|(\S+))/gi;
  let match;
  while ((match = pattern.exec(query)) !== null) {
    const negated = match[1] === "-";
    const key = match[2] || "";
    const value = match[3] !== undefined ? match[3] : match[4];
    if (value === undefined || (value === "" && !key)) continue;
    terms.push({ negated, text: key + value, phrase: match[3] !== undefined && !key });
  }
  return terms;
}

/** One term → a predicate over an event, or an error string. */
function term({ text, phrase }) {
  const colon = phrase ? -1 : text.indexOf(":");
  if (colon > 0) {
    const key = text.slice(0, colon).toLowerCase();
    const raw = text.slice(colon + 1);
    const request = (test) => (event) => event.kind === "request" && test(event);
    switch (key) {
      case "status": {
        const [op, value] = comparison(raw);
        const cls = /^([1-5])xx$/i.exec(value);
        if (cls && op === "=") {
          const low = Number(cls[1]) * 100;
          return request((event) => event.status >= low && event.status < low + 100);
        }
        if (!/^\d+$/.test(value)) return `status: wants 5xx, 404 or >=400, not "${raw}"`;
        const code = Number(value);
        return request((event) => compare(op, event.status, code));
      }
      case "model": {
        const needle = raw.toLowerCase();
        return request((event) => [event.model, displayModel(event.model)].some((name) => name.toLowerCase().includes(needle)));
      }
      case "upstream": {
        const needle = raw.toLowerCase();
        return request((event) => [event.upstream, displayModel(event.upstream)].some((name) => name.toLowerCase().includes(needle)));
      }
      case "route": {
        const needle = raw.toLowerCase();
        return request((event) => `${event.method} ${event.path}`.toLowerCase().includes(needle));
      }
      case "level": {
        const [op, value] = comparison(raw);
        const level = LEVELS[value.toUpperCase()];
        if (level === undefined) return `level: wants info, warning or error, not "${raw}"`;
        return (event) => event.kind === "log" && compare(op, LEVELS[event.level], level);
      }
      case "is":
        switch (raw.toLowerCase()) {
          case "cut": return request((event) => !event.complete);
          case "trouble": return (event) => event.trouble;
          case "log": return (event) => event.kind === "log";
          case "request": return (event) => event.kind === "request";
          case "fresh": return request((event) => event.handshake != null);
          case "reused": return request((event) => event.reused);
          case "coded": return request((event) => event.coding != null);
          case "catalog": return request((event) => event.catalog === true);
          case "background": return (event) => (event.kind === "request" && event.catalog === true) || quiet(event);
          default: return `is: wants cut, trouble, log, request, fresh, reused, coded, catalog or background, not "${raw}"`;
        }
      case "ttfb": {
        const [op, value] = comparison(raw, ">=");
        const limit = seconds(value);
        if (limit === null) return `ttfb: wants a time like >2s or <300ms, not "${raw}"`;
        return request((event) => compare(op, event.ttfb, limit));
      }
      case "gap": {
        const [op, value] = comparison(raw, ">=");
        const limit = seconds(value);
        if (limit === null) return `gap: wants a time like >20s or <1s, not "${raw}"`;
        return request((event) => event.max_gap != null &&
          compare(op, event.max_gap, limit));
      }
      case "size": {
        const [op, value] = comparison(raw, ">=");
        const limit = bytes(value);
        if (limit === null) return `size: wants a size like >1MB, not "${raw}"`;
        return request((event) => compare(op, event.body_len, limit));
      }
      case "down": {
        const [op, value] = comparison(raw, ">=");
        const limit = bytes(value);
        if (limit === null) return `down: wants a size like >10KB, not "${raw}"`;
        return request((event) => compare(op, event.received, limit));
      }
      case "tok": {
        const [op, value] = comparison(raw, ">=");
        const limit = count(value);
        if (limit === null) return `tok: wants a count like >50K, not "${raw}"`;
        return request((event) => event.usage != null &&
          compare(op, event.usage.prompt + event.usage.completion, limit));
      }
      case "decode": {
        const [op, value] = comparison(raw, ">=");
        const limit = count(value);
        if (limit === null) return `decode: wants a rate like >100 or <50, not "${raw}"`;
        return request((event) => event.decode != null && compare(op, event.decode.rate, limit));
      }
      default:
        break;
    }
  }
  const needle = text.toLowerCase();
  return (event) => searchText(event).includes(needle);
}

const TEXT = new WeakMap();

/** The line as printed with every column, plus the full path: what words match. */
export function searchText(event) {
  const cached = TEXT.get(event);
  let text = cached?.text;
  if (cached?.revision !== aliasRevision()) {
    const line = event.kind === "request" ? requestLine(event, EVERY_COLUMN) : logLine(event);
    text = `${lineText(line)} ${event.kind === "request" ? `${event.model} ${event.upstream} ${event.path}` : ""}`.toLowerCase();
    TEXT.set(event, { text, revision: aliasRevision() });
  }
  return text;
}

/** A quiet background request (2xx complete) or background client_disconnect log: counted, hidden by default. */
const quiet = (event) => {
  if (typeof event.quiet === "boolean") return event.quiet;
  return event.kind === "request" && event.catalog === true && event.status >= 200 && event.status < 300 && event.complete;
};

/**
 * A query compiled once: `{ test, errors }`. An empty query accepts every
 * non-quiet line, leaving out successful background requests and background
 * client_disconnect logs unless `showBackground` is on or the query asks for
 * `is:catalog` / `is:background`; a malformed term is reported and left out.
 */
export function compile(query, { showBackground = false } = {}) {
  const errors = [];
  const tests = [];
  let catalog = false;
  let background = showBackground;
  for (const parsed of tokenize(query || "")) {
    const predicate = term(parsed);
    if (typeof predicate === "string") {
      errors.push(predicate);
      continue;
    }
    if (!parsed.negated) {
      const token = parsed.text.toLowerCase();
      if (token === "is:catalog") catalog = true;
      if (token === "is:background") background = true;
    }
    tests.push(parsed.negated ? (event) => !predicate(event) : predicate);
  }
  const allowed = (event) => background
    || !quiet(event)
    || (catalog && event.kind === "request" && event.catalog === true);
  return {
    test: (event) => allowed(event) && tests.every((predicate) => predicate(event)),
    errors,
    empty: tests.length === 0,
  };
}

// Every nonempty string, including "all" and "trouble", can be a route ID.
export const ALL = Symbol("all");
export const TROUBLE = Symbol("trouble");

export function modeLabel(mode) {
  if (mode === ALL) return "all";
  if (mode === TROUBLE) return "trouble";
  const label = displayModel(mode);
  return label === "all" || label === "trouble" ? `upstream ${label}` : label;
}

export function modeAccepts(mode, event) {
  if (mode === ALL) return true;
  if (mode === TROUBLE) return event.trouble;
  return event.kind === "request" && event.upstream === mode;
}

/**
 * The upstreams worth a row and a filter: those that have carried a request or
 * have one in flight. A route nothing has used yet only lengthens the table;
 * the terminal's upstream table leaves it out for the same reason
 * (tui::State::recent_models).
 */
export function inUse(models) {
  return models.filter((model) => model.requests > 0 || model.in_flight > 0);
}

/** `all -> trouble` and then once through the upstreams (tui::State::cycle_filter). */
export function nextMode(mode, models) {
  if (mode === ALL) return TROUBLE;
  if (mode === TROUBLE) return models[0] ?? ALL;
  const at = models.indexOf(mode);
  return at >= 0 && at + 1 < models.length ? models[at + 1] : ALL;
}
