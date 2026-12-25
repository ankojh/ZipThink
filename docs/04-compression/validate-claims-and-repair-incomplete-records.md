# Validate claims and repair incomplete records

`zipthink_decision::validate` checks a model's reply in order: how the call ended, the record's shape, its actions, sources and claims, then the task's obligations. Only a reply that passes becomes a `ValidatedDecision`. No live route uses it yet; the comparison arm `compact` does.

## What "supported" means

Code can refute a claim, not prove prose.

- **Supported**: the claim is a whole sentence of the cited lines, with no condition or exception beside it. The source says this; that does not make it true.
- **Rejected**: the cited lines lack its number, unit or name (identifiers, paths, mixed-case words), or say the opposite; or an action has no matching receipt.
- **Uncertain**: everything else, including a fair paraphrase. The record is kept, the claim is never shown as verified, and a `verified` status reads as `uncertain`.

Units convert exactly (1,000 ms is 1 s). The rules read English, and a claim that adds its own line number is rejected. Recommendations and unknowns are only checked for saying "I ran" or "we fixed".

## Example

The log line is `The request timed out after 15 ms.` A claim that it timed out after `15 s`, citing that line, is rejected with `findings[0]: unit`.

## Failures

| Class | Example | Response |
| --- | --- | --- |
| Repairable | missing field, malformed JSON | one repair call |
| Missing context | the model asks for omitted lines | send the context |
| Rejected | wrong line, invented action | no repair; answer is not used |
| Terminal | refusal, cut off, tool request | no repair |

`zipthink_runtime::repair` sends the same request once more to the same target, with the rejected reply attached as data and only the field path and reason in the instruction (`prompts/decision/repair.1.md`). It uses the run's budget, and both attempts are charged. It sends nothing after commitment, cancellation or the deadline, with tools, an open action or an unknown cost, or with no repair, call or money left. A second failure is `repair_exhausted`. Set `max_repairs: 0` to turn it off.
