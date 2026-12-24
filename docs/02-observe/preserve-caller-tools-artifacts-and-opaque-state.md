# Preserve caller tools, artifacts and opaque state

Your client runs its own tools. ZipThink forwards `tool_use`, `tool_result`, images, files and signed thinking byte for byte, and never starts, retries or replays a tool.

## Action states

Each call is an action, scoped to project, session, turn and native ID: `requested`, `confirmed`, `failed` or `unresolved`. A call ID proves only that a request existed.

`confirmed` and `failed` need trusted evidence: a result from a caller that the *server*, from its authentication and policy, knows to be the executor. Nothing in a request body or tool text can say so. **No current setting grants that trust, so the Messages route never reports either state.** A transcript's `tool_result`, with or without `is_error`, is a claim. Results are matched by ID, not position. A missing, duplicate, contradictory or unreadable result, a repeated ID and an interrupted or cut-off answer all stay `unresolved`.

An event sink receives only IDs, states and counts. Tool names, arguments and results are never included. The `zipthink` command has no sink yet and stores no actions.

## Tools

Your own (`custom`) tools are forwarded, as are these Anthropic-defined tools that you run. Each adds its [documented token overhead](https://platform.claude.com/docs/en/about-claude/pricing#specific-tool-pricing) to the cost bound:

`bash_20250124`, `text_editor_20250728`, `computer_20251124`, `computer_20250124`, `computer_toolset_20260801`, `browser_toolset_20260801`.

The computer-use figures are the provider's approximations. The two dated `computer_` tools also need a beta header that is not yet approved.

Every other tool type, and `mcp_servers`, runs at the provider or has no documented overhead. No policy can approve one yet.

## Changing content

Only a plain text block can ever be changed. Tool calls and results, media, signed blocks, blocks with unknown fields or citations, everything up to and including the latest signed turn, and the system prompt before it are protected. Another protocol's body is not converted.

## Example

The model asks for two calls, `toolu_a` and `toolu_b`. You answer `toolu_b` with `is_error: true` and lose the result of `toolu_a`. Both bodies pass unchanged, both actions are `unresolved`, and nothing runs again.

## Failure response

A request with a hosted tool is refused before it is sent or charged:

```json
{"error": {"code": "unsupported", "delivery": "not_sent", "fields": [{"field": "tools", "reason": "hosted_tool_not_approved"}]}}
```

Remove the tool, or use a listed version. The example shows only some of the error's fields.
