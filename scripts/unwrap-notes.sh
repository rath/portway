#!/usr/bin/env bash
# Join CHANGELOG.md's wrapped lines back into one line per paragraph or item.
#
# GitHub renders every newline in a release body as a line break, so the
# changelog's 80-column wrapping would break the release notes mid-sentence.
# Reads Markdown on stdin and writes it to stdout. Headings, blank lines and
# fenced code are kept as they are; a list item starts a new line, nested or
# not, and every other line continues the item or paragraph above it.
set -euo pipefail

awk '
  function flush() {
    if (line != "") print line
    line = ""
  }
  /^ *```/ {
    flush()
    fence = !fence
    print
    next
  }
  fence { print; next }
  /^$/ || /^#/ { flush(); print; next }
  /^ *([-*+]|[0-9]+\.) / { flush(); line = $0; next }
  line != "" {
    sub(/^ +/, "")
    line = line " " $0
    next
  }
  { line = $0 }
  END { flush() }
'
