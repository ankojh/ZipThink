"""R02.3: the held-out comparison of direct, the best fixed route, G02 and the
learned predictor, from frozen synthetic outcomes.

Run this file to print research/reports/test-learned-routing-against-fixed-
rules.md. `--measure` times the predictor on this machine and rewrites
fixtures/research/routing/timing.json. No model or provider is ever called.
"""

import json
import random
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from dataset import FIXTURES, flag_artifacts, g02_decisions, load, read, source_digest  # noqa: E402
from predictor import SEED, Replay, choose, fit, predict  # noqa: E402

ROUTES = ("direct", "input", "output", "both")
ARMS = ("direct", "fixed", "rules", "learned")
RESAMPLES = 2000
WINDOWS = ((90, 130, "days 90-129"), (130, 160, "days 130-159"), (160, 190, "days 160-189"))


def fallback(route, decision):
    """A fixed route where G02 allows it, else direct, else G02's choice."""
    for wanted in (route, "direct"):
        if wanted in decision["allowed"]:
            return wanted
    return decision["selected"]


def per_success(items):
    successes = sum(i["success"] for i in items)
    return sum(i["cost_nanos"] for i in items) / successes / 1000 if successes else None


def best_fixed(train, decisions, outcomes):
    """Chosen on the training rows alone: lowest cost per success."""
    def score(route):
        items = [outcomes[r["id"]][fallback(route, decisions[r["id"]])] for r in train if decisions[r["id"]]["allowed"]]
        return per_success(items) or float("inf")

    return min(ROUTES, key=lambda route: (score(route), route))


def percentile(values, q):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(q * len(ordered)))]


def measures(items):
    latency = [i["latency_ms"] for i in items]
    return {
        "success_rate": sum(i["success"] for i in items) / len(items),
        "cost_per_task_microusd": sum(i["cost_nanos"] for i in items) / len(items) / 1000,
        "cost_per_success_microusd": per_success(items),
        "latency_mean_ms": sum(latency) / len(latency),
        "latency_p95_ms": percentile(latency, 0.95),
    }


def paired(cases, arm, base, seed):
    """95% percentile bounds of arm minus base, resampling whole families."""
    families = {}
    for case in cases:
        families.setdefault(case["family"], []).append(case)
    names = sorted(families)
    draw = random.Random(seed)
    keys = ("success_rate", "cost_per_task_microusd", "cost_per_success_microusd", "latency_mean_ms")

    def delta(chosen):
        a, b = (measures([c["arms"][x]["outcome"] for c in chosen]) for x in (arm, base))
        return {k: None if a[k] is None or b[k] is None else a[k] - b[k] for k in keys}

    samples = [delta([c for name in draw.choices(names, k=len(names)) for c in families[name]]) for _ in range(RESAMPLES)]
    point = delta(cases)
    bounds = {}
    for key in keys:
        values = [s[key] for s in samples if s[key] is not None]
        known = point[key] is not None and values
        bounds[key] = [point[key], percentile(values, 0.025), percentile(values, 0.975)] if known else None
    return {"families": len(names), "bounds": bounds}


def arm_summary(cases, arm):
    items = [c["arms"][arm]["outcome"] for c in cases]
    failures = {}
    for item in items:
        if not item["success"]:
            failures[item["failure"]] = failures.get(item["failure"], 0) + 1
    missed, excess, both = 0, 0, 0
    for case in cases:
        item, best = case["arms"][arm]["outcome"], case["best"]
        missed += best is not None and not item["success"]
        if best is not None and item["success"]:
            both += 1
            excess += item["cost_nanos"] - best["cost_nanos"]
    return {
        **measures(items),
        "tasks": len(items),
        "successes": sum(i["success"] for i in items),
        "failures": dict(sorted(failures.items())),
        "regret_missed_successes": missed,
        "regret_excess_cost_microusd": excess / both / 1000 if both else None,
    }


def calibration(model, rows, decisions, outcomes):
    """Every held-out (case, allowed route) the model has a profile for."""
    points = []
    for row in rows:
        decision = decisions[row["id"]]
        if not decision["allowed"]:
            continue
        # A zero threshold returns every known route with its probability.
        ranked = predict(decision["allowed"], {**row["features"], "estimated_cost_nanos": decision["estimated_cost_nanos"]},
                         {**model, "threshold": 0.0})
        if isinstance(ranked, list):
            points += [(p, outcomes[row["id"]][route]["success"]) for route, p in ranked]
    bins = []
    for low, high in ((0.0, 0.25), (0.25, 0.5), (0.5, 0.75), (0.75, 0.9), (0.9, 1.01)):
        held = [(p, ok) for p, ok in points if low <= p < high]
        bins.append({
            "from": low, "to": min(high, 1.0), "count": len(held),
            "predicted": sum(p for p, _ in held) / len(held) if held else None,
            "observed": sum(ok for _, ok in held) / len(held) if held else None,
        })
    brier = sum((p - ok) ** 2 for p, ok in points) / len(points) if points else None
    return {"points": len(points), "brier": brier, "bins": bins}


def study(dataset=None, seed=SEED):
    dataset = dataset or load()
    decisions, outcomes = g02_decisions(), read("outcomes.json")["outcomes"]
    split = read("split.json")
    model = fit(dataset, split, decisions, outcomes, seed)
    train, test = dataset.partitions()
    fixed = best_fixed(train, decisions, outcomes)
    replay = Replay(decisions, outcomes)
    cases, refused, predictions = [], [], {}
    for row in test:
        decision = decisions[row["id"]]
        route, source, reason = choose(model, row, decision)
        predictions[row["id"]] = [route, source, reason]
        if route is None:
            refused.append(row["id"])
            continue
        chosen = {"direct": fallback("direct", decision), "fixed": fallback(fixed, decision),
                  "rules": decision["selected"], "learned": route}
        arms = {arm: {"route": chosen[arm], "outcome": replay.call(row["id"], chosen[arm])} for arm in ARMS}
        successful = [o for r, o in outcomes[row["id"]].items() if r in decision["allowed"] and o["success"]]
        cases.append({
            "id": row["id"], "family": row["family"], "day": row["day"], "workload": row["features"]["workload"],
            "source": source, "reason": reason, "arms": arms,
            "best": min(successful, key=lambda o: o["cost_nanos"]) if successful else None,
        })

    windows = []
    for low, high, name in WINDOWS:
        held = [c for c in cases if low <= c["day"] < high]
        if held:
            windows.append({
                "window": name, "tasks": len(held),
                "coverage": sum(c["source"] == "learned" for c in held) / len(held),
                **{arm: measures([c["arms"][arm]["outcome"] for c in held])["success_rate"] for arm in ARMS},
            })
    reasons = {}
    for case in cases:
        if case["reason"]:
            reasons[case["reason"]] = reasons.get(case["reason"], 0) + 1
    return {
        "provenance": {
            "seed": seed, "split_digest": split["digest"], "dataset_revision": dataset.revision,
            "model_revision": model["revision"], "g02_source_digest": source_digest(),
            "price_revisions": model["price_revisions"], "trained_on": len(train), "projects": model["projects"],
        },
        "best_fixed": fixed,
        "held_out": len(cases),
        "nothing_permitted": refused,
        "coverage": sum(c["source"] == "learned" for c in cases) / len(cases),
        "abstentions": dict(sorted(reasons.items())),
        "arms": {arm: arm_summary(cases, arm) for arm in ARMS},
        "paired": {base: paired(cases, "learned", base, seed) for base in ("rules", "fixed", "direct")},
        "calibration": calibration(model, test, decisions, outcomes),
        "windows": windows,
        "negative_cases": [
            {"id": c["id"], "workload": c["workload"], "day": c["day"], "learned": c["arms"]["learned"]["route"],
             "rules": c["arms"]["rules"]["route"], "rules_succeeded": c["arms"]["rules"]["outcome"]["success"],
             "failure": c["arms"]["learned"]["outcome"]["failure"]}
            for c in cases if not c["arms"]["learned"]["outcome"]["success"]
        ],
        "predictions": predictions,
        "calls": len(replay.calls),
        "model": model,
    }


def measure(repeats=200):
    """One timing of choose() on this machine; never part of a comparison."""
    data, decisions, outcomes = load(), g02_decisions(), read("outcomes.json")["outcomes"]
    model = fit(data, read("split.json"), decisions, outcomes)
    rows = data.partitions()[1]
    times = []
    for _ in range(repeats):
        for row in rows:
            start = time.perf_counter_ns()
            choose(model, row, decisions[row["id"]])
            times.append(time.perf_counter_ns() - start)
    return {
        "note": "One measurement, Python, one machine. G02's own time was not measured.",
        "calls": len(times), "median_us": round(percentile(times, 0.5) / 1000, 1),
        "p95_us": round(percentile(times, 0.95) / 1000, 1), "provider_calls": 0,
    }


def render(result, timing):
    def table(header, rows):
        lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
        return lines + ["| " + " | ".join(str(cell) for cell in row) + " |" for row in rows]

    def n(value, digits=3):
        return "unknown" if value is None else f"{value:.{digits}f}"

    arms, p = result["arms"], result["provenance"]
    names = {"direct": "direct", "fixed": f"best fixed ({result['best_fixed']})", "rules": "G02 rules", "learned": "learned"}
    flagged = load().withdraw(project=p["projects"][0])
    measured = (("success rate", "success_rate", 3), ("cost per task (µ$)", "cost_per_task_microusd", 0),
                ("cost per success (µ$)", "cost_per_success_microusd", 0), ("mean latency (ms)", "latency_mean_ms", 0),
                ("p95 latency (ms)", "latency_p95_ms", 0))
    lines = [
        "# Test learned routing against fixed rules",
        "",
        "**No model was called. Every outcome, price, cost and latency is synthetic, written by a seeded script with a "
        "hidden rule. These figures show that the method runs, not that learned routing helps. Nothing here is a reason "
        "to adopt it, and the runtime still selects by the fixed rules: nothing registers this predictor.**",
        "",
        "Generated; do not edit. Regenerate from the repository root:",
        "",
        "```sh",
        "python3 research/routing/evaluate.py > research/reports/test-learned-routing-against-fixed-rules.md",
        "```",
        "",
        "## Behavior",
        "",
        "- Features are the allowlist in `contracts/research/features.schema.json`; outcomes, later cost and content are refused by name.",
        "- Training is on earlier days; held-out rows share no project and no family with it. The split is frozen before fitting.",
        "- The `rules` arm is G02's real decision: `zipthink_planner::select` run on these cases and frozen in "
        "`fixtures/research/routing/g02.json`. A change to the planner, cases or prices makes the fixture stale and the study refuses it.",
        "- G02's hard filters run before the predictor and on its answer. It abstains to G02 on low confidence, an unseen profile or new prices.",
        "- Every other arm also uses only routes G02 allowed; `direct` or a fixed route falls back to direct, then G02.",
        "",
        "## Example",
        "",
        "`predict(['direct', 'input'], features, model)` returns `[('input', 0.93), ('direct', 0.95)]` (cheapest confident first) "
        "or `Abstain('low_confidence')`.",
        "",
        "## Failure response",
        "",
        "| Event | Result |",
        "| --- | --- |",
        "| Outcome, content or unlisted feature | Refused |",
        "| No route at or above the confidence threshold, or workload never trained | G02's decision |",
        "| Forbidden route recommended | G02's decision; the route is not called |",
        "| Price revision differs from the frozen G02 decision | Refused; with a fresh decision, the old model abstains |",
        "| Consent withdrawn | Rows leave, new dataset revision, models fitted on them flagged and abstaining |",
        "",
        "## Results (synthetic, held out)",
        "",
        f"{result['held_out']} tasks; {len(result['nothing_permitted'])} more had no permitted route and nothing was sent. "
        f"Coverage (predictor decided): {n(result['coverage'])}. Abstained: "
        + (", ".join(f"{k} {v}" for k, v in result["abstentions"].items()) or "never") + ".",
        "",
        *table(["", *names.values()], [
            [label, *[n(arms[a][key], digits) for a in ARMS]] for label, key, digits in measured
        ] + [
            ["successes", *[arms[a]["successes"] for a in ARMS]],
            ["regret: missed successes", *[arms[a]["regret_missed_successes"] for a in ARMS]],
            ["regret: excess cost per shared success (µ$)", *[n(arms[a]["regret_excess_cost_microusd"], 0) for a in ARMS]],
            ["failures", *[", ".join(f"{k} {v}" for k, v in arms[a]["failures"].items()) or "none" for a in ARMS]],
        ]),
        "",
        "Regret is against the cheapest successful route G02 allowed for the same task, known only afterwards.",
        "",
        "### Paired bounds: learned minus each baseline",
        "",
        f"95% percentile bootstrap over {result['paired']['rules']['families']} held-out families. "
        "So few families make the bounds rough.",
        "",
        *table(["measure", *[f"vs {names[b]}" for b in result["paired"]]], [
            [label, *[
                "unknown" if found["bounds"][key] is None else
                "{} [{}, {}]".format(*[n(v, digits) for v in found["bounds"][key]])
                for found in result["paired"].values()]]
            for label, key, digits in measured[:4]
        ]),
        "",
        "## Calibration",
        "",
        f"{result['calibration']['points']} held-out (task, allowed route) pairs; Brier score {n(result['calibration']['brier'])}.",
        "",
        *table(["predicted range", "pairs", "mean predicted", "observed"], [
            [f"{b['from']:.2f}-{b['to']:.2f}", b["count"], n(b["predicted"]), n(b["observed"])] for b in result["calibration"]["bins"]
        ]),
        "",
        "## Drift",
        "",
        "Success rate by time window. The synthetic rule makes compressed log triage worse in the last one.",
        "",
        *table(["window", "tasks", "coverage", *names.values()], [
            [w["window"], w["tasks"], n(w["coverage"]), *[n(w[a]) for a in ARMS]] for w in result["windows"]
        ]),
        "",
        "## Negative results and cases",
        "",
        f"- The learned arm succeeded on {arms['learned']['successes']} of {result['held_out']} tasks, "
        f"`direct` on {arms['direct']['successes']}. It is cheaper than direct and much less often right.",
        f"- Its gain over G02 is {arms['learned']['successes'] - arms['rules']['successes']} task(s), "
        "and its paired success bound reaches zero." if result["paired"]["rules"]["bounds"]["success_rate"][1] <= 0 else
        f"- Its gain over G02 is {arms['learned']['successes'] - arms['rules']['successes']} task(s), on rough bounds.",
        "- Calibration is poor below 0.50: those routes succeeded far more often than predicted.",
        "",
        "Every held-out failure of the learned arm:",
        "",
        *table(["case", "workload", "day", "learned", "G02", "G02 succeeded", "failure"], [
            [c["id"], c["workload"], c["day"], c["learned"], c["rules"], "yes" if c["rules_succeeded"] else "no", c["failure"]]
            for c in result["negative_cases"]
        ]),
        "",
        "## Inference time and cost",
        "",
        f"Median {timing['median_us']} µs, p95 {timing['p95_us']} µs over {timing['calls']} choices. {timing['note']} "
        "The predictor makes no provider call; its local CPU time is not priced. Refresh with `--measure`.",
        "",
        "## Provenance and withdrawal",
        "",
        f"- Seed {p['seed']}; {p['trained_on']} training rows from {', '.join(p['projects'])}; price revision {', '.join(p['price_revisions'])}.",
        f"- Split digest `{p['split_digest']}`",
        f"- Dataset revision `{p['dataset_revision']}`",
        f"- Model revision `{p['model_revision']}`",
        f"- G02 source digest `{p['g02_source_digest']}`",
        f"- Withdrawing {p['projects'][0]} gives dataset revision `{flagged.revision[:16]}…`, and this model is "
        f"{'flagged for retraining' if flag_artifacts([dict(result['model'])], flagged) else 'not affected'}.",
        "",
        "## How the G02 fixture was made",
        "",
        "`research/routing/freeze_g02.rs` (steps in its header; not part of the Cargo workspace) reads `cases.json` and "
        "`rates.json`, builds five "
        "candidates per case (`direct`; `input` with a helper reading the input and the main model 2/5 of it; `output` with "
        "200 main tokens and a renderer; `both`; `outsider`, an `input` whose helper is on a disallowed connection), runs "
        "`estimate` with certain stage probability and fixed output tokens, then `select` with `Purpose::Comparison`, "
        "`strategy: adaptive` and the case's spend cap. `allowed` is every route with no permission or limit reason. "
        "Supported capability resolutions were assumed.",
        "",
        "## Not verified",
        "",
        "- No real outcome, price, usage or latency, and no consent from a real team.",
        "- The hidden rule depends on the same facts the predictor reads, which flatters it.",
        "- Only G02's selection is real; its estimator ran on invented sizes and prices.",
        "- The freeze program is not compiled by any check, so a planner API change can break it unnoticed until the next freeze.",
    ]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    if "--measure" in sys.argv:
        (FIXTURES / "timing.json").write_text(json.dumps(measure(), indent=1) + "\n", encoding="utf-8")
    else:
        sys.stdout.write(render(study(), read("timing.json")))
