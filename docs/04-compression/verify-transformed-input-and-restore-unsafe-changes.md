# Verify transformed input and restore unsafe changes

Cleanup, extract and brief only propose edits. `zipthink_context::verify` checks
every edit against the original before the arms `cleanup`, `extract`, `assisted`
and `keywords` send anything. It trusts nothing an edit says about itself and
asks no model.

## What is checked

- The edit's source mapping names exactly the bytes it replaces.
- Role, trust, destinations, cached prefix and protected text are unchanged.
- A repeat marker is the one the exact cleanup writes, and the copy it points to
  is still in the body.
- An omission is whole paragraphs, takes linked passages together and leaves
  nothing that must stay.
- A rewrite keeps numbers with units, identifiers, quantities, negations,
  exceptions, conditions, corrections and attribution, in order, and both sides
  of a known conflict. What cannot be compared exactly fails.

A failed edit is restored together with the edits that depend on it. The rest
are validated once more as a whole. There is no repair loop.

## Example

A brief restates "50 ms" as "50 s" while cleanup folds repeated warnings. The
rewrites of that paragraph are restored (`number_changed`,
`restored_with_group`), the warning marker stays and the cell completes with
`partly_restored`.

## Failure response

The original bytes are sent, with the reason on the cell, when nothing passes, a
mapping is incomplete, the final validation fails (`final_check_failed`) or the
result is not smaller (`no_gain`). Reports and events hold reason codes and byte
ranges, never text.
