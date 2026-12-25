# Tested clients

Mock results for LoopbackClient / hyper 1.13.1 on 2026-12-25 UTC. Local runtime and live providers are unverified.

Only the linked single-request examples are certified. Other combinations are unsupported. Observe mode preserves the original request. No edits are certified.

| Provider | Endpoint | API | Model revision | Features | Delivery | Adapter¹ | Mock evidence |
|---|---|---|---|---|---|---|---|
| mock | `/v1/messages` | 2023-06-01 | mock-small-2026-01-01 | text | whole JSON | `676b305d3fb6` | [mock-text](../config/capabilities/fixtures/mock-text.json) · [native_only](../examples/clients/evidence.json) |
| mock | `/v1/messages` | 2023-06-01 | mock-small-2026-01-01 | text, tool_use, tool_result, tools | whole JSON | `676b305d3fb6` | [mock-tool-loop](../config/capabilities/fixtures/mock-tool-loop.json) · [native_only](../examples/clients/evidence.json) |
| mock | `/v1/chat/completions` | v1 | mock-small-2026-01-01 | text | whole JSON | `0c2a90ffe7a3` | [mock-chat-text](../config/capabilities/fixtures/mock-chat-text.json) · [native_only](../examples/clients/evidence.json) |
| mock | `/v1/responses` | v1 | mock-small-2026-01-01 | text | whole JSON | `993e3ded3532` | [mock-responses-text](../config/capabilities/fixtures/mock-responses-text.json) · [native_only](../examples/clients/evidence.json) |

¹ Adapter SHA-256 prefix. The [report](../examples/clients/evidence.json) includes full client, fixture, adapter, dependency and test digests.

Run all linked client examples through the [paired test](../crates/server/tests/compat.rs) from the repository root.

```sh
cargo test --locked --workspace test_i07_3
```
