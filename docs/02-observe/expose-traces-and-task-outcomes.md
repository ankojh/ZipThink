# Traces and task outcomes

Each request is a run with a trace ID (the `x-zipthink-trace-id` response header).
Runs belong to tasks, and tasks to sessions. To make several turns one task, send
`X-ZipThink-Session` and `X-ZipThink-Task` with each request: 1 to 128 ASCII
letters, digits or `. _ : -`. They only group, and never reach the provider.

The signed-in browser can use these under `/zipthink/v1` (the project API key
cannot):

- `GET /sessions`, `/tasks`, `/traces`: newest first, `{items, next_cursor}`.
  `limit` is 25 by default and at most 100. `cursor` works only with the same
  list, sign-in principal, project and filters, until the gateway restarts.
- Filters: `from` and `to` (UTC milliseconds, `to` excluded) on all three;
  `session` and `outcome` on tasks and traces; `task`, `model`, `policy` (a
  policy revision) and `delivery` on traces. There is no workload filter yet.
- `GET /traces/{trace_id}`: route, timeline, attempts, costs, outcomes and
  whether content is `captured`, `expired`, `deleted` or `not_captured`. It never
  returns content.
- `POST /tasks/{task_id}/outcomes`: needs the CSRF token.

Costs keep known, estimated and unresolved money apart; `null` means unknown, not
zero. `delivery` is what happened on the wire. `success` stays `unknown` until an
outcome says otherwise: the latest `caller` outcome, unless it is `unknown`, else
the latest `evaluator` result. Each new write is a new revision.

`zipthink inspect TRACE_ID [--config PATH] [--json]` prints the same trace detail.
It reads the database directly and read-only, with or without a running gateway,
and calls no provider.

## Example

```
POST /zipthink/v1/tasks/fix-login/outcomes
{"kind":"caller","result":"succeeded","source":"ci","evidence":"build-812",
 "idempotency_key":"build-812"}
```

The answer is the stored revision. Sending it again returns the same answer.

## Failures

| Response | Cause |
| --- | --- |
| 400 | Bad filter, cursor, handle or outcome body |
| 404 | No such trace or task in your project |
| 409 | The idempotency key was used for another task or body |
| 422, field `storage` | Storage is `none`, so there is no history |
| 503 | The database cannot be read or written |

`inspect` exits 1 if it finds or reads nothing and 2 for a configuration or usage
error, including storage `none`. After an upgrade, start `zipthink serve` once:
`inspect` never migrates the database.
