# Segment native context and protect exact constraints

`zipthink_context::Context::index` walks a `/v1/responses` body without changing
it and says what a later step may edit. It makes no I/O or model call.

## Behavior

- Each block has an ID (run and location), role, source, trust, destinations,
  raw byte range, decoded lines, protected spans with reasons and cache anchors.
- `RawSpan` counts bytes of the JSON; `TextSpan` counts bytes of the decoded
  text. `Text::raw_span` maps the second to the first.
- By default only tool output can have eligible spans, and user text that the
  caller's `Grant` says came from a file. User text needs `EditPolicy.user`, assistant text `EditPolicy.assistant`,
  both set by the caller's server-side policy.
- System and developer text, tool calls, signed history, media and unknown
  shapes are never eligible.
- A clause with a negation, permission, exception, number, date, quote,
  identifier or failure word is kept whole; an exception also keeps its
  neighbors. Code, diffs, schemas and unbalanced fences or quotes keep the
  whole block.
- The word rules are English. Non-ASCII clauses are kept, but a constraint in
  another language written in ASCII is not reliably recognized.

## Example

In a tool result `WARN retrying\nError: API_BASE_URL is unset\n` the first line
is eligible and the second is protected. `eligible()` returns that line with its
raw bytes (`WARN retrying\n`, escape included). `intervals()` covers the whole
body once, so copying every interval returns the original bytes.

## Failure response

`index` returns an `unsupported` error for another protocol: send the body
unchanged. `check_edit` refuses a protected or unmappable span with a reason
code. A replacement must be written as escaped JSON string content.
