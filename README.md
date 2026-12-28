# ZipThink

A local gateway between your tools and a model provider: it forwards OpenAI
requests, records what each run cost, and shows it in a web app and a
CLI. It ships in observe mode with a built-in mock provider, so it runs with no
account and no key.

Only Linux x86_64 is built and tested. Nothing is published: a release is a
`dist/` directory that you build from this repository.

## Install

```sh
python3 scripts/release.py build          # needs Rust, Node 24, Python 3.12, podman
python3 scripts/release.py verify dist
mkdir unpacked && tar -xzf dist/zipthink-*-x86_64-unknown-linux-gnu.tar.gz -C unpacked
unpacked/zipthink-*/install.sh ~/.local/zipthink
export PATH="$HOME/.local/zipthink/current/bin:$PATH"
```

## Quickstart

```sh
zipthink init                 # writes ~/.config/zipthink/config.yaml
zipthink doctor --offline     # says whether the mock is usable
export ZIPTHINK_API_KEY="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
zipthink serve                # prints the address and a sign-in code
```

Open `http://127.0.0.1:8787/setup`, enter the code, and run the built-in
build-failure example in the playground; it costs nothing.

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

## Use it with OpenAI

Export `OPENAI_API_KEY` where `serve` runs. In the configuration, list a priced
model such as `gpt-6-luna` under the `codex` connection, add `codex` to
`policy.privacy.allowed_connections`, set `selected: codex` and set both limits.
A request then also needs `"service_tier":"default"`. OpenAI bills these calls
to the key; a ChatGPT or Codex subscription does not cover them.

## Operating it

Deployment, TLS, upgrades, backups, prices, retention, incidents, removal and
what is not verified:
[release guide](docs/07-release/package-the-web-service-cli-and-sdk-with-release-evidence.md).
