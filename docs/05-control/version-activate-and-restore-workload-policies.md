# Workload policies

Give one workload its own settings, change them, and go back. A workload policy
is a policy document with only the settings it changes. It can narrow the
installation policy, never widen it. Requests pick it with
`X-ZipThink-Policy: <id>` (in preview, `options.policy`). A request that names
none uses the active policy `default`, if there is one.

## Example

With `serve` running and `server.api_key_env` set:

```
$ cat build.yaml
version: 1
mode: observe
limits: {max_spend_usd: "0.50"}
privacy: {capture_content: false}

$ zipthink policy import build build.yaml        # stores a revision, A
$ zipthink policy activate build sha256:A
$ zipthink policy import build stricter.yaml     # B
$ zipthink policy activate build sha256:B
$ zipthink policy rollback build sha256:A        # new runs use A
```

`policy list` shows the policies; `list build` their revisions and history.
`validate` checks a file without storing it, `export` prints a revision.
`activate` and `rollback` take `--expected REV|none`; without it the command
reads what is active first. Also `--reason CODE` and `--json`.

Revisions never change. The same settings in JSON or YAML give one revision.
Requests already running keep the policy they started with. Every activation and
rollback is kept with its actor, time, reason code and effective revision, the
value a run records as its policy revision (a request with its own narrowing
headers records a different one).

Active optimization (`mode: active` with a strategy other than `direct`, set or
inherited) needs a promotion approval. There is no way to get one yet, so only
observe, compare and direct can be activated. The emergency bypass does not
depend on this.

Anyone who holds the project key can manage policies, including a client that
only sends messages.

## HTTP

Under `/zipthink/v1`, with the project key or a signed-in browser session:
`GET /policies`, `GET /policies/{id}`, `GET /policies/{id}/export?revision=`,
`POST /policies/{id}/validate` and `/revisions` (the document; say `yaml` in
`content-type` for YAML; `?reason_code=`), and `POST /policies/{id}/activate`
and `/rollback` with `{"revision": "...", "expected_active": "..." | null}`.
IDs are up to 64 of `a-z 0-9 - _`. Listings show the newest 100.

## When it fails

Errors name the field and a reason, never your value.

- `400`: the document is not valid, widens the installation policy, names an
  unknown connection or an unavailable model; `never_active` on rollback; an
  unknown or never-activated ID in the request header.
- `403`: the caller may not manage policies. `404`: no such policy or revision
  in this project.
- `413`: the document is over 64 KiB.
- `409`: someone else changed the active revision. The answer holds `active`.
- `422` `promotion_not_approved`, or a stored revision no longer fits the
  installation. If it is the active one, requests for it are refused
  (`stored_policy_not_valid`) until you activate one that fits; others work.
- `503`: the change was not confirmed. Look with `policy list` before you retry.

Policies need storage. With `storage: none` these routes answer `422`, stored
policies are ignored and every request uses the installation policy. A workload
policy cannot turn storage off for itself. Comparison jobs always use the
installation policy.
