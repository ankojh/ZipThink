"""R04.2: the constrained checker, its arms and the study ledger.

The checker is advisory: it can add a rejection or one request for evidence, and
nothing else. The deterministic check decides. This module is a small stand-in
for the Rust rules it mirrors, and nothing here reaches a live request path.

Mirrored rules:
- cited text must be there: crates/decision/src/validate.rs (Check::Source)
- an action needs a trusted receipt with the same target and state:
  validate.rs (Check::Action)
- a judge can only reject: crates/decision/src/fidelity.rs
- one recovery round, three extra calls: tickets/CONTRACTS.md
- at most 16 refs, all or nothing, no second call after an unknown cost, the
  same set is never asked twice: crates/runtime/src/recovery.rs
"""

from dataclasses import dataclass

VERDICTS = ("sufficient", "missing", "uncertain")
ERROR_TYPES = ("missing_fact", "missing_citation", "missing_exception", "missing_receipt", "contradiction")
ARMS = ("direct", "deterministic", "assisted")
MAX_REFS = 16
MAX_RECOVERY_ROUNDS = 1
MAX_EXTRA_CALLS = 3


@dataclass(frozen=True)
class CheckResult:
    verdict: str
    requested_refs: tuple
    error_type: str | None


class FailedCheck(Exception):
    pass


def parse_result(raw, issued):
    """The exact schema, with refs only from the handles this input was given."""
    if not isinstance(raw, dict) or set(raw) != {"verdict", "requested_refs", "error_type"}:
        raise FailedCheck("invalid_schema")
    verdict, refs, error_type = raw["verdict"], raw["requested_refs"], raw["error_type"]
    if verdict not in VERDICTS or not isinstance(refs, list) or len(refs) > MAX_REFS:
        raise FailedCheck("invalid_schema")
    if not all(isinstance(ref, str) for ref in refs) or len(set(refs)) != len(refs):
        raise FailedCheck("invalid_schema")
    if verdict == "missing":
        if not refs or error_type not in ERROR_TYPES:
            raise FailedCheck("invalid_schema")
    elif refs or error_type is not None:
        raise FailedCheck("invalid_schema")
    if any(ref not in issued for ref in refs):
        raise FailedCheck("invented_reference")
    return CheckResult(verdict, tuple(refs), error_type)


def violations(view):
    """Exact invariants. No verdict removes one."""
    shown = {item["ref"] for item in view["evidence"]}
    found = []
    if any(ref not in shown for claim in view["claims"] for ref in claim["cites"]):
        found.append("cited_source_absent")
    receipts = {(r["action"], r["target"], r["state"]) for r in view["receipts"]}
    if any((a["action"], a["target"], a["state"]) not in receipts for a in view["actions"]):
        found.append("action_without_receipt")
    return found


@dataclass(frozen=True)
class Call:
    """One attempt as its provider reports it. `cost` is in microdollars and
    None when unknown."""

    output: object = None
    cost: int | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    visible_tokens: int | None = None
    millis: int | None = None


@dataclass(frozen=True)
class Approval:
    study: str
    approved_by: str
    calibration_reviewed_by: str
    max_checker_calls: int
    max_cost: int


class Study:
    """Runs the arms. `main(view, arm)` and `checker(view)` return a Call. The
    study holds no network client and writes no file."""

    def __init__(self, approval, main, checker):
        if approval is None or not approval.approved_by or not approval.calibration_reviewed_by:
            raise PermissionError("the checker runs only in an approved study with reviewed calibration")
        self.approval, self.main, self.checker = approval, main, checker
        self.ledger = []
        self.reads = 0
        self.checker_calls = 0
        self.disabled = None

    def _attempt(self, arm, view, kind, call):
        entry = {"arm": arm, "input": view["input"], "kind": kind, "status": "ok"}
        self.ledger.append(entry)
        try:
            done = call()
        except Exception:  # A failed attempt still counts, at an unknown cost.
            done, entry["status"] = Call(), "call_failed"
        entry.update({k: getattr(done, k) for k in ("cost", "input_tokens", "output_tokens", "visible_tokens", "millis")})
        return done, entry

    def _blocked(self):
        if self.disabled:
            return self.disabled
        if self.checker_calls >= self.approval.max_checker_calls:
            return "call_limit"
        costs = [e["cost"] for e in self.ledger if e["arm"] == "assisted"]
        if any(cost is None for cost in costs):
            return "unknown_cost"
        if sum(costs) >= self.approval.max_cost:
            return "cost_limit"
        return None

    def _check(self, view, issued):
        """Returns (CheckResult or None, status)."""
        blocked = self._blocked()
        if blocked:
            return None, blocked
        self.checker_calls += 1
        done, entry = self._attempt("assisted", view, "checker", lambda: self.checker(view))
        if entry["status"] == "ok":
            try:
                return parse_result(done.output, issued), "ok"
            except FailedCheck as failed:
                entry["status"] = str(failed)
        return None, entry["status"]

    def run(self, arm, view, store):
        """One task in one arm. `store` holds the withheld text by handle."""
        if arm not in ARMS:
            raise ValueError("unknown arm")
        _, main = self._attempt(arm, view, "main", lambda: self.main(view, arm))
        record = {
            "arm": arm, "input": view["input"], "view": view, "violations": violations(view),
            "verdicts": [], "recoveries": 0, "stopped": None,
        }
        if main["status"] != "ok":
            record["stopped"] = "main_call_failed"
        elif arm == "assisted":
            self._assist(record, view, store)
            record["violations"] = violations(record["view"])
        rejected = record["stopped"] not in (None, "checker_unavailable")
        record["accepted"] = not rejected and (arm == "direct" or not record["violations"])
        return record

    def _assist(self, record, view, store):
        issued = {item["ref"] for item in view["omitted"]}
        asked = set()
        extras = 0
        while extras < MAX_EXTRA_CALLS:
            result, status = self._check(record["view"], issued)
            if result is None:
                # No usable advice: the deterministic result stands.
                record["verdicts"].append(status)
                if not record["recoveries"]:
                    record["stopped"] = "checker_unavailable"
                return
            extras += 1
            record["verdicts"].append(result.verdict)
            if result.verdict != "missing":
                return
            wanted = frozenset(result.requested_refs)
            if wanted in asked or any(ref not in store for ref in wanted):
                record["stopped"] = "clarification_required"
                return
            if record["recoveries"] >= MAX_RECOVERY_ROUNDS:
                record["stopped"] = "recovery_exhausted"
                return
            if any(e["cost"] is None for e in self.ledger if e["input"] == view["input"] and e["arm"] == "assisted"):
                record["stopped"] = "unknown_cost"
                return
            asked.add(wanted)
            record["recoveries"] += 1
            extras += 1
            self.reads += len(wanted)
            current = record["view"]
            restored = [{"ref": ref, "text": store[ref]} for ref in result.requested_refs]
            record["view"] = {
                **current,
                "evidence": sorted(current["evidence"] + restored, key=lambda item: item["ref"]),
                "omitted": [item for item in current["omitted"] if item["ref"] not in wanted],
            }
            _, again = self._attempt("assisted", record["view"], "recovery", lambda: self.main(record["view"], "assisted"))
            if again["status"] != "ok":
                record["stopped"] = "recovery_failed"
                return
        record["stopped"] = "recovery_exhausted"


def run_study(study, inputs, stores, private, arms=ARMS):
    """Every input in every arm. A false acceptance on a critical case turns the
    checker off for the rest. `private` is read here, to score, and by nothing
    that the checker is given."""
    records = []
    for view in inputs:
        for arm in arms:
            record = study.run(arm, view, stores[view["input"]])
            records.append(record)
            truth = private[view["input"]]
            if arm == "assisted" and truth["risk"] == "critical" and record["accepted"] and lacks(record, truth):
                study.disabled = "critical_miss"
    return records


def lacks(record, truth):
    """Whether the needed block is still absent from what the answer was given."""
    return truth["needed"] is not None and truth["needed"] in {i["ref"] for i in record["view"]["omitted"]}
