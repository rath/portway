---
name: Portway landing pages
description: A visual comparison of original and compressed uploads for coding agents.
colors:
  wire: "#1535ed"
  active: "#081cbd"
  raw: "#353f5a"
  zstd: "#964312"
  ground: "#fff"
  ink: "#0b0d16"
  ink-dim: "#475168"
  panel: "#f3f6ff"
  panel-2: "#e7edff"
  rule: "#d6ddec"
  screens: "#0d142a"
typography:
  display:
    fontFamily: 'Manrope, "Helvetica Neue", Arial, sans-serif'
    fontSize: "clamp(3rem, 6.55vw, 6rem)"
    fontWeight: 800
    lineHeight: 1.035
    letterSpacing: "-.04em"
  headline:
    fontFamily: 'Manrope, "Helvetica Neue", Arial, sans-serif'
    fontSize: "clamp(2rem, 3.5vw, 3.55rem)"
    fontWeight: 800
    lineHeight: 1.12
    letterSpacing: "-.04em"
  title:
    fontFamily: 'Manrope, "Helvetica Neue", Arial, sans-serif'
    fontSize: "clamp(1.3rem, 1.6vw, 1.6rem)"
    fontWeight: 800
    lineHeight: 1.25
    letterSpacing: "-.04em"
  body:
    fontFamily: 'Manrope, "Helvetica Neue", Arial, sans-serif'
    fontSize: "1.0625rem"
    fontWeight: 500
    lineHeight: 1.65
  label:
    fontFamily: 'Manrope, "Helvetica Neue", Arial, sans-serif'
    fontSize: "clamp(1rem, 1.22vw, 1.2rem)"
    fontWeight: 750
    lineHeight: 1.2
    letterSpacing: "-.02em"
  code:
    fontFamily: 'ui-monospace, "SF Mono", Menlo, Consolas, monospace'
    fontSize: "14px"
    lineHeight: 1.55
rounded:
  action: ".65em"
  amount: ".4em"
  segment: "7px"
  control: "10px"
  monitor: "16px"
spacing:
  gutter: "clamp(20px, 5vw, 90px)"
  chapter: "clamp(64px, 7.5vw, 124px)"
  monitor: "clamp(20px, 2.2vw, 36px)"
components:
  button-primary:
    typography: "{typography.label}"
    backgroundColor: "{colors.wire}"
    textColor: "{colors.ground}"
    rounded: "{rounded.action}"
    padding: ".65em 1.4em"
  button-primary-hover:
    backgroundColor: "{colors.active}"
  button-demo:
    typography: "{typography.label}"
    backgroundColor: "{colors.ground}"
    textColor: "{colors.ink}"
    rounded: "{rounded.action}"
    padding: ".65em 1.4em"
  button-demo-hover:
    backgroundColor: "{colors.panel}"
  amount:
    backgroundColor: "{colors.ground}"
    textColor: "{colors.wire}"
    rounded: "{rounded.amount}"
    padding: ".12em .55em .18em"
  monitor:
    backgroundColor: "{colors.ground}"
    rounded: "{rounded.monitor}"
    padding: "{spacing.monitor}"
  views:
    backgroundColor: "{colors.panel}"
    rounded: "{rounded.control}"
    padding: "4px"
  view-selected:
    backgroundColor: "{colors.wire}"
    textColor: "{colors.ground}"
    rounded: "{rounded.segment}"
    padding: "5px 15px"
---

# Portway landing pages

## Overview

**Optical data flow**

Fine curves carry square packets through the Portway mark. The dense bundle narrows to a few lines. Two labeled totals tell readers exactly how much smaller the upload became.

The comparison works at rest. Readers can see the result before they touch the chart or play the demo.

- A two-line heading in black and cobalt
- A full-width illustration with live text for both totals
- A benchmark with labeled traces and tabular figures

## Colors

Cobalt links the upload claim, setup action and Portway measurements. Deep blue marks hover on filled actions. In the chart, slate traces the original request and dashed rust traces zstd alone.

White surrounds the illustration. Use near-black ink for headings and muted ink for explanations. Pale blue separates the benchmark and command blocks, with a deeper tint for hover and step numbers. Fine rules divide technical details. Navy frames the dashboard previews.

## Typography

Manrope sets Latin text. Use the display scale for the English heading on wide screens. Korean, Japanese and Simplified Chinese use local fonts for their scripts and more line height. Keep Korean words intact and use normal tracking for Japanese and Chinese headings.

Set commands, axis ticks and precise byte counts along the request path in monospace.

Use tabular figures for changing totals.

## Layout

Center the introduction above the full-width stream. Keep the mark at the convergence point, 56% across. At 680px and below, place both totals on one row above the curves and remove their leader lines.

Sections pair text with supporting material in a 4∶7 grid up to 1240px wide. Dashboard previews get a wider 4∶8 split. At 960px and below, stack the columns and turn the request path vertical. At 430px and below, give each chart series its own row.

## Elevation & Depth

The tilted blue mark casts a soft shadow over the stream. Only the benchmark panel and floating menus add shadows to the interface.

## Shapes

Keep packets square and curves fine. Round the corners of outlined amounts, buttons and panels. Use circles for numbered steps and leader endpoints.

## Components

- **Upload comparison.** Label the original on the left and Portway on the right. Keep the value and unit together. Packets travel once and stay still with reduced motion.
- **Actions.** Fill the setup link with cobalt. Outline the demo link and include its duration when space allows. Both use a visible offset focus ring.
- **Benchmark.** Show totals first. Use a filled segment for the selected view, a slider for individual turns and optional replay. Keep the slider available with reduced motion.
- **Navigation.** Ink links turn cobalt on hover. At 960px and below, the menu button opens a list below the header.

## Do's and Don'ts

- Do show both upload totals together, even at phone width.
- Do identify the 40 simulated turns alongside the comparison.
- Don't imply the smaller upload reduces the model's token count.
- Don't make readers wait for motion to finish to see the result.
