# Preserve caller tools, artifacts and opaque state

Your client runs its own tools. ZipThink forwards `function_call`, `function_call_output`, custom tool calls and their output, images, files and `reasoning` items byte for byte, and never starts, retries or replays a tool.

## Action states

Each call is an action, scoped to project, session, turn and native ID: `requested`, `confirmed`, `failed` or `unresolved`. A call ID proves only that a request existed.

`confirmed` and `failed` need trusted evidence: a result from a caller that the *server*, from its authentication and policy, knows to be the executor. Nothing in a request body or tool text can say so. **No current setting grants that trust, so the Responses route never reports either state.** A transcript's `function_call_output` is a claim, and the protocol has no error flag for it. Results are matched by ID, not position. A missing, duplicate, contradictory or unreadable result, a repeated ID and an interrupted or cut-off answer all stay `unresolved`.

An event sink receives only IDs, states and counts. Tool names, arguments and results are never included. The `zipthink` command has no sink yet and stores no actions.

## Tools

Your own `function` and `custom` tools are forwarded. Every other tool type (web search, file search, code interpreter, computer use, shell, MCP and so on) runs at the provider or has no documented bound, and is refused. No policy can approve one yet.

## Changing content

Only a plain text block can ever be changed. In practice that is a tool's output that is plain text, since `input` has no text attachment. Tool calls, media, `reasoning` and `compaction` items, items with unknown fields, everything up to and including the latest `reasoning` item, and the instructions are protected. Another protocol's body is not converted.

## Example

The model asks for two calls, `call_a` and `call_b`. You answer `call_b` and lose the result of `call_a`. Both bodies pass unchanged, both actions are `unresolved`, and nothing runs again.

## Failure response

A request with a hosted tool is refused before it is sent or charged:

```json
{"error": {"code": "unsupported", "delivery": "not_sent", "fields": [{"field": "tools", "reason": "hosted_tool_not_approved"}]}}
```

Remove the tool. The example shows only some of the error's fields.
