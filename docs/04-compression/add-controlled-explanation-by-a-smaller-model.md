# Explanation by a smaller model

The main model returns a decision record. After it validates, ZipThink writes
the text from a local template. The `expand` arm also asks the smaller model
`policy.models.renderer` to explain the record, once, after the main answer.
The `template` arm does not. Both send the same request as `compact`.

The renderer gets only the record's status and fields, with their wording and
the names and numbers to keep. It never gets the prompt, history, sources,
source handles or artifact bytes. `renderer_fields` on a connection limits
which fields it may get there: `status`, `findings`, `exceptions`,
`recommendations`, `actions_taken`, `unknowns`, `needs_context`, `artifacts`.
If a field the record requires is left out, nothing is sent.

Each sentence of the reply must cite known fields. That does not make it true,
so the explanation is used only if it
[passes verification](verify-the-final-answer-and-block-invented-actions.md);
otherwise the template text is scored. The job's record of the rendering keeps
only a digest of the explanation. The call is billed and in the report.

## Example

```sh
curl -X POST "$URL/zipthink/v1/compare" -H "authorization: Bearer $KEY" \
  -H "idempotency-key: expand-1" -d '{"suite_digest": "<digest>",
  "variants": ["template", "expand"], "repeats": 1, "mode": "paid",
  "cap": "1.00", "price_revision": "<revision>"}'
```

A cell whose explanation was used says nothing about it; one whose explanation
was rejected says `expansion_unverified`.

## When it fails

The template text is used and the cell says why: `renderer_not_configured`,
`renderer_fields_denied`, `renderer_not_sent`, `renderer_failed`,
`renderer_rejected` or `renderer_timeout`. Nothing is repaired, retried or sent
elsewhere. After a timeout the call's cost stays held as unknown.

To turn the renderer off, set `models.renderer: none` and use `template`.
