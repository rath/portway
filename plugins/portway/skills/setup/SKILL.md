---
name: setup
description: Connect Codex, Claude Code, or Antigravity CLI (agy) to Portway, using an existing server or a new local forwarder. Use when the user wants Portway CLI setup or to change its server address.
---

Use Portway's deterministic setup command to configure the client. The plugin
contains no proxy, login credentials, MCP server, or startup hooks.

1. Establish the client (`codex`, `claude`, `agy`, `both`, or `all`) and
   whether the user wants an existing server or a local forwarder. Infer these
   from the request and current client where clear; ask only for missing
   choices. For an existing server, get its reachable **API listener** URL, not
   its web-console URL. Do not invent a remote server. A direct local forwarder
   records traffic; delta compression additionally needs a receiver on the
   remote hop.
2. Run `portway --version` and `portway setup --help`. These commands require
   Portway 0.2.5 or later. If the executable is missing, use the project's
   documented installation method (`brew install rath/tap/portway` where
   Homebrew is available). If it is older, update with `brew update` and
   `brew upgrade portway`, then verify again. Installing the plugin alone does
   not install or upgrade the binary. An older Cargo/manual binary may shadow
   Homebrew: compare with `"$(brew --prefix portway)/bin/portway" --version`
   and use that verified absolute executable throughout when needed. Without
   Homebrew, use the platform's archive from the project's GitHub Releases.
   Source builds are optional. For a user already developing in a Portway
   checkout, `cargo build --locked -p portway` produces `target/debug/portway`.
   If no suitable binary is available, stop before editing client files and
   report what installation step remains; do not improvise file edits instead.
3. Preview the selected operation:
   - Existing server: `portway setup --client <client> --url <listener-url>`.
   - Local: `portway setup --client <client> --local`. Use `--port <port>` and
     `--data-dir <directory>` only when this installation needs a separate
     listener or data directory. Do not replace an existing Portway config.
   Quote argument values for the host shell. `--url` excludes mount paths,
   query strings, fragments, and credentials. The command adds the client
   mount names itself. It honors `CODEX_HOME` and `CLAUDE_CONFIG_DIR`.
4. Explain the preview: which files and connection fields change, that
   Claude's user settings apply across projects, that Codex uses an opt-in
   profile, and that `agy` uses the `CLOUD_CODE_URL` environment variable
   (Portway does not edit shell startup files). Apply the same command with
   `--apply` when files need changes and the user's setup request authorizes
   them. Ask only if the preview exposes a scope conflict or a choice the user
   has not made. Existing files receive private backups; model preferences,
   unrelated settings, and login stores are preserved. On a parse,
   authentication-conflict, or filesystem error, report it and stop applying;
   do not overwrite the file or invent credentials to continue.
5. Run `portway doctor --client <client> --url <listener-url>`. For `agy`, run
   doctor with `CLOUD_CODE_URL` set (or explain the export command the user
   should save in their shell). For a newly prepared local forwarder that is
   not running, launch the exact `--config` and `--data-dir` command printed by
   setup, adding `--daemon`, then recheck. Check whether the port is already
   occupied first. Never stop or restart an existing process to make room;
   diagnose it or choose a separate port. For a remote server, report
   reachability failures without deploying to it.
6. Tell the user how to start their next session: `codex -p portway`, a new
   `claude` process, or `agy` with `CLOUD_CODE_URL` set to `<listener-url>/agy`.
   Existing sessions need not adopt the new connection. Use the CLI's existing
   ChatGPT/Claude/Google login; never read or copy credential files or replace
   them with an inference-service key. Have the user send a short message and
   confirm it appears in Portway's log/console. Doctor checks user settings,
   `CLOUD_CODE_URL`, and management endpoints, not vendor authentication,
   actual inference, or achieved compression.

Removing this plugin does not undo client settings. To disconnect Codex, omit
`-p portway`. For Claude, remove only `env.ANTHROPIC_BASE_URL` if it still
points at the Portway server being disconnected; preserve all other settings
and account for any shell/project override. For `agy`, unset `CLOUD_CODE_URL`
and remove it from the shell startup file. Use the backups for recovery,
without overwriting unrelated changes made since setup.
