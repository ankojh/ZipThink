# Comparisons and blind review in the browser

`/experiments/new` starts a comparison, `/experiments/JOB_ID` follows it and shows its report, `/review` is blind review. A suite must be approved under `evaluation.suites`.

## Behavior

- A job is offline unless you choose paid, give a cap in USD and confirm the price revision. Without a price revision or a ready connection, only offline runs. Cells are meant to run with a cold cache.
- One submission has one `Idempotency-Key`: a double click or submitting again after a lost answer creates no second job until you change the form. The key is not kept across a page load.
- The job page reads the status, then its events. Reopening the address resumes it. Cancel stops further calls; held and unresolved amounts stay shown.
- The report shows the server's numbers, and why one is missing. An ineligible policy is marked as such however cheap. A cell has a trace link only if it sent a provider call, so offline cells have none.
- The export is JSON metadata from an allowlist of fields, with no prompt, answer or reviewer.
- Review shows the task, answer and rubric, never the variant, model, price or job. It needs `privacy.capture_content` and `server.capture_key_env`.

## Example

Choose `core`, `direct` and `brevity`, 1 repeat (44 cells), and start offline. The report says it measures no savings. With capture on, `/review` then lists the unscored answers.

## Failure response

A rejected input is marked in the form with its reason. If submitting gets no answer, submit again without changing anything. A lost connection is retried. An answer "with no stored text" cannot be reviewed: turn capture on and run again.
