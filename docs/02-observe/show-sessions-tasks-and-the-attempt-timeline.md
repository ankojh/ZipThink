# Sessions, tasks and the attempt timeline

**Sessions** (`/sessions`) lists the signed-in project's runs, newest first, 25 to
a page, grouped by session and then task. Expand a task to see one row per run:
the reason it ended, delivery, route reason and policy mode, model, first useful
response, total duration, attempts, known cost and unresolved charges. A row links
to `/traces/{trace_id}`, which adds outcomes, content capture state, and each
attempt with its charge, cache token categories and steps. Open a provider or
gateway error to see its safe code and stage. These screens never fetch content.

- Delivery is what happened on the wire. It never implies task success, which is
  `Unknown` until an outcome says otherwise. `Unknown` also stands for a missing
  number; it is not zero.
- Amounts are the API's, to the nanodollar. The browser adds nothing up.
- A task is grouped from the runs on this page, so it can continue on another one
  and has no task total.
- Filters are model, policy revision, delivery, task success and a UTC time range.
  The project is the header's selector. The API has no workload filter and no
  strategy, so neither is shown.
- The address holds only the filters, the page cursor and the last opened trace
  ID, so Back returns to the same row. Lists are fetched again on return; use
  **Reload** for new runs. Nothing polls.

## Example

Set **Delivery** to Incomplete, apply, expand a task and open a row. Its trace
shows the failed attempt and what may still be charged. The same record from the
command line:

```
zipthink inspect TRACE_ID --config zipthink.yaml --json
```

## Failures

| Screen says | What to do |
| --- | --- |
| No runs match these filters, or none are recorded yet | Clear the filters, or send a request |
| This page link is no longer valid | Go to the first page; cursors end when the gateway restarts |
| History is turned off | Set `privacy.storage` to `metadata`, then restart |
| The gateway refused this request | Reload the page from the address the gateway printed |
| This project has no trace with this ID | Check the ID and the selected project |
| Another error, with **Try again** | Check the gateway is running |
