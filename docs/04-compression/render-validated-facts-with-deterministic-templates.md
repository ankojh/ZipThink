# Render validated facts with deterministic templates

`zipthink_decision::render(decision, TemplateId { form, revision })` turns a `ValidatedDecision` into `text`, safe `html`, `emitted_field_ids` and `artifact_refs`. It makes no model call. No live route uses it yet.

## Behavior

- The status comes first, then claims, exceptions, proposed steps, completed actions, other actions, open questions and attached files.
- `Source states` means the cited lines say it, not that it is true. Anything else reads `Unverified claim`.
- Only a confirmed action reads `Completed`. Requested, failed and unresolved actions say so. Unless the status is verified, the text says confirmation is absent.
- `Short` and `Explanatory` show the same facts. The second adds what each section means and the cited source revisions.
- Untrusted text stays on one line. Line breaks, control and direction characters, `\`, `[` and `]` are written as escapes (`escape_text`). HTML is escaped on top; source markup is never used as HTML.
- Files are never read or copied into the text. Use `artifact_refs` with `Artifacts::read` and the run's scope.

A wording or layout change gets a new revision, and old ones stay selectable. Only revision 1 exists so far.

## Example

```text
Status: diagnosed, not verified.
Confirmation is absent: no fix is verified.

What was found
- Unverified claim: The test process stopped because API_BASE_URL was unset. [log:81-83]

Proposed next steps
- Proposed: Set API_BASE_URL in the CI test environment and run the tests again.
```

More examples are in `fixtures/render/templates/`.

## Failures

`render` returns all of the text or a `RenderError` that holds no content: an unknown revision, a template for another task, or a template with no place for a required or filled field. Use an earlier tested revision, or report that there is no safe output. A reply that failed validation has no `ValidatedDecision`, so it cannot be rendered.
