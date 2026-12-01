# Antigravity CLI (agy)

Connect `agy` to Portway with `CLOUD_CODE_URL`. The CLI uses its existing
Google sign-in and supplies the model ID on each generation request.
Start with a working login and run `agy models` to check your account's
catalog.

## Connect to a local sender

For a single-hop setup, you can generate a local config with
`portway setup --client agy --local --apply`, or add the `agy` entry to the
sender's existing `[upstreams]` table in `portway.toml`. If you have a
receiver, use the [two-host configuration below](#send-every-agy-request-through-a-receiver).
The client commands are the same for both setups. If your CLI uses a
different Cloud Code origin, take the HTTPS origin from its log for a
successful direct connection.

```toml
[upstreams]
agy = "https://daily-cloudcode-pa.googleapis.com"
```

Start a new sender with `portway --config ./portway.toml`, or apply the edit
to your running sender. In a second terminal, list the models and start a
session through the mount. These commands work in bash, zsh and fish.

```sh
env CLOUD_CODE_URL=http://127.0.0.1:8787/agy agy models
env CLOUD_CODE_URL=http://127.0.0.1:8787/agy agy
```

The client base URL ends at `/agy`. The CLI appends its own paths, including
`/v1internal:fetchAvailableModels` and `/v1internal:streamGenerateContent`.
For subsequent sessions, set `export CLOUD_CODE_URL=http://127.0.0.1:8787/agy`
in your bash or zsh startup file, or
`set -gx CLOUD_CODE_URL http://127.0.0.1:8787/agy` in your fish
configuration. Open a new shell after saving the setting.

## Send every agy request through a receiver

Direct forwarding records traffic, but delta compression needs a receiver on
the remote hop. Point the sender's `agy` mount at the receiver to send
account, quota, catalog, generation and write requests through the same
connection path. Google then sees the receiver's egress address for every
Cloud Code request on the mount.

```text
agy ── CLOUD_CODE_URL ──▶ portway ── compressed ──▶ portway receive ──▶ daily-cloudcode-pa.googleapis.com
                           /agy                      /agy
```

**Receiver.** A receiver that already serves `/agy` can keep its current
binary and configuration. For a new receiver, the following `receive.toml`
assumes an authenticated HTTPS gateway on the same host.
Point the gateway at this listener and preserve the incoming path. For a
private VPN deployment, use the receiver's VPN listening address instead.
See the [receiver setup guide](getting-started.md#add-a-compression-receiver).

```toml
host = "127.0.0.1"
port = 8788

[upstreams]
agy = "https://daily-cloudcode-pa.googleapis.com"

[receiver.origin_compression]
mode = "auto"
```

Start a new instance with `portway receive --config ./receive.toml`.

**Local sender.** Set the `agy` entry in the sender's `portway.toml`. Replace
`https://gateway.example.com/agy` with your receiver's reachable mount.

```toml
[upstreams]
agy = "https://gateway.example.com/agy"
```

Apply the edit with `portway --reload` for a daemon, or restart a foreground
sender. Keep `CLOUD_CODE_URL` pointing at the local `/agy` mount.

## Verify the connection

Run `portway doctor` from a shell with `CLOUD_CODE_URL` set to check the
environment variable, the local listener and the `agy` mount:

```sh
portway doctor --client agy --url http://127.0.0.1:8787
```

Then read the sender's counters before and after fetching the model catalog:

```sh
curl --fail-with-body http://127.0.0.1:8787/__portway/stats
env CLOUD_CODE_URL=http://127.0.0.1:8787/agy agy models
curl --fail-with-body http://127.0.0.1:8787/__portway/stats
```

The catalog should print and `upstreams.agy.requests` should increase.
In a two-host setup, look for `fetchAvailableModels` and
`retrieveUserQuotaSummary` in the receiver's request log to confirm lookups
reached it.

Successful 2xx `agy` background calls without a model or usage (such as
`loadCodeAssist`, `fetchUserInfo`, `fetchAdminControls`,
`retrieveUserQuotaSummary`, `fetchAvailableModels`, `listExperiments`,
`writeTrajectoryAcls`, and `cascadeNuxes`) and client-aborted `INFO` logs on
those routes count toward totals and appear in the request log and SQLite
history, while both the TUI and web console hide them from their default event
list (press `b` in either dashboard, or search `is:background` / `is:catalog`
in the web console, to show them).
Send a real conversation turn to confirm generation requests and token counts
appear in the dashboard.

## Prices

Reference API pricing tables for Antigravity CLI model IDs (such as
`gemini-4-neon-high`) live in [Vendor prices](prices.md#google-antigravity).
Copy the entries you use into `[prices]` in `portway.toml`. Portway reads
Gemini's `usageMetadata` from `agy` responses, including cached prompt tokens
and thinking tokens.

## If it does not work

| Symptom | Cause |
| --- | --- |
| `portway doctor` reports `CLOUD_CODE_URL` unset or pointing elsewhere | Export `CLOUD_CODE_URL=http://127.0.0.1:8787/agy` (ending at `/agy`) in your shell and open a new terminal |
| Requests work but nothing appears in Portway | Confirm `CLOUD_CODE_URL` is exported in the shell launching `agy` |
| `502` with `upstream=agy` in the sender log | Check connectivity from the sender to the receiver (or Google in single-hop mode) and compare logs on both hosts |
| `404` from Portway listing mounted upstreams | `CLOUD_CODE_URL` is missing `/agy` or points at a different mount name |
| `429 RESOURCE_EXHAUSTED` or a short model list | Confirm the upstream uses the Cloud Code origin from a working direct `agy` log (such as `https://daily-cloudcode-pa.googleapis.com`) |
