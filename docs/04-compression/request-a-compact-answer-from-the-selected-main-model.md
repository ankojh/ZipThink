# Request a compact answer from the selected main model

The `compact` arm asks the case's own main model for a decision record
(`contracts/v1/decision.schema.json`) in place of prose. It is compared only:
no live route turns it on, and a record that parses is only a candidate until it is
validated.

- One instruction (`prompts/decision/decision.1.md`, the profile's obligations
  and the run's source aliases) is added last in `system`. Every other byte of
  the request is unchanged.
- The provider's structured output is asked for only where a capability row
  supports it. No row does for a live model, so the record is requested as JSON
  text and parsed strictly.
- The request stays byte-identical to the original if the client needs a
  schema, JSON of its own shape or executable output, uses tools, has an
  unknown contract, or if the instruction would change a cached prefix. The
  cell's reason says which.

## Example

    {"suite_digest": "<digest>", "variants": ["brevity", "compact"],
     "repeats": 1, "mode": "offline"}

Offline, the model's reply is scripted and measures nothing about a model.
Each trial keeps the request size and the prompt, schema and profile versions.
Queue delay is not observed, so none is recorded.

## Failures

The transport is checked first, then the stop reason, then the content. A cell
fails with `answer_limit`, `answer_incomplete`, `native_action` or
`answer_malformed` and keeps its usage and cost; a report counts it as an
unsuccessful trial. A refusal completes with `refusal` and is scored like one of
any other arm. A request for more context completes with `missing_context`.
Thinking blocks are never read.

A record is then [validated](validate-claims-and-repair-incomplete-records.md)
against the case's sources. A cell fails with `answer_rejected` if the record
states something they do not support. It completes with `claims_unverified` if a
claim could not be checked, and the case's own checks score it like the prose of
any other arm. No repair is sent.

A broken profile is disabled by leaving `compact` out of a job; the model that
was asked for does not change.
