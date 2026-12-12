import assert from "node:assert/strict";
import { readFileSync, statSync } from "node:fs";
import { test } from "node:test";
import { STRINGS } from "../site/i18n.js";
import { SESSION } from "../site/session.js";

const origin = "https://portway.told.me";
const locales = { en: "/", ko: "/ko/", ja: "/ja/", "zh-Hans": "/zh/" };
const file = (path) => new URL(`../site${path.replace(/\/$/, "/index.html")}`, import.meta.url);

// The authored pages use quoted values and explicit closing tags. Track the
// enclosing elements so a hidden container also hides its controls and images.
function elements(path, source = file(path)) {
  const html = readFileSync(source, "utf8").replace(/<!--[\s\S]*?-->/g, "");
  const tags = [];
  const stack = [];
  for (const match of html.matchAll(/<(\/?)([\w-]+)((?:"[^"]*"|'[^']*'|[^"'<>])*)>/g)) {
    const [opening, closing, name, raw] = match;
    if (closing) {
      const element = stack.pop();
      assert.equal(element?.name, name, `${path} closing ${opening}`);
      element.text = html.slice(element.start, match.index).replace(/<[^>]*>/g, "")
        .replaceAll("&nbsp;", " ").replace(/\s+/g, " ").trim();
      continue;
    }
    const attrs = {};
    for (const [, key, value, single] of raw.matchAll(/([\w:-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'))?/g)) {
      attrs[key] = value ?? single ?? "";
    }
    const hidden = "hidden" in attrs || stack.at(-1)?.hidden === true;
    const tag = { name, attrs, hidden, start: match.index + opening.length, parents: [...stack] };
    tags.push(tag);
    if (!raw.endsWith("/") && !/^(area|base|br|col|embed|hr|img|input|link|meta|source|track|wbr)$/.test(name)) {
      stack.push(tag);
    }
  }
  assert.equal(stack.length, 0, `${path} unclosed elements`);
  return tags;
}

const { body, zstd, wire } = SESSION;
const total = series => series.reduce((a, b) => a + b, 0);
const totalLabel = sum => sum >= 2 ** 20 ? `${(sum / 2 ** 20).toFixed(1)} MiB` : `${Math.round(sum / 1024)} KiB`;

// The site omits the README's per-turn percentage and retains session savings.
const readme = readFileSync(new URL("../README.md", import.meta.url), "utf8");
const measured = readme.split("## Measured\n")[1].split("\n### ")[0]
  .split("\n").filter(line => /^\| \d+ [KM]iB \|/.test(line))
  .map(line => {
    const [, context, raw, compressed, delta, , saved] = line.split("|").map(cell => cell.trim());
    return [context, raw, compressed, delta, saved];
  });

test("local fonts, marks and artwork referenced by the stylesheet exist", () => {
  const stylesheet = file("/style.css");
  const css = readFileSync(stylesheet, "utf8");
  for (const [, ref] of css.matchAll(/url\("([^"]+)"\)/g)) {
    const asset = new URL(ref, stylesheet);
    if (asset.protocol !== "file:") continue;
    const info = statSync(asset);
    assert.ok(info.isFile() && info.size > 0, ref);
  }
});

test("benchmark covers 40 growing requests, starting with a zstd seed", () => {
  for (const series of [body, zstd, wire]) {
    assert.equal(series.length, 40);
    assert.ok(series.every(n => Number.isSafeInteger(n) && n > 0));
  }
  assert.equal(wire[0], zstd[0]);
  for (let i = 0; i < body.length; i++) {
    assert.ok(zstd[i] < body[i], `zstd at turn ${i + 1}`);
    if (i > 0) {
      assert.ok(body[i] > body[i - 1], `context at turn ${i + 1}`);
      assert.ok(wire[i] < zstd[i], `delta at turn ${i + 1}`);
    }
  }
});

for (const [lang, path] of Object.entries(locales)) {
  const tags = elements(path);
  const resolve = (ref) => new URL(ref, origin + path);
  function required(label, predicate) {
    const tag = tags.find(predicate);
    assert.ok(tag, `missing ${label}`);
    return tag;
  }

  test(`${lang} links, assets and accessible labels have valid targets`, () => {
    const ids = new Set();
    for (const { attrs } of tags) {
      if (!("id" in attrs)) continue;
      assert.ok(attrs.id && !/\s/.test(attrs.id) && !ids.has(attrs.id), `invalid or duplicate ID #${attrs.id}`);
      ids.add(attrs.id);
    }
    assert.equal(required("html", t => t.name === "html").attrs.lang, lang);
    assert.ok(STRINGS[lang]);
    for (const [locale, target] of Object.entries(locales)) {
      const link = required(locale, t => t.name === "a" && t.attrs.hreflang === locale);
      assert.equal(resolve(link.attrs.href).href, origin + target);
    }
    for (const { attrs } of tags) {
      for (const key of ["aria-labelledby", "aria-describedby", "aria-controls", "for"]) {
        if (key in attrs) {
          for (const id of attrs[key].trim().split(/\s+/)) assert.ok(ids.has(id), `${key} points to missing #${id}`);
        }
      }
      const refs = [attrs.href, attrs.src, attrs.poster];
      if (attrs.property === "og:image") refs.push(attrs.content);
      for (const ref of refs) {
        if (ref === undefined) continue;
        assert.ok(ref && ref !== "#", "empty link");
        const url = resolve(ref);
        if (url.origin !== origin) continue;
        const info = statSync(file(url.pathname));
        assert.ok(info.isFile() && info.size > 0, ref);
        if (url.hash) {
          const target = url.pathname === path ? tags : elements(url.pathname);
          assert.ok(target.some(t => t.attrs.id === decodeURIComponent(url.hash.slice(1))), ref);
        }
      }
    }
  });

  test(`${lang} hero compares measured uploads and links to the benchmark and setup`, () => {
    const hero = required("hero", t => t.name === "section" && t.attrs["aria-labelledby"] === "hero-title");
    const visible = t => t.parents.includes(hero) && !t.hidden;
    for (const key of ["body", "wire"]) {
      const value = required(`hero ${key}`, t => visible(t) && t.attrs["data-upload"] === key);
      assert.equal(value.text, totalLabel(total(SESSION[key])), key);
    }
    for (const href of ["#monitor", "#try"]) {
      required(`hero link to ${href}`, t => visible(t) && t.name === "a" && t.attrs.href === href);
    }
  });

  test(`${lang} social preview matches the localized page and benchmark`, () => {
    const suffix = lang === "en" ? "" : `-${lang.split("-")[0]}`;
    const name = `og-card${suffix}.html`;
    const card = elements(name, new URL(name, import.meta.url));
    assert.equal(card.find(t => t.name === "html")?.attrs.lang, lang);
    assert.equal(card.find(t => t.name === "h1")?.text, required("title", t => t.name === "h1").text);
    const values = [body, zstd, wire].map(series => totalLabel(total(series)));
    assert.deepEqual(card.filter(t => t.name === "dd").map(t => t.text), values);

    const meta = key => required(key, t => t.attrs.property === key).attrs.content;
    for (const value of values) assert.ok(meta("og:image:alt").includes(value), value);
    const image = resolve(meta("og:image"));
    assert.equal(image.href, `${origin}/og${suffix}.png`);
    const png = readFileSync(file(image.pathname));
    assert.equal(png.toString("ascii", 12, 16), "IHDR");
    assert.equal(png.readUInt32BE(16), Number(meta("og:image:width")));
    assert.equal(png.readUInt32BE(20), Number(meta("og:image:height")));
  });

  test(`${lang} static totals and final request match the benchmark`, () => {
    const headline = required("benchmark headline", t => t.attrs.id === "benchmark-title" && !t.hidden);
    const savings = 100 * (1 - total(wire) / total(body));
    assert.ok(headline.text.includes(`${savings.toFixed(1)}%`), headline.text);
    const chart = required("chart", t => "data-plot" in t.attrs && !t.hidden);
    const fallback = required("chart fallback", t => t.name === "noscript" && t.parents.includes(chart) && !t.hidden);
    const { format } = new Intl.NumberFormat(lang);
    const numbers = text => text.match(/\d+(?:,\d{3})*/g) ?? [];
    for (const [key, series] of Object.entries(SESSION)) {
      const sum = total(series);
      const counter = required(key, t => t.attrs["data-counter"] === key && !t.hidden);
      const expected = totalLabel(sum);
      assert.equal(counter.text, expected, key);
      assert.ok(chart.attrs["aria-label"]?.includes(expected), `missing ${key} total in chart label`);
      assert.ok(numbers(fallback.text).includes(format(sum)), `missing ${key} total in noscript`);
    }
    const range = required("turn input", t => t.attrs.id === "turn" && t.attrs.type === "range");
    assert.ok(range.hidden);
    assert.equal(range.attrs.max, String(body.length));
    assert.equal(range.attrs.value, range.attrs.max);
    const note = required("turn note", t => "data-turn-note" in t.attrs && !t.hidden);
    for (const value of [body.length, body.at(-1), wire.at(-1)]) {
      assert.ok(numbers(note.text).includes(format(value)), note.text);
    }
  });

  test(`${lang} 20-turn measurements match the README`, () => {
    assert.equal(measured.length, 4);
    const table = required("measurements", t => t.name === "table"
      && tags.some(child => child.parents.includes(t) && child.attrs.id === "measured-cap"));
    const rows = tags.filter(t => t.name === "tr" && t.parents.includes(table)
      && t.parents.some(parent => parent.name === "tbody"));
    const cells = tags.filter(t => t.name === "th" || t.name === "td");
    assert.deepEqual(rows.map(row => cells.filter(t => t.parents.includes(row)).map(t => t.text)), measured);
  });

  test(`${lang} installation, screenshots and localized movie work without scripts`, () => {
    const demo = required("demo link", t => "data-demo" in t.attrs && t.name === "a" && !t.hidden);
    const movie = resolve(demo.attrs.href);
    assert.equal(movie.origin, origin);
    assert.equal(movie.pathname, `/video/${lang.split("-")[0]}.mp4`);
    const player = required("on-demand video", t => t.name === "video");
    assert.equal(player.attrs.preload, "none");
    assert.ok("controls" in player.attrs && !("autoplay" in player.attrs));
    assert.ok(!tags.some(t => t.attrs.src?.includes(".mp4")), "video should load only on request");
    for (const screen of ["console", "tui"]) {
      const shot = required(screen, t => t.attrs["data-shot"] === screen);
      const link = required(`${screen} link`, t => t.parents.includes(shot) && "data-enlarge" in t.attrs);
      const img = required(`${screen} image`, t => t.parents.includes(link) && t.name === "img");
      assert.ok(link.name === "a" && !img.hidden && img.attrs.alt?.trim(), screen);
      assert.ok(Number(img.attrs.width) > 0 && Number(img.attrs.height) > 0, screen);
      assert.equal(resolve(link.attrs.href).origin, origin);
      assert.equal(resolve(link.attrs.href).pathname, `/screens/${screen}.webp`);
      assert.equal(resolve(img.attrs.src).href, resolve(link.attrs.href).href);
    }
    const installs = tags.filter(t => "data-install" in t.attrs);
    const commands = installs.map(block => {
      const code = required("command", t => t.parents.includes(block) && t.name === "code");
      assert.ok(!code.hidden && code.text);
      assert.ok(required("copy button", t => t.parents.includes(block) && "data-copy" in t.attrs).hidden);
      return code.text;
    });
    assert.ok(commands.includes("brew install rath/tap/portway"), "missing Homebrew install command");
    assert.ok(commands.includes("cargo install portway --locked --features tui,web"), "missing Cargo install command");
    for (const control of tags.filter(t => ["data-view", "data-replay", "data-screen"].some(key => key in t.attrs))) {
      assert.ok(control.hidden, `visible control without JavaScript: ${control.text}`);
    }
  });
}
