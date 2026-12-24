# Deduplicate logs and unchanged passages

`zipthink_context::clean` takes an indexed request and returns a proposed body,
a typed list of changes and the original bytes on demand (`Cleaned::expand`).
The `cleanup` comparison variant runs it locally and makes one main call.

## Behaviour

- It groups lines, and paragraphs of two or more lines, that are equal byte for
  byte. A newline is part of its line, so CRLF and LF lines never group, and
  neither do lines that differ in a timestamp.
- A group stays within one source, role, trust level and cache segment. Only
  spans that E01 marks as eligible and that are outside a cached prefix change.
  Indented lines are left alone.
- The first copy stays where it is, followed by a note with the total and the
  line numbers (1-based, inclusive). Nothing moves. A later run of copies gets a
  short note in its place, or stays if the note would be longer.
- No whitespace is normalized. JSON, where a parser could show that whitespace
  is insignificant, is protected as a whole.
- Markers are never read back. A log that already contains such text is ordinary
  text; only the typed change list says what was replaced.
- `Cleaned::retain` puts the changed blocks into request memory, and each
  `Occurrence::mapping` then recovers its bytes.

## Example

A build log with one warning 10,000 times around the error on lines 81-83:

```text
$ npm test
WARN retrying source map lookup
[repeat 1: line 2 above occurs 10000 times in all, at lines 2-80, 84-10004; lines 3-80 left out here]
config/test.ts:17:9
Error: API_BASE_URL is unset
Process exited with code 1
[repeat 1: lines 84-10004 were that line again]
```

## Failure response

The whole original body is sent, and the reason is recorded on the trial:

| Reason | Meaning |
| --- | --- |
| `no_repeats` | nothing to group |
| `no_gain` | the body with its notes is not smaller |
| `uncertain_measurement` | the counting method could not tell the size |
| `invariant_failed` | the proposal did not parse or did not expand back exactly |
| `unsupported_request` | the request could not be indexed |

## Switching it off

Leave `cleanup` out of a comparison; no live request uses it. In code,
`Options::lines` and `Options::paragraphs` turn each operation off.

## Limits

- Size is counted in bytes of the serialized body. It is not a provider's token
  count, and no saving in tokens or money is claimed or verified.
- E01 protects clauses with numbers, identifiers, negations, failures and
  non-ASCII text, so many real log lines, including timestamped ones, never
  group.
- Lines that alternate are not grouped when the notes would outweigh them.
- A model could take text already in a log for one of the notes.
