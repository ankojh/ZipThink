# Recover missing evidence within one request budget

A request that had text left out can get it back with one more main call, on the same run and the same budget.
This is a library API (`zipthink_runtime::Recovery`). Nothing on the live request path compresses input yet, so
nothing there starts it.

## Behaviour

- Only a client that names the format `zipthink.context-request.1` gets a `Recovery`. It tells the model the
  handle and byte ranges of each omission (`Selection::omissions` after `retain`) and passes the model's request
  to `recover`.
- The request holds a `reason` and up to 16 `needs_context` entries (`ref`, `revision`, optional `start` and
  `end` in bytes of the block's text). Repeats and overlaps count once. The ranges may name 64 KiB in total.
- Every source is read through the `SourceStore` in the run's scope, for the destination of the second call.
- The paragraphs the ranges touch come back at their original place, with the left-out paragraphs linked to
  them. The rest stays left out. The request is rebuilt from the original, verified and priced again.
- It is all or nothing. The second call is one send: it takes one recovery round and one extra call, and it is
  not retried.
- Nothing starts unless the first answer was read to its end with a known cost and was not sent to the client,
  no tool call is open, the run is not cancelled and time remains.
- Restored text lives only while the call is made. It is not logged, and the recovery state holds handles, edit
  notes and fingerprints.

## Example

```json
{"reason": "missing_evidence",
 "needs_context": [{"ref": "src_<64 hex digits>", "revision": 1, "start": 87, "end": 130}]}
```

The paragraph at those bytes and the sentence "It stopped the worker with a nonzero status." that refers to it
return. An unrelated paragraph next to them stays `[left out here: 1 line, line 7]`.

## Failure response

| Result | When | What to do |
| --- | --- | --- |
| `invalid_context_request` | Not the exact format: an unknown field, a URL or other text as `ref`, no entry, too many, a bad range, too many bytes. No source is read. | Treat the answer as incomplete. |
| `clarification_required` | A source cannot be read (unknown, another run's, expired and revoked look the same), nothing asked for was left out, or the same set was asked before. | Ask the user, or say what is not known. |
| `exhausted` | No recovery round, extra call, time or money is left, or the text is too large. | Say what is not known. |
| `unavailable` | The run may not send again, or the rebuilt request did not verify. | Say what is not known. |

`recovered` returns the second attempt and the new source-map revision. A provider or policy failure of that
call is an error like any other.

## Switching it off

Set `limits.max_recovery_rounds: 0`, or do not negotiate the format. Observe mode has no extra calls.
