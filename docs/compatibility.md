# Compatibility

<!-- Generated from config/capabilities/. Do not edit. -->

**No live provider is verified.** These rows describe mock registry permissions.
See [tested clients](client-compatibility.md) for measured results and runnable examples.

A combination without a row is unsupported. So is a request with any field or block type that ZipThink does not
recognize. `supported` allows the listed edits, `native_only` carries the original bytes unchanged, and
`unsupported` is rejected before dispatch.

A local runtime has no rows here. Its tested builds and model digests, with mock and real evidence apart, are in
[config/capabilities/local/](../config/capabilities/local/llama-server.yaml).

Regenerate from the repository root with `cargo run --locked -p zipthink-core --example compatibility`.

| Endpoint | Model | Features | Provider | Protocol | API version | Status | Edits | Reason | Evidence (mock) | Live |
|---|---|---|---|---|---|---|---|---|---|---|
| `/v1/chat/completions` | `mock-small-2026-01-01` | text | mock | openai_chat_completions | v1 | native_only | none | `mock_chat_text_native_only` | [mock-chat-text](../config/capabilities/fixtures/mock-chat-text.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | text | mock | anthropic_messages | 2023-06-01 | supported | input_edit | `mock_text_input_edit` | [mock-text](../config/capabilities/fixtures/mock-text.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | text, image | mock | anthropic_messages | 2023-06-01 | native_only | none | `mock_image_text_native_only` | [mock-image-text](../config/capabilities/fixtures/mock-image-text.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | text, tool_use, tool_result, signed, tools | mock | anthropic_messages | 2023-06-01 | native_only | none | `mock_signed_tool_loop_native_only` | [mock-signed-tool-loop](../config/capabilities/fixtures/mock-signed-tool-loop.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | text, tool_use, tool_result, tools | mock | anthropic_messages | 2023-06-01 | native_only | none | `mock_tool_loop_native_only` | [mock-tool-loop](../config/capabilities/fixtures/mock-tool-loop.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | text, signed | mock | anthropic_messages | 2023-06-01 | native_only | none | `mock_signed_native_only` | [mock-signed-text](../config/capabilities/fixtures/mock-signed-text.json) | unverified |
| `/v1/messages` | `mock-small-2026-01-01` | image | mock | anthropic_messages | 2023-06-01 | native_only | none | `mock_image_native_only` | [mock-image](../config/capabilities/fixtures/mock-image.json) | unverified |
| `/v1/responses` | `mock-small-2026-01-01` | text | mock | openai_responses | v1 | native_only | none | `mock_responses_text_native_only` | [mock-responses-text](../config/capabilities/fixtures/mock-responses-text.json) | unverified |

## Aliases

| Provider | Alias | Pinned model |
|---|---|---|
| mock | `mock-small` | `mock-small-2026-01-01` |
