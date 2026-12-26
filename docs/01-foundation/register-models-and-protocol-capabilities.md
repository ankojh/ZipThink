# Register models and protocol capabilities

A request may be edited only when a row certifies its exact combination of provider, pinned model, protocol,
endpoint, API version, block types and flags (`tools`, `stream`, `json_schema`, `signed` and so on). Rows are JSON in
[`config/capabilities/`](../../config/capabilities/); the result is published in [compatibility](../compatibility.md).
All evidence is mock. No live provider is verified.

## Behavior

`Registry::load` validates the supplied documents. `Registry::resolve(target, envelope)` pins the model alias, reads
the whole body and returns `supported`, `native_only` or `unsupported`, with the permitted edits, a reason and the
fixture ID. A mixed request needs its own row, and gets only the edits that every one of its block types also has alone.
Unknown fields, block types and hosted tools are unsupported. Rows with signed blocks cannot permit edits.

## Add or withdraw a row

Add the row, and a fixture `config/capabilities/fixtures/<fixture_id>.json` whose request has exactly that combination.
Then run `cargo run --locked -p zipthink-core --example compatibility`. To withdraw edits but keep native carriage,
set `"disabled": true`. To withdraw the route, set `"native": false` with no `allow`, or delete the row.

## Example

For provider `mock`, endpoint `/v1/messages` and API version `2023-06-01`, a text request to `mock-small` gives:

```json
{"mode": "supported", "allowed_ops": ["input_edit"], "reason": "mock_text_input_edit",
 "fixture_id": "mock-text", "model": "mock-small-2026-01-01", "blocking": null}
```

## Failure response

Adding `"stream": true` to that request has no row, so it is rejected before dispatch:

```json
{"mode": "unsupported", "allowed_ops": [], "reason": "no_certified_route", "fixture_id": null,
 "model": "mock-small-2026-01-01", "blocking": {"provider": "mock", "model": "mock-small-2026-01-01",
 "protocol": "anthropic_messages", "endpoint": "/v1/messages", "api_version": "2023-06-01",
 "features": ["text", "stream"]}}
```

A registry with a contradiction or a row without matching evidence does not load, for example
`capability registry rejected: mock-messages-image: missing_fixture`, and the published document is left unchanged.
