# Research notes for implementation

These sources inform engineering choices. They do not establish a saving, a working integration or the suitability of a specific model. Recheck the selected API version, client, model snapshot, rate and account terms before a live test. Store the date and tested combination with the result.

## Claude first

| Evidence | Design consequence | Tickets |
|---|---|---|
| The [Claude API overview](https://platform.claude.com/docs/en/api/overview) distinguishes credential types and headers. The [Messages reference](https://platform.claude.com/docs/en/api/messages/create) defines the native request. | Read a named environment variable on the Rust server. Require a configured credential type and endpoint. A successful offline check proves presence only. Preserve version, blocks and native fields. | A06, B02, B04 |
| [Claude streaming](https://platform.claude.com/docs/en/build-with-claude/streaming) uses message and block events. Usage in message deltas is cumulative. | Forward immediate stream bytes through a bounded path. Observe a copy. A late failure must remain visible. Do not sum successive cumulative deltas. | B05, C02 |
| [Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) describes the prefix and separate read and write counters. [Pricing](https://platform.claude.com/docs/en/about-claude/pricing) includes model and context-dependent rules. | Avoid rewriting stable prefixes. Compare total spend after possible cache changes. Pin a dated rate table with context bands, location and lifetime. Do not hard-code one price for a model family. | C02, G01, G02 |
| [Token counting](https://platform.claude.com/docs/en/build-with-claude/token-counting) provides an estimate. A count request also sends client content outside the app. | Keep preview and observe estimates local. A strict budget needs an enforceable upper bound. A point estimate does not suffice. | C03, G01, G04 |
| [Structured outputs](https://platform.claude.com/docs/en/build-with-claude/structured-outputs) require attention to early termination. | Check refusal and output limits before parsing. Validate content, evidence and action status separately from schema validity. | F01–F06 |

## Additional protocols

- [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) supports stream usage options. Test both the usage-only chunk and a lost terminal chunk. Keep separate choice and tool indices in I01.
- [Responses streaming](https://developers.openai.com/api/docs/guides/streaming-responses) distinguishes a completed text part from a completed response. [Conversation state](https://developers.openai.com/api/docs/guides/conversation-state) explains continuation through a prior response ID. In I02, retain native item order, isolate account ownership and require a terminal success event.
- [OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching) describes counters inside total input. [Reasoning models](https://developers.openai.com/api/docs/guides/reasoning) describe reasoning usage. C02 must map each provider's usage independently. Never assume a detail counter adds to a total.
- Compatibility is a property of a tested combination. A familiar path or model alias alone cannot certify it. A04 and I07 must bind every claim to evidence and downgrade an unverified change.

## Rust service and web app

| Choice | Reason and test |
|---|---|
| Axum and Tokio | Use [Axum streaming bodies](https://docs.rs/axum/latest/axum/body/struct.Body.html) for original upstream bytes. Use [Axum SSE](https://docs.rs/axum/latest/axum/response/sse/struct.Sse.html) for the app's own job events. Follow [Tokio shutdown guidance](https://tokio.rs/tokio/topics/shutdown) to cancel tasks and wait for cleanup. Test split events, stalled readers and shutdown after dispatch in B03, B05 and J02. |
| Explicit HTTP transport | The [reqwest builder](https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html) documents redirect and retry behavior. Disable implicit retries and redirects. Verify the selected version with a dispatch counter and second mock origin in B02. |
| Single-host SQLite | The [SQLite WAL guide](https://sqlite.org/wal.html) describes the single writer, shared memory and WAL reset fix in 3.51.3 and specific backports. C01 and J02 must check the linked build, serialize writes, monitor checkpoints and test restore with a consistent snapshot. |
| Separate authority from model data | [OWASP on indirect prompt injection](https://genai.owasp.org/llmrisk/llm01-prompt-injection/) describes instructions in external content. E01 and E06 retain trust labels. Actual authorization stays in Rust. A summary cannot grant an action. |
| Same-origin browser controls | The [OWASP CSRF guide](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html) describes token and origin checks. Use both for browser writes in B01 and J01. Test stale sessions and an unauthorized origin. |
| Accessible review | Use [WCAG 2.2](https://www.w3.org/TR/WCAG22/) as the target for keyboard access, focus, contrast and reflow. H01–H07 need manual checks plus automated tests. Display text descriptions of changes and alternatives to charts. |

## What to test from the literature

| Source | Transferable question | Limit and planned experiment |
|---|---|---|
| [Microsoft LLMLingua](https://github.com/microsoft/LLMLingua) | Does finer token selection improve on local cleanup or extractive spans? | Compression ratio alone cannot certify constraints. R01 compares fully serialized requests, task success and exact spans. |
| [HAWKEYE](https://arxiv.org/abs/2504.00424) | Can a small model turn compact guidance into an accurate response? | The paper studies a trained collaboration method. ZipThink will test explicit decision fields without hidden reasoning or a training assumption. Compare templates against expansion in F04–F06. |
| [CAVEWOMAN](https://aclanthology.org/2026.emnlp-main.1235/) | Do input and output compression affect task success and agreement differently? | D04–D06 separate each arm and judge factual support as well as agreement. The direct answer can itself be wrong. |
| [Beyond Token Savings](https://arxiv.org/abs/2609.32961) | Which history, timing and degree of compression affect task completion? | Keep the same task environment. Test corrections, context recovery, retries and total latency in E04, E07 and R03. |
| [Lost Between Agents](https://arxiv.org/abs/2612.21020) | At what transfer does a requirement change? | I06 measures every hop against the original obligations and compares structured and prose transfers at equal depth. |

For uncertainty estimates, the [SciPy bootstrap reference](https://docs.scipy.org/doc/scipy/reference/generated/scipy.stats.bootstrap.html) illustrates paired resampling with shared indices. D06 should verify its implementation against a small independent reference. The task family is the sampling unit when repeated cases are correlated. The numerical thresholds in the [release guide](RELEASES.md) are product proposals. No paper establishes them for ZipThink.
