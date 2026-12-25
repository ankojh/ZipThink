# Compare repeated handoffs

In **Experiments → New**, select an approved suite containing the frozen
`hop-01` case. Check **Compare repeated handoffs** and start an offline
comparison. Each repeat runs full prose and compact JSON at depths 1, 3 and 5.
Both methods relay only the preceding receipt, using the same receiver and
read-only task. Compare matching depths, repeats, cache settings and receiver
revisions. The separate `handoff` arm still evaluates a single decision.

For example, the offline script changes the timeout at hop 2, then claims the
deployment succeeded and drops the no-edit rule at hop 3. At hop 4 the rule
returns. Its first loss stays at 3. Expand **Trace reasons** to see what changed
at that boundary. The last receipt determines final task success. The report
retains earlier failures even when the final task passes.

Evidence access is separate from correctness. Recipient 2 lacks a grant,
recipient 4 has a revoked grant and the source expires before recipient 5.
Reports and JSON exports include verdicts and usage metadata only.

Offline runs cost zero and measure no savings. Priced tests require a mock
connection, a job cap and enough policy allowance for each extra call (four
for depth 5). A refused reservation stops before dispatch. Invalid replies,
changed receivers and unknown charges stop the chain. Earlier receipts remain
visible and incomplete chains have no final score. To stop repeated transfers,
deselect the handoff comparison. Workers reject queued transfers if the frozen
receiver contract changes.
