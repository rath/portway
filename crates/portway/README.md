# Portway

Portway is a local HTTP proxy that sits between a coding agent and the LLM API
it talks to. When the other end runs `portway receive`, Portway compresses each
new request against earlier ones, so a long agent session uploads what changed
instead of the whole conversation again. The model receives the full request
and counts the same tokens.

**Both ends must take part.** The agent-side Portway compresses only when its
destination advertises the Portway
[protocol](https://github.com/rath/portway/blob/main/docs/protocol.md). That
destination is `portway receive`, run on a host you control in front of your
own service or of a hosted provider API. Pointed straight at a provider that
runs neither, Portway forwards the request unchanged and uncompressed. See the
[measurements](https://github.com/rath/portway#measured) and the
[FAQ](https://github.com/rath/portway/blob/main/docs/faq.md) to judge whether
it fits your setup.

## Install

```sh
# CLI, daemon control, recording, and reports:
cargo install portway --locked

# The same, plus the terminal dashboard and the browser console:
cargo install portway --locked --features tui,web
```

Building needs Rust 1.97 or later and a C build toolchain, on macOS or Linux.
Prebuilt binaries with both dashboards are available from
[Homebrew](https://github.com/rath/homebrew-tap)
(`brew install rath/tap/portway`) and from each
[release](https://github.com/rath/portway/releases).

## Quick start

Save this as `portway.toml`, replacing the upstream with a service you can
already call directly:

```toml
# The destination service, including any required path prefix.
upstream = "https://api.example.com"

# Your client connects here.
host = "127.0.0.1"
port = 8787
```

Start the forwarder and check its listener:

```sh
portway --config ./portway.toml
curl --fail-with-body http://127.0.0.1:8787/__portway/health
```

Then set your client's API base URL to `http://127.0.0.1:8787` plus the path
it already uses, and keep its key and model name. Portway supplies no
credentials of its own.

| You want to… | Read |
| --- | --- |
| Put Claude Code or Codex behind Portway | [Claude Code and Codex](https://github.com/rath/portway/blob/main/docs/cli-setup.md) |
| Install, create a TOML file, and send a first request | [Getting started](https://github.com/rath/portway/blob/main/docs/getting-started.md) |
| Put a compression receiver in front of a service you run | [Receiver setup](https://github.com/rath/portway/blob/main/docs/getting-started.md#add-a-compression-receiver) |
| Register models, choose URLs, or adjust compression | [Configuration](https://github.com/rath/portway/blob/main/docs/configuration.md) |
| Run in the background, use the dashboards, or diagnose errors | [Operations](https://github.com/rath/portway/blob/main/docs/operations.md) |
| Understand what Portway stores and how to report a vulnerability | [Security](https://github.com/rath/portway/blob/main/SECURITY.md) |

## Embedding

This crate is the application. To build forwarding or receiving into your own
service, depend on [`portway-core`](https://crates.io/crates/portway-core),
which has no CLI, SQLite or terminal UI dependencies.

## License

[MIT](https://github.com/rath/portway/blob/main/LICENSE)
