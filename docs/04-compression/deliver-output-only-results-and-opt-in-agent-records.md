# Output-only results and agent records

One compact main call, then the form of the answer the client asked for. A person
gets checked text. An agent that opted in gets the decision as a `HandoffV1`
record ([schema](../../contracts/v1/handoff.schema.json)), with no renderer call.

This is a library path (`zipthink_runtime::deliver_output`) and three comparison
arms. Live `/v1/responses` traffic does not use it: its bytes pass unchanged.

## Behavior

- A client opts in: audience `human` or `agent`, buffered delivery, and for an
  agent a handoff version (`1`). Headers are never read to guess any of these.
- Immediate streaming (the default), an unknown audience or version, or a JSON or
  schema contract the decision cannot meet: the native response, with no wrapper.
- `Switches { output, handoff }` turn each on by itself. Both default to off.
- A record states status and unknowns. A finding marked `uncertain` is not verified.
- A source gets a `ref` only if the server authorized the recipient for it and it
  still reads after the originating run. Otherwise it is `available: false`. A
  `ref` is not a grant: the store checks every read.
- `native_usage` is the main call's alone. Repair and expansion are listed apart.
  No judge is asked, so verification is empty. Missing usage is unknown.

## Example

The `availability` of a record whose recipient may not read the log:

```json
[{"kind": "source", "name": "log", "revision": 1, "available": false}]
```

The full record is [`examples/handoff.json`](../../contracts/v1/examples/handoff.json).

In a comparison job, `template` and `expand` are the output-only arms
(`output_template`, `output_expand`) and `handoff` scores the record's content:

```sh
zipthink compare --suite NAME --policies direct,template,expand,handoff --offline
```

## Failure

- A failed or unchecked expansion, or one that may not be afforded: the checked
  template.
- A reply that does not validate, after at most one repair, or no safe text:
  `NoResult`, with `fallback_permitted`. The caller decides on a direct call; none
  is made here.

Not covered: recovery of missing context, and behavior against a live provider.
Everything here was checked against the mock.
