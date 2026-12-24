# Account for subscriptions and local inference

A connection's `accounting` is `metered` (the default), `subscription` or
`local`. Mock and Anthropic connections are always metered. A subscription takes
`auth: {kind: none}`: no login is stored and no account is read. Only metered
calls are priced or held by the ledger. An observation grants nothing; a paid
helper still needs a budget.

## Record a window

The signed-in browser posts what it saw, with its CSRF token:

```json
POST /zipthink/v1/allowances
{"connection": "coding-plan", "source_id": "weekly-limit", "window_id": "week-1",
 "revision": 1, "unit": "messages", "origin": "manual",
 "observed_at_unix_ms": 1766400000000, "start_unix_ms": 1766000000000,
 "end_unix_ms": 1766604800000, "allowance": 100, "observed": 30}
```

- The window is `[start, end)`. Active windows of one connection, source and unit
  cannot overlap. Units are `requests`, `messages`, `tokens`, `percent` and
  `credits`, and are never converted.
- Optional: `reset_at_unix_ms`, `exhausted_at_unix_ms`, and for a local
  connection `compute_ms` and `local_rate_nanousd_per_hour`. Omit what you do
  not know; it stays unknown, not zero.
- Correct a window with a higher `revision`. Earlier revisions are kept. Sending
  a revision again changes nothing, and a late older one does not become active.

## Read

`GET /zipthink/v1/allowances` (filters `connection`, `source`, `unit`, `from`,
`to`, `limit`, `cursor`) returns separate `subscription` and `local` sections.

- `completed_tasks` counts each task with a confirmed success once, by the time
  of its last delivered or failed event (not of its grading), from the start up
  to the earlier of the end and `observed_at_unix_ms` (`partial` when earlier).
- A task that a metered call answered, even in part, is in `metered_tasks`
  instead: the observed units did not buy it. A metered helper does not move it.
- The count covers the whole project: ZipThink does not record which subscription
  or local connection did a task, so two of them count the same tasks.
- `utilization` and `tasks_per_unit` carry numerator, denominator and value, or
  are `null` when either number is unknown or the denominator is zero.
- `tasks_spanning_reset` counts tasks running across a reported reset.
- Local time is a duration. Money appears only from your rate, rounded up and
  labelled `operator_supplied_rate`.
- `metered_helpers` is the compressor and renderer spend of the window, apart
  from its units. Do not add it across windows that overlap. No saving is
  calculated.

## Failures

| Answer | Cause |
| --- | --- |
| 404 `connection` | Not a connection of your project |
| 409 `revision` | Revision already used with another body, or 100 reached |
| 409 `start_unix_ms` | Overlaps another window |
| 422 `connection` | Metered connection: the ledger measures it |
| 422 `storage` | Storage is `none` |

To stop imports, remove the connection. Stored windows and
their provenance remain readable.
