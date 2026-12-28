# Orchestrate the combined pipeline and fallback

`zipthink_runtime::run_pipeline` takes one admitted run to one answer:

```text
plan -> prepare -> main -> recover? -> repair? -> render? -> verify -> deliver -> terminal
```

`transition` says which state may follow which. Nothing leaves `terminal`,
`deliver` happens once and a committed answer is never replaced. `Admitted::of`
reads the plan once, with its policy, rate and registry revisions.

It is a **library path**. Live `/v1/responses` does not use it, and active mode
stays gated by workload approval.

Every send goes through the coordinator, which rechecks money, calls and the
deadline. All calls after the main one, and the compressor before it, share
`max_extra_calls`. An explanation that fails its check is replaced by the
checked template at no cost.

The result has the route taken (`optimized`, `direct` or `fallback`), a fixed
reason code, the main model's own usage and the other calls' usage apart.
Unknown usage is absent, never zero.

## Example

With three extra calls, a run shortens the request (compressor), finds it needs
a left-out passage (recovery) and has the record explained (renderer). No repair
or fallback can follow: a fourth extra call is refused before it is sent, and the
caller gets the checked template.

## Failure response

A failed run may make **one** direct call with the original bytes to the client's
model. All of these must hold: nothing committed or cancelled, every earlier
call settled with a known cost, no open or ambiguous tool action, the plan kept a
direct route, and an extra call, money and time are left. A refusal is never
replaced. If the direct call fails, the run ends with an error; it never
restarts.

On finish, error, cancel or a dropped client, the run's money hold and permits
are released and its sources revoked. A charge that is unknown stays held.

On a regression, send new requests direct (emergency bypass or `strategy:
direct`) and let running ones finish.

## Comparing

The evaluation runner has two more arms. `combined` sends the compact request
with a helper's brief of it and has the record explained. It makes no recovery,
repair or fallback call. `adaptive` stands for the planner's selection, but
nothing records the history the planner needs, so today it sends the original
with the reason `no_history`; it does not call `select`. It runs offline only,
since a paid cell would buy the direct answer twice.

## Known limit

The model cites line numbers of the text it was sent, and citations are checked
against the original. When shortening moves lines, a true claim can cite the
wrong ones. It is then shown as uncertain, never as supported.
