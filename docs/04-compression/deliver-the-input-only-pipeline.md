# Deliver the input-only pipeline

Cleanup, then extraction or a helper's brief, verified once and sent through the
same dispatch and relay as native traffic. Only the input changes. Two
comparison arms run it: `input_local` (cleanup and extraction, no helper) and
`input_assisted` (cleanup and a brief). Live requests are never changed.

## Behaviour

- `zipthink_runtime::plan_input(context, options)` gives `Original(reason)` or
  `Verified(envelope, record)`. It sends nothing. `draft` splits the same work
  around the one helper call, which the caller makes.
- Each stretch of text has one owner: cleanup first. Cached and protected text
  stays byte for byte.
- One verification with its one restore pass, then a recount of the whole body.
  A body that is not smaller is dropped for the original.
- `input_assisted` needs what `assisted` needs. With nothing left to brief, it
  sends the cleaned request with no helper call.
- A trial's `input` holds reason codes and change counts beside the cell's
  attempts. It holds no content.

## Example

In the CI build, the 10,000 warning lines become one sample and a count of their
two line ranges. The question, the command, the location and the error are sent
as written, in one main call. Run `direct`, `input_local` and `input_assisted`
together to compare.

## Failure response

The original is sent once and the cell keeps a reason, for example
`nothing_to_select`, `request_too_short`, `negation_changed`, `reply_malformed`
or `no_gain`. A helper call that was made keeps its attempt and cost.
`partly_restored` means some edits were undone and the rest sent.

## The live path stays closed

`NativeRoute::new` leaves live input as it is. Only server code calling
`NativeRoute::with_local_input` changes it (cleanup and extraction, never a
helper), and no code in ZipThink does: no setting, header or body field can.
Promotion has to add that call. Nothing on this path negotiates recovery, so an
answer that asks for more is relayed as the answer. To switch a strategy off,
leave its arm out.

## Limits

- Offline runs use scripted replies and measure no savings. Sizes are bytes, not
  provider tokens.
- No real provider has been called.
