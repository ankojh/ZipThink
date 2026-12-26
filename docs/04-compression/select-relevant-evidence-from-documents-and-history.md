# Select relevant evidence from documents and history

`zipthink_context::select` takes an indexed request and returns a proposed body
that leaves out paragraphs which do not bear on the current request. The
`extract` comparison variant runs it locally and makes one main call.

## Behaviour

- Only paragraphs that E01 marks as wholly eligible and that are outside a
  cached prefix can be left out: by default, in tool output and plain-text
  attachments. Protected text, headings, short title lines and corrections
  always stay. The current request is the query and is never edited.
- Paragraphs that must stay together form a group, which is kept or left out
  whole: footnotes, `[n]` references, `section N`, `table N` and `#anchor`
  links with their targets; definitions with the passages that use the term;
  corrections with the passages they share a word with; different values of one
  subject; exceptions and back references with the paragraph before. References
  and definitions resolve only inside their own block, so two revisions with one
  title stay apart.
- Groups are ranked by the distinct query identifiers, then distinct query
  terms, that they or their headings hold; repeats count once, terms in more
  than half of the paragraphs count for nothing, and ties keep source order.
- Matching groups are kept in rank order up to the maximum (32 KiB), then others
  in source order up to the floor (2 KiB). Mandatory groups count toward
  neither.
- What stays keeps its bytes, order, block, role and trust. `Selection::groups`,
  `citations`, `omissions` and `report` record the choice; `expand` rebuilds the
  original body, and `retain` with `Omission::mapping` recovers each omitted
  range. Notes are never read back.

## Example

Asked "What is the lookup timeout?":

```text
# Gateway timeouts

The request timeout is 15 ms for the lookup service.[^load]

[left out here: 3 lines, lines 5-7]

Correction: the request timeout is 50 ms, not 15 ms.

[left out here: 3 lines, lines 11-13]

[^load]: The figure holds only while the cache is warm.
```

(Shown with no floor; with the default, a document this short is kept whole.)

## Failure response

The whole original body is sent, and the reason is recorded on the trial:

| Reason | Meaning |
| --- | --- |
| `missing_reference`, `ambiguous_reference` | a target is absent or given twice |
| `uncertain_reference` | "see above", a superscript footnote, or a correction with no target |
| `over_limit` | the best matching group does not fit the maximum |
| `floor_unreachable` | the floor cannot be held under the maximum |
| `no_query`, `no_match` | nothing to search for, or nothing found |
| `nothing_to_select`, `nothing_omitted` | everything is mandatory, or everything is needed |
| `no_gain`, `uncertain_measurement` | the body with its notes is not certainly smaller |
| `invariant_failed` | the proposal did not parse or did not expand back exactly |
| `unsupported_request` | the request could not be indexed |

## Switching it off

Leave `extract` out of a comparison; no live request uses it. In code, do not
call `select`.

## Limits

- Matching is lexical, with English word rules and no synonyms or stemming. A
  relevant paragraph in other words is left out unless the floor holds it.
- Links come from the patterns above. A conflict or cross-reference phrased
  another way is not seen; contradictions without a number, an "is" clause or a
  correction word are not detected.
- A paragraph is a run of non-blank lines, so a log without blank lines is kept
  or left out as one.
- E01 keeps every clause with a number, identifier, negation or non-ASCII text,
  so many documents lose little.
- Size is counted in bytes of the serialized body. It is not a provider's token
  count, and no saving, or effect on answers, is verified.
- The counts in `report` are not stored with trials; a trial keeps the reason.
