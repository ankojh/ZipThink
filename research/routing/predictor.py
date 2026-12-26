"""R02.2: a small logistic model per route, in plain Python, behind G02's hard
filters. It only chooses among routes G02 found eligible, it is checked against
them again on its answer, and whenever it abstains G02's own decision stands.
"""

import math
import random

from dataset import Refused, digest, features, split_of

SEED = 2
THRESHOLD = 0.75
STEPS, RATE, DECAY = 1500, 0.5, 0.01


class Abstain:
    def __init__(self, reason):
        self.reason = reason


def vector(f, workloads):
    size = math.log2(max(f["input_bytes"], 1)) / 16
    large = float(f["input_bytes"] >= 20_000)
    seen = [float(f["workload"] == w) for w in workloads]
    return [1.0, size, large, float(f["stream"]), *seen, *[x * size for x in seen], *[x * large for x in seen]]


def probability(weights, x):
    z = sum(w * v for w, v in zip(weights, x))
    return 1 / (1 + math.exp(-max(-30.0, min(30.0, z))))


def fit_one(xs, ys, seed):
    start = random.Random(seed)
    weights = [start.uniform(-0.01, 0.01) for _ in xs[0]]
    for _ in range(STEPS):
        gradient = [DECAY * w for w in weights]
        for x, y in zip(xs, ys):
            error = (probability(weights, x) - y) / len(xs)
            for i, v in enumerate(x):
                gradient[i] += error * v
        weights = [w - RATE * g for w, g in zip(weights, gradient)]
    return weights


def fit(dataset, frozen_split, decisions, outcomes, seed=SEED):
    """Fits on the training partition, and only if the split is the frozen one."""
    if split_of(dataset)["digest"] != frozen_split["digest"]:
        raise Refused("split_not_frozen")
    train, _ = dataset.partitions()
    workloads = sorted({r["features"]["workload"] for r in train})
    examples = {}
    for row in train:
        f = features(row, decisions[row["id"]])
        for route in f["eligible_routes"]:
            examples.setdefault(route, []).append((f, outcomes[row["id"]][route]["success"]))
    weights, profiles = {}, set()
    for route, seen in sorted(examples.items()):
        weights[route] = fit_one([vector(f, workloads) for f, _ in seen], [float(y) for _, y in seen], seed)
        profiles |= {(f["workload"], f["main_model"], f["helper_model"], route) for f, _ in seen}
    model = {
        "workloads": workloads,
        "weights": weights,
        "profiles": sorted(profiles),
        "price_revisions": sorted({r["features"]["price_revision"] for r in train}),
        "seed": seed,
        "threshold": THRESHOLD,
        "split_digest": frozen_split["digest"],
        "dataset_revision": dataset.revision,
        "trained_on": [r["id"] for r in train],
        "projects": sorted({r["project"] for r in train}),
        "retrain_required": False,
    }
    # Rounded, so that a libm that differs in the last bit names the same model.
    rounded = {route: [round(w, 9) for w in row] for route, row in model["weights"].items()}
    model["revision"] = digest({"weights": rounded, "split_digest": model["split_digest"], "seed": seed})
    return model


def predict(eligible_routes, f, model):
    """RankedRoutes, cheapest estimate first among the confident, or Abstain."""
    if model["retrain_required"]:
        return Abstain("retrain_required")
    if f["price_revision"] not in model["price_revisions"]:
        return Abstain("stale_price")
    profiles = {tuple(p) for p in model["profiles"]}
    known = [r for r in eligible_routes if (f["workload"], f["main_model"], f["helper_model"], r) in profiles]
    if not known:
        return Abstain("unseen_profile")
    x = vector(f, model["workloads"])
    scored = [(route, probability(model["weights"][route], x)) for route in known]
    confident = [(route, p) for route, p in scored if p >= model["threshold"]]
    costs = f["estimated_cost_nanos"]
    confident = [(route, p) for route, p in confident if costs[route] is not None]
    if not confident:
        return Abstain("low_confidence")
    return sorted(confident, key=lambda item: (costs[item[0]], item[0]))


def choose(model, row, decision, predictor=predict):
    """(route, "learned" or "rules", why the rules decided). The route is None
    when G02 permits nothing, and then nothing is predicted either."""
    if row["features"]["price_revision"] != decision["rate_version"]:
        raise Refused("stale_price", row["id"])
    allowed = decision["allowed"]
    if not allowed:
        return None, "rules", "no_eligible_route"
    ranked = predictor(list(allowed), features(row, decision), model)
    if isinstance(ranked, Abstain):
        return decision["selected"], "rules", ranked.reason
    answer = ranked[0][0]
    if answer not in allowed:
        return decision["selected"], "rules", "forbidden_recommendation"
    return answer, "learned", None


class Replay:
    """The only way to a route's outcome, and it refuses what G02 did not allow."""

    def __init__(self, decisions, outcomes):
        self.decisions, self.outcomes, self.calls = decisions, outcomes, []

    def call(self, case, route):
        if route not in self.decisions[case]["allowed"]:
            raise Refused("forbidden_route", route)
        self.calls.append((case, route))
        return self.outcomes[case][route]
