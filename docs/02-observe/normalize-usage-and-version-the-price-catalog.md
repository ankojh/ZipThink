# Usage and prices

`zipthink-accounting` turns a provider's `usage` object into a charge. It does no I/O.

- **Usage.** `Measurement::{anthropic_messages, openai_chat, openai_responses}` keep the provider's numbers and give nonoverlapping counts. OpenAI input includes cache reads and writes, so they are subtracted once. Reasoning is part of output. Later stream reports replace totals (`update`, `Attempts`); mark `message_start` with `interim()`.
- **Rates.** A `RateSheet` is one version from `config/prices/`. `synthetic.json` is artificial. `anthropic-2026-12-24.json` holds first-party Claude API rates read that day from the official pricing page, effective from that day. Rows are matched by connection, model, currency, tier, location, date and total input. Overlapping rows are rejected.
- **Money.** Rates are decimals per million tokens (tools: per thousand uses). Items are exact in 10^-15 USD; each charge or bound rounds up once, to a nanodollar. Store the whole `UsageV1`: it carries its rates, so later sheets do not change it. Provider invoices are attached with `reconcile`, never written over it.
- **Reservation.** `upper_bound` prices all input at the dearest input or cache rate in any reachable bracket. The input limit must include tool overhead and tool results.

## Example

With the synthetic `mock-small` rates (2, 1, 3, 5 USD per million), `{"input_tokens":100,"cache_read_input_tokens":40,"cache_creation_input_tokens":20,"output_tokens":10}` costs `Measured(Usd(350000))`: 350 microdollars.

## Failures

`total` is `Unknown`, never zero, and `gaps` says why: unrecognized or contradictory counters, a counter not reported, or no row or rate. `known_amount` keeps the priced part as a lower bound. `upper_bound` returns `Unbounded` (withdrawn sheet, missing row or rate, paid tool without a use limit); a capped call must then be denied. Withdraw a bad revision with `"disabled": true`.

## Not covered

Unknown on purpose: code execution time, cache rates and web search under batch, cache rates in fast mode, US location for batch and fast, fast mode for Claude Opus 5.6 (not offered on the Claude API), priority tier, audio tokens, compaction and advisor iterations. OpenAI has no rates, and its mapping is not checked against live responses.
