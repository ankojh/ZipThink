# Estimate serialized cost, cache effects and delay

`zipthink_planner::estimate` returns one estimate for each strategy the caller
has authorized. It is a library only: no route or screen calls it yet. It gets
request bytes, a rate sheet, history and the time, and has no way to call a
provider, so a preview sends nothing.

Three amounts, never mixed:

- **Expected cost** is a predicted range: chance of each stage times its cost,
  summed and rounded up. It approves no spending.
- **Exposure** is the sum of the enforced upper bounds of every stage that may
  run. Only this is compared with a spend cap, and the ledger still reserves
  before each call.
- **Provider usage** is what a provider reports after a call. An estimate is
  never that.

Token counts come from the whole serialized request. A count recorded earlier
for the same bytes, model and tokenizer revision is reused. Otherwise it is a
bytes-to-tokens ratio from samples of that model and revision, or without
samples a wide one (1 token in 8 bytes up to 1 a byte) marked low confidence.
It is not a tokenizer. Bounds come only from the limits the provider adapter
enforces.

The cache is predicted as cold, warm or unknown, never observed. A proposal can
read the original prefix only on the same model with those bytes unchanged.
Unknown spans cold and warm. Writes are priced at the rate for their lifetime,
the dearer one if that is not known. Provider minimum prefix sizes are not
modelled.

Delay is queue plus call time of the stages in sequence. A conditional stage
counts only in the high end.

## Example

A 70 unit request whose first 40 bytes are a stable prefix: warm it costs 40,
cold 90. With the cache state unknown the estimate is 40 to 90 with
`cache_state_unknown`, and the exposure is 105. A cap of 50 is not approved.

## Failure response

Nothing is guessed as zero. A missing rate gives no expected cost
(`price_missing`); a call without enforced limits or prices gives unknown
exposure (`unbounded`), which no cap approves. Missing history widens the range
and lowers confidence (`no_token_history`, `stale_calibration`,
`probability_unknown`, `output_history_missing`) or leaves latency unknown
(`latency_history_missing`). A request larger than the original reports no token
saving. If estimates look wrong, leave the optimizer off; the direct path does
not use them.
