# ZipThink

ZipThink shows how your prompt becomes an answer in three steps.

1. The **cheap** model shortens your prompt.
2. The **smart** model writes a short answer.
3. The **cheap** model writes the full response using your original prompt
   and the short answer.

## Quickstart

On Linux x86_64, use Rust 1.100.1, Node 24.22.1 and npm 11.19.1. Run these
commands from the repository root.

```sh
(cd packages/client && npm ci && npm run build)
(cd apps/web && npm ci && npm run build)
cargo run --locked -p zipthink-cli -- init
cargo run --locked -p zipthink-cli -- serve
```

Open the one-time link after `open:` in the terminal. Connect **Claude**
(billed through Anthropic Console) or **Codex** (uses your ChatGPT plan).
If the CLI is missing, follow the install instructions on the page.
Type a prompt and press **Run** or Ctrl/Cmd+Enter.

Three calls can cost more for a small prompt than asking the smart model
directly. ZipThink's gateway spending caps and routing policies do not apply.
See the [simple-run guide](docs/simple-run.md) for sign-in, costs and limits.

## Install a release

Build a local release from the current commit. This also needs Python 3.12
and Bash, plus Podman for the container image.

```sh
python3 scripts/release.py build
python3 scripts/release.py verify dist
mkdir unpacked && tar -xzf dist/zipthink-*-x86_64-unknown-linux-gnu.tar.gz -C unpacked
unpacked/zipthink-*/install.sh ~/.local/zipthink
export PATH="$HOME/.local/zipthink/current/bin:$PATH"
zipthink init
zipthink doctor --offline
zipthink serve
```

## Advanced

Open **Advanced** in the footer for the playground, traces and gateway settings.
The OpenAI-compatible gateway defaults to a mock provider with synthetic prices.
To try it, stop the server and set `spending.project_limit_usd` and
`policy.limits.max_spend_usd` to `"1.00"` in `~/.config/zipthink/config.yaml`.
Both default to zero.

Use the installed CLI or substitute `target/debug/zipthink` from the quickstart.

```sh
export ZIPTHINK_API_KEY="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
zipthink serve
```

In a second shell with the same `ZIPTHINK_API_KEY`, try a mock request.

```sh
curl -s http://127.0.0.1:8787/v1/responses \
  -H "authorization: Bearer $ZIPTHINK_API_KEY" -H 'content-type: application/json' \
  -d '{"model":"mock-small","max_output_tokens":64,"store":false,"input":"hello"}'
```

Stop the server and run `zipthink inspect TRACE_ID` with the trace ID from
the server's `request` line.

### Use the gateway with OpenAI

Export `OPENAI_API_KEY` where `serve` runs. In the configuration, list a priced
model such as `gpt-6-luna` under the `codex` connection, add `codex` to
`policy.privacy.allowed_connections`, set `selected: codex` and set both limits.
A request then also needs `"service_tier":"default"`. OpenAI bills these calls to
the API key separately from your ChatGPT plan.

See the [release guide](docs/07-release/package-the-web-service-cli-and-sdk-with-release-evidence.md)
for deployment, upgrades, backups and removal.
