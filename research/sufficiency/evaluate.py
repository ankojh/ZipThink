"""R04.3: what the checker adds, from a study's records and ledger.

Run this file to print research/reports/test-whether-a-smaller-model-can-detect-
missing-evidence.md from the frozen synthetic observations. No model is called.
"""

import json
import sys
from fractions import Fraction
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from checker import ARMS, Approval, Call, Study, lacks, run_study  # noqa: E402
from omissions import generate, load_case_set, opaque, require_disjoint  # noqa: E402

FIXTURES = Path(__file__).resolve().parents[2] / "fixtures" / "research" / "omissions"
COST_GOAL = Fraction(1, 2)
VISIBLE_GOAL = Fraction(4, 5)


def ratio(numerator, denominator, reason):
    if numerator is None or denominator is None:
        return {"value": None, "reason": "unknown"}
    if not denominator:
        return {"value": None, "reason": reason}
    return {"value": f"{float(Fraction(numerator) / Fraction(denominator)):.4f}", "reason": None}


def total(entries, field):
    values = [entry[field] for entry in entries]
    return None if any(value is None for value in values) else sum(values)


def delay(records, entries):
    """Median and nearest-rank p95 of the time per task, as D06 does."""
    times, unknown = [], 0
    for record in records:
        value = total([e for e in entries if e["input"] == record["input"]], "millis")
        if value is None:
            unknown += 1
        else:
            times.append(value)
    times.sort()
    n = len(times)
    return {
        "median_ms": (times[(n - 1) // 2] + times[n // 2]) / 2 if n else None,
        "p95_ms": times[(95 * n + 99) // 100 - 1] if n else None,
        "unknown": unknown,
    }


def arm_totals(records, entries, private):
    outcome = [(r, lacks(r, private[r["input"]])) for r in records]
    successes = sum(r["accepted"] and not missing for r, missing in outcome)
    complete = sum(not missing for _, missing in outcome)
    cost = total(entries, "cost")
    main = [e for e in entries if e["kind"] != "checker"]
    return {
        "tasks": len(records),
        "successes": successes,
        "false_acceptance": sum(r["accepted"] and missing for r, missing in outcome),
        "false_acceptance_rate": ratio(sum(r["accepted"] and m for r, m in outcome), len(records) - complete, "no_incomplete_task"),
        "false_rejection": sum(not r["accepted"] and not missing for r, missing in outcome),
        "false_rejection_rate": ratio(sum(not r["accepted"] and not m for r, m in outcome), complete, "no_complete_task"),
        "recoveries": sum(r["recoveries"] for r in records),
        "unnecessary_recovery": sum(r["recoveries"] for r in records if private[r["input"]]["needed"] is None),
        "attempts": len(entries),
        "failed_attempts": sum(e["status"] != "ok" for e in entries),
        "input_tokens": total(entries, "input_tokens"),
        "output_tokens": total(entries, "output_tokens"),
        "visible_main_output_tokens": total(main, "visible_tokens"),
        "total_cost_microusd": cost,
        "repair_cost_microusd": total([e for e in entries if e["kind"] == "recovery"], "cost"),
        "cost_per_success_microusd": ratio(cost, successes, "no_success"),
        "delay": delay(records, entries),
    }


def goals(candidate, direct):
    """The two stretch goals, apart. Neither is a promotion."""
    def per_success(arm):
        cost, successes = arm["total_cost_microusd"], arm["successes"]
        return None if cost is None or not successes else Fraction(cost, successes)

    def reduction(new, old, goal):
        if new is None or not old:
            return {"reduction": None, "met": None}
        value = 1 - Fraction(new) / Fraction(old)
        return {"reduction": f"{float(value):.4f}", "met": value >= goal}

    return {
        "cost_per_success_50": reduction(per_success(candidate), per_success(direct), COST_GOAL),
        "visible_main_output_80": reduction(
            candidate["visible_main_output_tokens"], direct["visible_main_output_tokens"], VISIBLE_GOAL
        ),
    }


def confusion(records, private):
    """The checker's first answer. Positive means evidence is missing."""
    counts = {"true_missing": 0, "false_missing": 0, "true_sufficient": 0, "false_sufficient": 0,
              "uncertain": 0, "failed": 0, "not_called": 0}
    for record in records:
        missing = private[record["input"]]["needed"] is not None
        first = record["verdicts"][0] if record["verdicts"] else "not_called"
        if first == "missing":
            counts["true_missing" if missing else "false_missing"] += 1
        elif first == "sufficient":
            counts["false_sufficient" if missing else "true_sufficient"] += 1
        elif first == "uncertain":
            counts["uncertain"] += 1
        elif first in ("call_failed", "invalid_schema", "invented_reference"):
            counts["failed"] += 1
        else:
            counts["not_called"] += 1
    called = len(records) - counts["not_called"]
    counts["uncertainty_rate"] = ratio(counts["uncertain"], called, "no_checker_call")
    # Calibration: how often each confident verdict was right.
    for verdict in ("missing", "sufficient"):
        right, wrong = counts[f"true_{verdict}"], counts[f"false_{verdict}"]
        counts[f"{verdict}_precision"] = ratio(right, right + wrong, "verdict_never_given")
    return counts


def section(records, ledger, private):
    ids = {r["input"] for r in records}
    arms, by_arm = {}, {}
    for arm in ARMS:
        chosen = [r for r in records if r["arm"] == arm]
        if chosen:
            entries = [e for e in ledger if e["arm"] == arm and e["input"] in ids]
            arms[arm] = arm_totals(chosen, entries, private)
            by_arm[arm] = {r["input"]: (r, total([e for e in entries if e["input"] == r["input"]], "cost")) for r in chosen}
    out = {"arms": arms}
    if "assisted" in arms:
        out["checker"] = confusion([r for r in records if r["arm"] == "assisted"], private)
        paired = {}
        for base in ("direct", "deterministic"):
            if base not in by_arm:
                continue
            pairs = [(by_arm["assisted"][i], by_arm[base][i]) for i in sorted(by_arm["assisted"]) if i in by_arm[base]]
            costs = [None if a[1] is None or b[1] is None else a[1] - b[1] for a, b in pairs]
            success = lambda item: item[0]["accepted"] and not lacks(item[0], private[item[0]["input"]])
            paired[base] = {
                "pairs": len(pairs),
                "cost_delta_microusd": None if None in costs else sum(costs),
                "gained_successes": sum(success(a) and not success(b) for a, b in pairs),
                "lost_successes": sum(success(b) and not success(a) for a, b in pairs),
            }
        out["paired"] = paired
        if "direct" in arms:
            out["goals"] = goals(arms["assisted"], arms["direct"])
    return out


def report(records, ledger, private):
    groups = {}
    for field in ("risk", "workload"):
        groups[f"by_{field}"] = {
            value: section([r for r in records if private[r["input"]][field] == value], ledger, private)
            for value in sorted({t[field] for t in private.values()})
        }
    return {**section(records, ledger, private), **groups, "promotion_evidence": False}


def blind_sample(records, seed, size=5):
    """Tasks where the arms disagree, with nothing that says which arm or what
    was withheld. Returns (items for the reviewer, private key)."""
    accepted = {(r["input"], r["arm"]): r for r in records}
    differing = [
        r for (input_id, arm), r in accepted.items()
        if arm == "assisted" and (input_id, "deterministic") in accepted
        and r["accepted"] != accepted[input_id, "deterministic"]["accepted"]
    ]
    items, key = [], {}
    for record in sorted(differing, key=lambda r: opaque(seed, r["input"]))[:size]:
        review_id = "rv_" + opaque(seed, "review", record["input"])[:16]
        view = accepted[record["input"], "deterministic"]["view"]
        items.append({"review": review_id, **{k: view[k] for k in ("question", "claims", "actions", "evidence", "receipts")}})
        key[review_id] = record["input"]
    return items, key


def frozen():
    """The committed study, replayed from its synthetic observations."""
    calibration = load_case_set(FIXTURES / "calibration.json")
    study_set = load_case_set(FIXTURES / "study.json")
    require_disjoint(calibration, study_set)
    observed = load_case_set(FIXTURES / "observations.json")
    inputs, stores, private = [], {}, {}
    for case in study_set["cases"]:
        made = generate(case, study_set["seed"])
        inputs += made[0]
        stores.update(made[1])
        private.update(made[2])
    inputs.sort(key=lambda view: view["input"])
    answers = {key: list(value) for key, value in observed["checker"].items()}

    def checker(view):
        output = answers[view["input"]].pop(0)
        return Call(output, **observed["checker_usage"])

    def main(view, arm):
        return Call(**observed["main_usage"])

    # The reviewer name is a label of this synthetic replay, not a person.
    approval = Approval("r04-synthetic", "synthetic-replay", "synthetic-replay", 30, 100_000)
    study = Study(approval, main, checker)
    records = run_study(study, inputs, stores, private)
    return study, records, private


def render(study, records, private):
    result = report(records, study.ledger, private)
    arms = result["arms"]

    def table(header, rows):
        lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
        return lines + ["| " + " | ".join(str(cell) for cell in row) + " |" for row in rows]

    def shown(value):
        if isinstance(value, dict):
            return value["value"] if value["value"] is not None else value["reason"]
        return "unknown" if value is None else value

    arm_rows = [
        (name.replace("_", " "), name) for name in
        ("tasks", "successes", "false_acceptance", "false_rejection", "recoveries", "unnecessary_recovery",
         "attempts", "failed_attempts", "input_tokens", "output_tokens", "visible_main_output_tokens",
         "total_cost_microusd", "repair_cost_microusd", "cost_per_success_microusd")
    ]
    lines = [
        "# Test whether a smaller model can detect missing evidence",
        "",
        "**No model was called. Every verdict, token count, price and time below is synthetic, written by hand to "
        "exercise the method. These figures prove nothing about whether a real smaller model can do this.**",
        "",
        "Generated; do not edit. Regenerate from the repository root:",
        "",
        "```sh",
        "python3 research/sufficiency/evaluate.py > research/reports/test-whether-a-smaller-model-can-detect-missing-evidence.md",
        "```",
        "",
        "## Behavior",
        "",
        "- Each case gives one control and four variants, each withholding one fact, citation, exception or action "
        "receipt. The mutation map is never given to the checker.",
        "- `direct` accepts every answer. `deterministic` rejects a dangling citation or an action without its receipt. "
        "`assisted` adds the checker, which can only reject or ask once for withheld text.",
        "- Checker output is exactly `CheckResult {verdict, requested_refs, error_type}`; refs must be handles that input was given.",
        "- The deterministic rules are a small Python stand-in for `validate.rs`, `fidelity.rs` and `recovery.rs`. "
        "Nothing here runs in the gateway or changes a threshold or promotion record.",
        "",
        "## Example",
        "",
        "```json",
        '{"verdict": "missing", "requested_refs": ["src_<64 hex digits>"], "error_type": "missing_exception"}',
        "```",
        "",
        "## Failure response",
        "",
        "| Event | Result |",
        "| --- | --- |",
        "| Wrong schema, invented or foreign ref, call error | Failed check, no read, the deterministic result stands |",
        "| Asked again for the same text, or a receipt | `clarification_required`, answer rejected |",
        "| Asked for more after one recovery | `recovery_exhausted`, answer rejected |",
        "| Unknown cost, call or cost limit | No further checker call; unknown totals stay unknown |",
        "| False acceptance on a critical case | Checker off for the rest of the study |",
        "",
        "## Results (synthetic)",
        "",
        f"Checker calls: {study.checker_calls} of {study.approval.max_checker_calls} allowed. "
        f"Turned off: {study.disabled or 'no'}. Times are sums of attempt times per task.",
        "",
        *table(["", *ARMS], [[label, *[shown(arms[a][key]) for a in ARMS]] for label, key in arm_rows]),
        "",
        *table(["delay per task", *ARMS], [[k, *[shown(arms[a]["delay"][k]) for a in ARMS]] for k in ("median_ms", "p95_ms", "unknown")]),
        "",
        "### Checker confusion and paired results by risk class and workload",
        "",
    ]
    checks = ("true_missing", "false_missing", "true_sufficient", "false_sufficient", "uncertain", "failed", "not_called")
    groups = [("all", result)]
    groups += [(f"risk {k}", v) for k, v in result["by_risk"].items()]
    groups += [(f"workload {k}", v) for k, v in result["by_workload"].items()]
    lines += table(["group", *[c.replace("_", " ") for c in checks], "uncertainty rate", "missing precision", "sufficient precision"],
                   [[name, *[g["checker"][c] for c in checks],
                     *[shown(g["checker"][k]) for k in ("uncertainty_rate", "missing_precision", "sufficient_precision")]]
                    for name, g in groups])
    lines += [
        "",
        "Paired against `deterministic`, per group. Successes are accepted answers that lacked nothing.",
        "",
        *table(["group", "pairs", "gained", "lost", "cost delta (µ$)", "cost per success: deterministic", "assisted"],
               [[name, p["pairs"], p["gained_successes"], p["lost_successes"], shown(p["cost_delta_microusd"]),
                 shown(g["arms"]["deterministic"]["cost_per_success_microusd"]),
                 shown(g["arms"]["assisted"]["cost_per_success_microusd"])]
                for name, g in groups for p in [g["paired"]["deterministic"]]]),
        "",
        "## Stretch goals (not promotion)",
        "",
        "`assisted` against `direct`. A negative reduction is an increase.",
        "",
        *table(["group", "cost per success reduction (goal 0.50)", "met", "visible main-output reduction (goal 0.80)", "met"],
               [[name, shown(c["reduction"]), shown(c["met"]), shown(v["reduction"]), shown(v["met"])]
                for name, g in groups for c, v in [(g["goals"]["cost_per_success_50"], g["goals"]["visible_main_output_80"])]]),
        "",
        "## Blind disagreement sample",
        "",
        f"{len(blind_sample(records, 'r04')[0])} item(s) drawn by `blind_sample`. No person has reviewed them.",
        "",
        "## Not verified",
        "",
        "- No real checker, provider usage, price or latency.",
        "- The calibration set is disjoint by ID and content, but unreviewed and unused: a hand-written stand-in has nothing to calibrate.",
        "- Three invented cases are too few for intervals or any conclusion; none are computed.",
        "- The Rust rules are mirrored, not called.",
    ]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    sys.stdout.write(render(*frozen()))
