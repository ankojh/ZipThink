# Usage and prices

`zipthink-accounting` turns a provider's `usage` object into a charge. It does no I/O.

- **Usage.** `Measurement::{openai_chat, openai_responses}` keep the provider's numbers and give nonoverlapping counts. Input includes cache reads and writes, so they are subtracted once. Reasoning is part of output. Later stream reports replace totals (`update`, `Attempts`); mark one that is not final with `interim()`.
- **Rates.** A `RateSheet` is one version from `config/prices/`. `synthetic.json` is artificial. `openai-2026-12-25.json` holds OpenAI API rates read that day from the official pricing page, effective from that day. Rows are matched by connection, model, currency, tier, location, date and total input. Overlapping rows are rejected.
- **Money.** Rates are decimals per million tokens (tools: per thousand uses). Items are exact in 10^-15 USD; each charge or bound rounds up once, to a nanodollar. Store the whole `UsageV1`: it carries its rates, so later sheets do not change it. Provider invoices are attached with `reconcile`, never written over it.
- **Reservation.** `upper_bound` prices all input at the dearest input or cache rate in any reachable bracket. The input limit must include tool overhead and tool results.

## Example

With the synthetic `mock-small` rates (2, 1, 3, 5 USD per million), `{"input_tokens":160,"input_tokens_details":{"cached_tokens":40,"cache_write_tokens":20},"output_tokens":10,"total_tokens":170}` costs `Measured(Usd(350000))`: 350 microdollars.

## Failures

`total` is `Unknown`, never zero, and `gaps` says why: unrecognized or contradictory counters, a counter not reported, or no row or rate. `known_amount` keeps the priced part as a lower bound. `upper_bound` returns `Unbounded` (withdrawn sheet, missing row or rate, paid tool without a use limit); a capped call must then be denied. Withdraw a bad revision with `"disabled": true`.

## Not covered

Unknown on purpose: every tier but `default`, longer cache lifetimes, regional processing, hosted tools and audio tokens. The mapping is not checked against live responses.
