# ZipThink

Type a prompt and watch it go through three visible steps:

1. A **cheap** model shortens your prompt.
2. A **smart** model answers the short prompt briefly.
3. The **cheap** model writes the answer out in full.

You see what each model received and returned, and you can stop a run at any
time. Prompts and answers stay in memory and are gone when you close the tab.
See [simple-run guide](docs/simple-run.md) for details, sign-in notes, limits,
and failure messages.

Only Linux x86_64 is built and tested. Nothing is published: a release is a
`dist/` directory that you build from this repository.

## Quickstart

Build the release archive and install it:

```sh
python3 scripts/release.py build          # needs Rust, Node 24, Python 3.12, podman
python3 scripts/release.py verify dist
mkdir unpacked && tar -xzf dist/zipthink-*-x86_64-unknown-linux-gnu.tar.gz -C unpacked
unpacked/zipthink-*/install.sh ~/.local/zipthink
export PATH="$HOME/.local/zipthink/current/bin:$PATH"
```

Initialize and start ZipThink:

```sh
zipthink init                 # writes ~/.config/zipthink/config.yaml
zipthink doctor --offline     # checks config and whether claude/codex are found
zipthink serve                # prints web app URL and a one-time sign-in link
```

1. Click the `open: http://127.0.0.1:8787/#code=...` link printed in the
   terminal.
2. Connect **Claude** (billed through Anthropic Console) or **Codex** (uses your
   ChatGPT plan). Connect both to mix models.
3. Type a prompt and press **Run** (or Ctrl/Cmd+Enter).

Because three calls are made, small prompts can cost more this way than asking
the smart model directly. No savings have been measured for this flow. Each CLI
also adds its own instructions to every request: in one measurement on
2026-12-29, `codex-cli 0.180.0` sent about 4,100 input tokens for a one-line
question, and Claude Code sent about 1,200 (one measurement, not a promise).
ZipThink's spending caps and policies do not cover these runs.

## Advanced

The local OpenAI-compatible gateway, API keys, policies, spending caps, traces,
comparison jobs, and playground are still available under **Advanced** in the
web app footer (or `/advanced`).

It ships in observe mode with a built-in mock provider, so it runs with no
account and no key.

```sh
export ZIPTHINK_API_KEY="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
zipthink serve
```

A proxied call, even to the mock, is priced with synthetic rates, and the shipped
spending caps of zero refuse it. To try one, stop `serve`, set both
`spending.project_limit_usd` and `policy.limits.max_spend_usd` to `"1.00"` in the
configuration, start it again, and from another shell with the same key:

```sh
curl -s http://127.0.0.1:8787/v1/responses \
  -H "authorization: Bearer $ZIPTHINK_API_KEY" -H 'content-type: application/json' \
  -d '{"model":"mock-small","max_output_tokens":64,"store":false,"input":"hello"}'
```

Stop `serve`, then `zipthink inspect TRACE_ID` shows the same run and cost as the
web app. The trace ID is in the server's `request` line and in the web app.

### Use the gateway with OpenAI

Export `OPENAI_API_KEY` where `serve` runs. In the configuration, list a priced
model such as `gpt-6-luna` under the `codex` connection, add `codex` to
`policy.privacy.allowed_connections`, set `selected: codex` and set both limits.
A request then also needs `"service_tier":"default"`. OpenAI bills these calls
to the key; a ChatGPT or Codex subscription does not cover them.

### Operating it

Deployment, TLS, upgrades, backups, prices, retention, incidents, removal and
what is not verified:
[release guide](docs/07-release/package-the-web-service-cli-and-sdk-with-release-evidence.md).
