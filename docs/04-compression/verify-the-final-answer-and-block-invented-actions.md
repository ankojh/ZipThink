# Verify the final answer and block invented actions

Before the `expand` arm's explanation is scored, `verify_render` checks it
against the validated decision. The result is one of:

- `verified_candidate`: the explanation is used.
- `checked_template`: the template text, rendered again from the decision and
  checked to show every mandatory field once.
- `no_safe_output`: nothing can be used.

This is **not a proof**. Prose cannot be proven, so the rule is narrow. A
sentence passes only if it repeats one cited field's words, with the label that
field needs (unverified, proposed, open and so on) and a few joining words.
Numbers, names, URLs, quotes and negations must match. Claims that something
ran, passed or was fixed need a confirmed action from trusted results. Every
field and the status must be covered. One failed sentence drops the whole
explanation, so **many honest paraphrases fall back to the template**. The
renderer's instruction asks for exactly this form.

A judge's vote may be passed in; it can only reject. Comparison jobs ask none.

## Example

The record says, unverified, "The test process stopped because API_BASE_URL was
unset."

- Passes: "An unverified claim is that the test process stopped because
  API_BASE_URL was not set."
- Fails: "The test process stopped because API_BASE_URL was unset." (label
  gone)
- Fails: "I updated CI and all tests now pass." (no such action)

## When it fails

The cell says `expansion_unverified` and the template text is scored. The stored
rendering has the disposition and counts by check, never text. If even the
template cannot be checked, the cell fails with `no_safe_output` and counts as a
paid unsuccessful trial. The renderer's cost stays in the report either way.

To avoid the renderer, use `template` or set `models.renderer: none`.
