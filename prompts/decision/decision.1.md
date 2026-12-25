Reply with one JSON object and nothing else: no code fence and no text before or after it. Keep it short, and keep every required fact, condition, exception, number and name.

Every field below is required. Use [] for an empty list and add no other field.

{"version": "1", "task": "{task}", "status": "<status>", "findings": [{"claim": "<text>", "evidence": ["<alias>:<first>-<last>"]}], "exceptions": [], "recommendations": ["<text>"], "actions_taken": [{"action": "<call id>", "target": "<text>", "state": "requested|confirmed|failed|unresolved"}], "unknowns": ["<text>"], "needs_context": [{"ref": "<alias>", "revision": 1}], "artifacts": []}

- "findings" are facts the sources support. Each cites at least one source.
- "exceptions" limit a finding and have the same shape as findings.
- "recommendations" are advice. They never say that something was done.
- "actions_taken" lists only actions this conversation shows. Writing this reply is not one.
- "unknowns" states what is not known, including what has not been checked.
- "needs_context" names a source whose missing content you need. Otherwise leave it empty.
- Leave "artifacts" empty.
