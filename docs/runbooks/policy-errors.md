# Policy errors

**Alert** `policy_errors`: 10 or more requests are refused at the policy stage
within 10 minutes. A full queue (`capacity`) counts too: check
[throttling](throttling.md) first.

1. **See.** `zipthink doctor --offline`; the refused request's error names the
   field. Check what changed: `zipthink policy list`, the connections,
   `privacy.allowed_connections` and `privacy.local_only`.
2. **Control.** After a policy change,
   `zipthink policy rollback ID REV`. After a configuration change, restore the
   file and restart `serve`.
3. **Expected.** The same request is admitted. Bypass does not lift a refusal.
4. **Recovered.** The alert reports recovered after 10 minutes with fewer than
   10 new refusals. A restart starts it again as `ok`.
5. **Roll back.** `zipthink policy rollback` to the revision you left.
