# Calls are waiting (throttling a slow or rate-limited provider)

**Alert** `throttling`: 8 or more calls wait for a permit for a whole minute.

1. **See.** Operations screen: provider state, saturation, waiting calls,
   retries and "Turned away".
2. **Control.** `zipthink bypass on --reason provider_limits` stops optional
   work. To send less to the provider, lower the limits and restart `serve`:

   ```yaml
   limits: {global: 16, project: 16, provider: 8} # each 1 to 64
   ```

   A setting that is absent keeps its default of 64. Zero is refused at start.
3. **Expected.** "Open connections" stays within the new limit. Calls beyond it
   wait, then are refused with `capacity` or `deadline`, and nothing is sent.
4. **Recovered.** The provider is `answering` and fewer than 8 calls wait.
5. **Roll back.** Remove `limits` and restart; `zipthink bypass off`.

A restart starts the counts and alerts again from zero.
