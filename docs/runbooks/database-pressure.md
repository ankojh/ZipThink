# Database pressure

**Alert** `database_pressure`: for a whole minute the writer queue is half full
or more, or over 64 MiB of WAL awaits a checkpoint. New paid calls are refused
with `store_unavailable`; settlement stays open.

1. **See.** "Storage" reads `pressure` on the Operations screen. Check disk
   space and latency, and any program reading the database for a long time.
2. **Control.** Stop comparison jobs and long readers;
   `zipthink bypass on --reason storage_pressure`. To admit less work, lower
   `limits` (see [throttling](throttling.md)) and restart.
3. **Expected.** Waiting writes drain; `/healthz` keeps answering.
4. **Recovered.** "Storage" reads `ok` and the alert reports recovered.
5. **Roll back.** `zipthink bypass off`; remove `limits` and restart.
