# ZipThink contract v1

Each `*.schema.json` describes the JSON of one Rust type; `examples/` holds one instance of each.
`policy.schema.json` describes one policy layer (`PartialPolicy`), generated from the code. Its examples are in
[`examples/policies/`](../../examples/policies/), and unknown fields in a policy are rejected.
`case.schema.json` describes an evaluation case (`CaseV1`), and its `$defs/manifest` the suite manifest.
`score.schema.json` describes the scores of one stage of one trial (`ScoreV1`).
`source.schema.json` describes ordered byte ranges of one revision of a source (`SourceMapping`). It is not a
handle and grants no access.
`brief.schema.json` describes an unverified input brief (`BriefV1`). The helper that writes its clauses can set no
trust, role or verification: the schema has no such field.
`context-request.schema.json` describes a model's request for left-out text (`ContextRequest`). It names sources and
ranges and grants no access to them.
`decision.schema.json` describes a model's structured answer (`DecisionV1`). Its actions are claims that only a
trusted receipt backs, and its artifact references carry no bytes.
`handoff.schema.json` describes the record an opted-in agent gets (`HandoffV1`). Its references are scoped names, never
grants: one the recipient may not read carries no handle.
`report.schema.json` describes the economics report of one comparison job (`ReportV1`).
`sdk/sdk.json` states what the embedded Rust interface (`zipthink-sdk`) supports: its own contract version, the run and
handoff versions, its feature flags and its error codes.
`examples/responses-request.json` is a native body. ZipThink carries it byte for byte and has no schema for it.

## Extensibility rules

- `version` is `1` or `1.<minor>`. Any other major version returns `unsupported_version` before dispatch.
- Unknown top-level fields in these objects are rejected (`RunHeader`) or not preserved (other records).
  Put new optional data in `extensions`.
- An extension key is `namespace.name`: lowercase letters, digits, `_` or `-`, joined by dots.
  Each value keeps its exact JSON bytes.
- Extensions are stored and serialized. Never put secrets or prompt text in them.
- Unknown fields inside a native body are untouched because the original bytes are what is sent.
- A minor version may add optional fields or enum values. Removing or redefining one needs `v2`,
  and the `v1` decoder stays available.
