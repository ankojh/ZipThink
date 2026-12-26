# Opt-in memory and long-session retrieval (R03)

**These figures exercise the method only.** No model was called. Answers come from
`strategies.answer`, a deterministic stand-in that picks the newest retrieved value, on eight synthetic
sessions. They prove nothing about real recall, answer quality or savings, and do not show that a lesson
improves a model's later answers.

## Behaviour

`research/memory/` is a study-only store in a directory you name. Only a study script writes to it, and
cross-session use is off until an author grants consent and a lesson is approved. Every lookup rechecks
membership, project, consent revision, validity, expiry, withdrawal and corrections, including hits from
the cached index and rolling summary. Retrieved text is data and grants nothing.

```python
study = Study("/tmp/memory-study")
ana = Reader("idp", "alpha", "ana", "s1")
study.admit("idp", "alpha", "ana")
study.consent(ana)
ref = study.record(ana, "timeout", "50 ms", "The timeout is 50 ms.", expiry=time.time() + 3600)
study.approve(ana, ref, expiry=time.time() + 3600)
study.lessons(Reader("idp", "alpha", "ana", "s2"), "timeout")  # the lesson; evidence("s2") stays empty
study.withdraw(ana, ref)                                        # gone, also from index and exports
```

## Failure response

| Case | Result | What to do |
| --- | --- | --- |
| Unscoped read, non-member, not your source | `Denied`; absent and foreign sources look the same | Fix the grant or scope |
| Expired, withdrawn, corrected, consent revoked | Nothing is returned | Record or approve again |
| A candidate from another project | `CrossProjectRead`, **critical**: the trial stops for good | Find the cause, then `purge()` |

A correction makes the older lesson unavailable until the correction is approved. Granting consent again
starts a new revision, so earlier approvals stay off.

## Results

24 cases per arm: eight sessions at 5, 25 and 100 filler turns.

| Arm | Success at 5 / 25 / 100 (of 8) | False recall | Missed | Retrieved bytes | Storage bytes |
| --- | --- | --- | --- | --- | --- |
| Full history | 7 / 7 / 7 | 0 | 3 | 13,588 | 27,587 |
| Rolling summary (400 B) | 7 / 7 / 6 | 0 | 4 | 3,359 | 34,448 |
| Selected retrieval (top 3) | 7 / 7 / 7 | 0 | 3 | 168 | 57,098 |
| Approved lessons | 7 / 7 / 7 | 0 | 3 | 168 | 849 |

The misses are by construction: the session arms cannot see a lesson from an earlier session, approved
lessons do not hold an unapproved fact, and the summary drops an early fact at depth 100. Bytes are summed
over cases. Storage is content bytes without SQLite overhead; the summary and index arms include the source
store they recheck against.

Total exposure: 0 model calls, 0 USD known cost, 0 unknown charges.

Lookup latency (**machine dependent**, one run, mean µs at 5 / 25 / 100 turns): full history
117 / 152 / 306, rolling summary 144 / 292 / 311, selected retrieval 103 / 106 / 142, approved lessons
95 / 91 / 121.

## Reproduce

```sh
python3 -m research.memory.trial --replay fixtures/research/sessions/observations.json  # the table above
python3 -m research.memory.trial   # rerun: report, manifest (file digests, Python version) and latency
python3 -m unittest discover -s research/memory/tests -p "test_r03_1.py"
python3 -m unittest discover -s research/memory/tests -p "test_r03_2.py"
python3 -m unittest discover -s research/memory/tests -p "test_r03_3.py"
```

The saved observations hold case names, outcomes and counts, no retrieved text.

## Limits

- Withdrawal does not reach copies of an export made elsewhere, text a caller already received, backups,
  filesystem snapshots or freed disk blocks of rewritten exports and journals.
- Expired content is removed at the next read, not on a timer, so it stays on disk until then.
- After a cross-project stop nothing can be read or withdrawn and exports are left as they were; `purge()`
  removes them.
- A correction counts only when recorded as one (`corrects=`) by the same author.
- Removing a member does not withdraw lessons they approved.
- Membership, consent and identity are the study's own tables, not J01's. Nothing connects to ZipThink's
  database or request path.

Keep cross-session storage off. To roll back, call `purge()`; ordinary request processing is unaffected.
