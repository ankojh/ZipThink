# Generate an approved compact input brief

Two comparison arms ask a helper model to shorten eligible passages: `assisted`
writes labelled lines, `keywords` also drops filler words. Each is reported on
its own. Live requests are never changed, and a brief is provisional: nothing
yet checks that it means what it replaced.

## Behaviour

- Needs `policy.mode: compare`, `models.compressor` set to a listed model with a
  current price, and `limits.max_extra_calls` of at least 1. A paid submission
  is refused otherwise.
- The helper sees only the eligible passages, each under an id, as JSON data:
  no tools, no user headers, no protected text. Its instruction is
  `prompts/brief/brief.2.md`.
- At most one helper call a cell, from the job's cap, after the main call's
  cost is held, within half of the time left. Its cost counts for the cell even
  when the brief is discarded.
- Each item cites one id. Every id needs an item, in source order. The rewrite
  goes where its passage stood, so roles and protected text do not move.
- The job freezes the helper model and encoder version (`brief.2`); each trial
  records the model the helper's reply named.
- Offline jobs use a scripted helper. They spend nothing and measure no savings.

## Example

The passage `The nightly job builds the bundle and then uploads it...` becomes

    [s1] Evidence: nightly job builds, then uploads the bundle

(`keywords`: `s1 fact: nightly job builds, uploads bundle`). In code the brief
is `BriefV1` (`contracts/v1/brief.schema.json`). No brief or source text is
stored or logged.

## Failure response

The original is sent and the cell keeps a reason, for example
`request_too_short`, `destination_denied`, `helper_timeout`, `reply_malformed`,
`unknown_source`, `missing_source` or `no_gain`. A call that may have been sent
is never repeated; if its cost is unknown, the cell is `unresolved`.

## Switching it off

Leave the arms out, or set `models.compressor: none`.

## Limits

- Passages under 64 bytes stay; under 1024 eligible bytes no call is made; at
  most 64 passages and a 16 KiB reply.
- Two passages are never merged.
- Sizes are serialized bytes, not provider tokens. A smaller request is not a
  saving until the helper's cost is counted.
- No policy setting says "local only" yet; `privacy.allowed_connections`
  decides where content may go.
