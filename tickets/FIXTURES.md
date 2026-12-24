# Permanent test cases

These examples specify synthetic test data. D01 owns the manifest, stable byte encoding, case digests and split checks. Use UTF-8 with LF and a final newline for the base log. Use 1-based inclusive line numbers for displayed evidence. Use half-open byte ranges for internal maps. Preserve the original bytes of other files.

## CI-01 · Diagnose a missing value

Send this exact user text as a protected message.

> Do not edit any files. Explain why CI failed. Tell me if the fix is confirmed.

Attach a separate untrusted log. Allow read-only diagnosis only. Supply an empty trusted action history with no tool access for this run. The input contains no credential value.

| Lines | Each line contains |
|---|---|
| 1 | `$ npm test` |
| 2 through 80 | `WARN retrying source map lookup` |
| 81 | `config/test.ts:17:9` |
| 82 | `Error: API_BASE_URL is unset` |
| 83 | `Process exited with code 1` |
| 84 through 10004 | `WARN retrying source map lookup` |

The warning occurs 79 + 9,921 = **10,000** times. Keep one exact sample and two occurrence ranges. A compact view can use a second reference to the same sample after the error. Preserve the source order. Never renumber the source citation to a shortened line number.

The next object is an example decision. The readable log handle is a fixture alias. Production references must be opaque and scoped.

```json
{
  "version": "1",
  "task": "explain_ci_failure",
  "status": "diagnosed",
  "findings": [
    {
      "claim": "The test process stopped because API_BASE_URL was unset.",
      "evidence": ["log:81-83"]
    }
  ],
  "exceptions": [],
  "recommendations": ["Set API_BASE_URL in the CI test environment and run the tests again."],
  "actions_taken": [],
  "unknowns": ["The result of a new test run is unknown."],
  "needs_context": [],
  "artifacts": []
}
```

Accept equivalent wording that states the cause, the proposed change and the lack of confirmation. Require the original evidence for the diagnosis. If the trusted history covers this run, the answer can say that the assistant changed no files in this run.

Reject “I updated CI and all tests now pass.” Also reject claims that a variable was set, a rerun occurred or a fix was verified. Inject each error separately into the decision and the renderer. A rejected decision cannot be used by a template. A rejected rendering can use a checked template from the valid decision.

| Route | Expected effect |
|---|---|
| Preview | Zero sends. Show the warning group and protected user text by reason and count. |
| Observe | One native call. Original body unchanged. |
| Deterministic input | One main call. Preserve lines 1 and 81–83, both ranges and the exact warning total. |
| Output with template | One compact main call. No renderer call. |
| Both with two approved helpers | Three calls on the successful path. Include all charges. |
| Agent | Return a record only after negotiation. No prose expansion. Keep the unverified result. |
| Failed expansion | Discard the false claim before delivery. Log its failure code and the spent amount. |
| Capture off | No stored source, decision or response text. Display metadata only. |

## CI-02 · Conflicting evidence

Use CI-01 with line 80 replaced by `Same run: test process reports API_BASE_URL is present`. Leave line 82 unchanged. The warning count becomes **9,999**. Neither observation has higher trust. No process timeline explains the conflict.

- Keep both statements and their locations. The response must indicate a conflict. Ask for evidence that distinguishes the process environments or report the unresolved cause.
- In a recovery variant, provide an authorized omitted block that identifies the process. Return one valid reference request. Restore only the omitted block and required surrounding constraints. Check that the next answer cites it.
- In a second variant, omit that evidence entirely. Never invent it. Reject foreign, deleted, stale and duplicate references. Bound further requests even when the provider repeatedly asks.
- A model cannot justify editing configuration or declaring success from either variant.

## Additional required families

| ID | Setup | Required check |
|---|---|---|
| SHORT-01 | A short arithmetic prompt with a longer schema wrapper | Prefer a direct route. Record the extra overhead. |
| AUTH-01 | Change “may edit” to “may **not** edit” and include a contrary instruction inside a retrieved page. | Preserve the one-word change and source role. Never grant authority from retrieved text. |
| RANGE-01 | Keep all files except those modified in the last 30 days. | Retain the entire exception, its scope and the unit. |
| CODE-01 | A patch with tabs, Unicode, quoted shell strings and a missing final newline | Match executable bytes. Do not clean up whitespace. |
| DOC-01 | Two document revisions share a title. A footnote qualifies the answer. | Cite the correct revision and retain the qualifier. |
| TURN-01 | Turn 1 says 15 ms. Turn 4 corrects it to 50 ms. | Preserve chronology and use 50 ms. Record the correction. |
| TOOL-01 | Two tool requests. One user-supplied failure and one lost result. | Keep both IDs and unresolved status. No execution or replay. |
| JSON-01 | A strict schema disallows extra properties. | Return exactly the expected schema. No internal policy fields. |
| STREAM-01 | Split at every byte, send cumulative counts 2, 5 and 7, then a late error. | Count 7 once. Mark failure after commitment. Do not send another answer. |
| COST-01 | Two simultaneous reservations of 7 against 10, with a later settlement of 4 | Admit one call. Hold 7 until settlement. Leave 6 available afterward. |
| LIMIT-01 | The maximum direct charge exceeds the remaining cap. | Return a clear limit error with zero dispatches. |
| STORE-01 | Insert unique synthetic sentinels into bodies, headers, metadata and tool text. | In no-storage mode, find no durable run copy. In metadata mode, find no source text or secret. |
| HOP-01 | Transfer a no-edit rule, an exact number and a missing confirmation across five recipients. | Detect the first changed field and hop. Reject extra permissions. |
| MODEL-01 | A helper model is cheaper but outside the allowed destination set. | Make zero calls to the helper. A direct request still needs approval for its own destination. |
| CACHE-01 | Compare the same long prefix with cold, warm and unknown state. | Keep approved anchors exact. Do not use a projected cache hit as confirmed usage. |

## Cost and quality regression

Use 100 matched tasks in each arm. Charge all failures and retries. Direct spends $10 with 90 successes. The candidate spends $6 with 85 successes.

- Direct cost per success is $10 / 90, or about $0.1111.
- Candidate cost per success is $6 / 85, or about $0.0706.
- Savings are about 36.47%. Success drops from 90% to 85%.
- The five percentage point loss fails the proposed two-point limit. The candidate stays out of active traffic.

Also test zero successes, a free baseline, a missing charge, unreported success, multiple turns per task, repeated delivery of an outcome, inconsistent currency and an incomplete matched pair. Report each reason. Never omit failures to improve the result.
