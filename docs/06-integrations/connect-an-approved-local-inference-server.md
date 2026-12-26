# Connect an approved local inference server

`POST /v1/chat/completions` can be served by a `llama-server` on the same
machine. You install and start it with one model file; ZipThink never installs,
starts or downloads anything. It sends only to a loopback address, follows no
redirect, uses no proxy and never falls back to a remote connection.

## Set up

Start the runtime with an absolute model path, offline:

```sh
llama-server --offline -m /srv/models/approved.gguf -c 8192 --port 9931
```

Take `runtime_build` from `build_info` in `GET /props` and `model_digest` from
`sha256sum`:

```yaml
openai: laptop
connections:
  - alias: laptop
    provider: local
    base_url: http://127.0.0.1:9931   # an IP address and a port, not localhost
    auth: {kind: none}                # or bearer, for --api-key
    models: [approved]
    local:
      runtime_build: b1234-abcdef0
      model_file: /srv/models/approved.gguf
      model_digest: "sha256:..."
      context_limit: 8192             # tokens per slot
      streaming: false
      structured_output: false
policy:
  version: 1
  mode: observe
  privacy:
    allowed_connections: [laptop]
    local_only: true                  # nothing may reach a remote destination
```

`local_only` may be turned on by any policy layer and off by none. Live requests
call no helper model yet, so this says nothing about where helpers run.

## What a request may hold

Text messages and your own function tools, and `max_tokens` or
`max_completion_tokens` below `context_limit`. No images, audio or files, and no
`n` or other fields. `stream` and `response_format` need the matching flag.
`/v1/responses` is not served.

A call is not priced: it needs no spending limit and is charged zero. The trace
shows the connection, model digest, elapsed time (waiting included) and the
usage the runtime reported. A count it did not report stays absent.

## Readiness and evidence

Before each send the model file is compared with the digest and the runtime is
asked for its build, model path and context. The file is hashed when the gateway
starts and again only after it changes; a request that arrives while a large
model is being hashed waits, and may exceed its deadline.
`zipthink doctor --offline` checks the file only and reports the runtime
`unverified`.

Neither can show whether the running process loaded the file before it was
replaced, or whether it was started offline. To certify an installed runtime,
name a settings file like the one above and run:

```sh
ZIPTHINK_LOCAL_CHECK=/path/config.yaml cargo test --locked -p zipthink-server \
  --test local test_i08_3 -- --ignored --nocapture
```

Record its output in `config/capabilities/local/`. To disable a failing model,
remove its connection or digest. ZipThink ships no model weights.

## Failure response

Nothing is sent and the caller gets the reason (status 422):

```json
{"error": {"code": "unsupported",
  "fields": [{"field": "connection.local.model_digest",
              "reason": "model_digest_differs"}]}}
```
