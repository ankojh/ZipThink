# Unknown spend is rising

**Alert** `unknown_spend`: 3 or more attempts with unknown cost appear within 10
minutes. Their hold stays against the spend limit until it is reconciled.

1. **See.** Operations screen, or `GET /zipthink/v1/operations`: "Unknown
   exposure" is money that may have been spent; "Confirmed spend" is what was.
   Open the recent failures, or `zipthink inspect TRACE_ID`. Look for timeouts,
   answers without usage, and models whose price row has expired.
2. **Control.** `zipthink bypass on --reason cost_spike` stops optional work.
   Main calls still go out; to deny every paid call, set
   `spending.project_limit_usd: "0.00"` and restart `serve`.
3. **Expected.** `bypass.enabled` is true; `attempts.retries` and
   `fallback.attempts` stop growing.
4. **Recovered.** The alert reports recovered once fewer than 3 new unknown
   attempts appeared in the last 10 minutes. The exposure itself remains.
5. **Roll back.** `zipthink bypass off`; restore the spend limit and restart.
