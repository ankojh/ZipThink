# Installation and request policies

`compile_policy(installation, project, workload, request)` in `zipthink-core` turns four layers of YAML or JSON into one `EffectivePolicy`. The fields are in [`policy.schema.json`](../../contracts/v1/policy.schema.json).

- Compilation starts from safe defaults: observe, direct, the requested main model, no helpers, no connections, no capture, request-only source retention, zero spend and extra calls, a 30 s deadline and a 0.15 savings threshold.
- **Only the installation layer grants.** Grant there everything any workload may use. Later layers narrow permissions and destinations; asking for more is rejected.
- A later layer can lower a cap or raise the savings threshold; a looser number is ignored. A cap the installation omits stays at its default. Protections are never removed.
- A role (`models.compressor`, `models.renderer`) may name any model in `models.allowed`. To prohibit a model, remove it from that list; setting a role to `none` does not stop a later layer choosing an allowed model. `strategy: direct` is always accepted and keeps every limit.
- Money and fractions have up to 9 decimals and are never floats. Duplicate keys, unknown keys, `null` and YAML anchors, aliases and tags are rejected; a document is at most 64 KiB. Model and connection names are limited to letters, digits and `._:-`.

## Example

[`mock-project.yaml`](../../examples/policies/mock-project.yaml) is loaded as the installation layer; [`direct-request.json`](../../examples/policies/direct-request.json) narrows one request.

```rust
let installation = PartialPolicy::from_yaml(installation_bytes)?;
let none = PartialPolicy::default(); // an absent layer
let active = ActivePolicy::new(compile_policy(&installation, &none, &none, &none)?);
let effective = active.snapshot().restrict(&PartialPolicy::from_json(request_bytes)?)?;
effective.revision(); // "sha256:…" over effective.export()
effective.sources();  // each value and the layer that set it
```

`export()` is canonical JSON with every value and no file paths or environment values. Loading it as an installation policy gives the same revision.

## Failure response

Parsing and compiling return a `FieldError` naming the field, never the input value. An unknown key is reported at its parent (`$` at the top level).

```json
{"field":"privacy.capture_content","reason":"request_widens_permission"}
```

`ActivePolicy::reload` returns the error and keeps the previous revision; readers holding a snapshot are unaffected. Alias existence is not checked here: connections and model capabilities are resolved by later components. No provider is called.
