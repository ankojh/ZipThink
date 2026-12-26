# Define complete decision and artifact contracts

`zipthink-decision` defines `DecisionV1` (`contracts/v1/decision.schema.json`), a
short answer a model may give. It does no I/O, and nothing sends or delivers one
yet.

- `negotiate` decides before dispatch. A strict schema, JSON-only or executable
  output, tools, an unknown contract or no shared version mean `native_only`
  with a reason. A client has to opt in by version.
- `DecisionV1::parse` bounds the size and refuses unknown or repeated fields and
  other major versions.
- `Profile::check` applies the obligations of the task and status (a table in
  `profiles.rs`). Citations are `alias:first-last`; the run's `SourceAliases`
  maps the alias to a source handle. An action counts only with a trusted
  receipt of the same ID, target and state. `verified` also needs a change and a
  later successful check. Missing context is never `answered`, `diagnosed` or
  `verified`.
- Artifact bytes stay in `Artifacts`, in request memory. The record holds a
  reference, media type, length and SHA-256.

Neither check judges whether a cited line supports its claim.

## Example

`fixtures/decisions/build.json`: a `diagnosed` cause citing `log:81-83`, a
recommended fix, no actions and one unknown (the result of a new run).

## Failure response

A `DecisionError` names a field path and a reason, never content, such as
`unknowns: Required` when that unknown is dropped. An unknown artifact, another
run's or one that does not match its digest is `UnavailableArtifact` alike. The
caller then uses the native reply.
