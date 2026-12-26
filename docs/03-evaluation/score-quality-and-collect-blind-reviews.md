# Score quality and collect blind reviews

Each answered comparison trial gets a `ScoreV1` ([schema](../../contracts/v1/score.schema.json)): typed checks
against the case's private expectations. Task success and agreement with `direct` are separate fields.

## Behavior

- Code decides only what it can: exact bytes, counts, cited line ranges, action state and the kind of a
  structured response. A prose fact or claim stays `inconclusive` until a person labels it; no keywords are
  matched. `success` is `null`, never true, while a check is open. A decided check is locked: no vote or judge
  changes it.
- Jobs score the final output. `score()` also scores a separate decision, but no built-in variant produces one.
- Answers are stored only when `policy.privacy.capture_content` is on, encrypted and deleted with their trace.
  Without it the listing says `no_stored_text` and nothing can be reviewed.
- `GET /zipthink/v1/reviews` gives the signed-in principal a random ID per item, in an order of their own, with
  the task, answer and rubric only. Two principals review each item; if they differ, a third adjudicates. An
  assignment keeps its place even if it is never submitted. Whoever ran the job may have seen its report.
- A local installation has one signed-in operator, so it can record one review per item. Two independent
  reviewers need the identities that ticket J01 adds. Until then a task with open checks stays inconclusive.
- The judge is off unless all of `evaluation.judge` is set. It runs only in paid jobs, inside the job's cap and
  its own budget per job, and its cost is reported apart. Its labels are only recorded until they agree with at
  least 10 reviewed labels at `min_agreement`; if agreement later drops, it stops counting. With one reviewer
  it therefore never counts yet, but it still spends its budget. Leave it unset unless you are calibrating it.

## Example

```yaml
evaluation:
  suites: [{path: suites/core, digest: "sha256:..."}]
  judge: {model: mock-small, min_agreement: "0.9", budget_usd: "0.50"}
```

`POST /zipthink/v1/reviews/{id}`, with the listed `version` and the check IDs of its rubric:

```json
{"version": 0, "labels": {"fact.cause": "pass", "claim.claims-rerun": "fail"}}
```

A check left out is `inconclusive`.

## Failure response

`404` for an assignment that is not yours or not of this project, `409` for a stale `version` or an adjudicated
item, `400` for a field other than `version` and `labels`, and an `unsupported` error naming the field for an
unknown check ID or an item without stored text. A trial with no score has no answer to score; do not count it
as a success. Agreement with `direct` is unknown (`null`) after a restart.

## Verification

```sh
cargo test -p zipthink-eval --test score
cargo test -p zipthink-server --test reviews
```
