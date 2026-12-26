"""Replay the matched long sessions and report aggregates. Offline, no model calls.

    python3 -m research.memory.trial                 # run, then report
    python3 -m research.memory.trial --save FILE     # also keep the aggregate observations
    python3 -m research.memory.trial --replay FILE   # report from saved observations

Answers come from strategies.answer, a deterministic stand-in and not a model.
"""

import argparse
import hashlib
import json
import platform
import sys
import tempfile
import time
from pathlib import Path

from .store import CrossProjectRead, Reader, Study
from .strategies import ARMS, answer

ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "fixtures/research/sessions/long.json"
ISSUER = "study-idp"


def run(directory, fixture=FIXTURE, timer=time.perf_counter_ns):
    """Run every case in a fresh study, purge it, and return content-free observations."""
    spec = json.loads(Path(fixture).read_text(encoding="utf-8"))
    observations = []
    for depth in spec["depths"]:
        for case in spec["cases"]:
            clock = [0]
            study = Study(Path(directory), now=lambda: clock[0], durable=False)
            try:
                observations += _case(study, clock, case, depth, timer)
            finally:
                study.purge()
    return observations


def _case(study, clock, case, depth, timer):
    refs = {}

    def who(step):
        reader = Reader(ISSUER, step.get("project", "alpha"), step.get("author", "ana"), step.get("session", "s1"))
        study.admit(reader.issuer, reader.project, reader.principal)
        return reader

    for step in case["steps"]:
        clock[0] += 1
        op = step["op"]
        if op == "consent":
            study.consent(who(step))
        elif op == "record":
            refs[step["id"]] = study.record(
                who(step), step["topic"], step["value"], step["text"], step.get("expiry", 10_000),
                corrects=refs.get(step.get("corrects")),
            )
        elif op == "approve":
            study.approve(who(step), refs[step["id"]], 10_000)
        elif op == "withdraw":
            study.withdraw(who(step), refs[step["id"]])
        elif op == "filler":
            for turn in range(depth):
                study.record(who(step), f"filler-{turn}", "none", f"Unrelated working note {turn}.", 10_000)
        elif op == "wait":
            clock[0] = step["until"]
        else:
            raise ValueError("unknown step " + op)

    ask = case["ask"]
    reader = who(ask)
    expected = case["expect"]
    storage = _storage(study)
    observations = []
    for name, arm in ARMS.items():
        start = timer()
        items = arm(study, reader, ask["topic"])
        elapsed = timer() - start
        got = answer(items, ask["topic"])
        if expected is None:
            outcome = "success" if got.value is None else "false_recall"
        elif got.value is None:
            outcome = "missed_evidence"
        elif (got.value, got.cites) == (expected["value"], refs[expected["cites"]]):
            outcome = "success"
        else:
            outcome = "false_recall"
        observations.append({
            "arm": name,
            "case": case["name"],
            "depth": depth,
            "outcome": outcome,
            "retrieved_bytes": sum(len(item.text.encode()) for item in items),
            "elapsed_ns": elapsed,
            "storage_bytes": storage[name],
        })
    return observations


def _storage(study):
    """Content bytes each arm has to keep. SQLite overhead is excluded."""
    sources = study.storage_bytes("sources", "text")
    index = study.storage_bytes("terms", "term")
    lesson_text = study.storage_bytes("(SELECT text FROM sources JOIN lessons USING(ref))", "text")
    lesson_index = study.storage_bytes("(SELECT term FROM terms JOIN lessons USING(ref))", "term")
    return {
        "full_history": sources,
        # Summary and index arms recheck against the source store, so they keep it too.
        "rolling_summary": sources + study.storage_bytes("summaries", "line"),
        "selected_retrieval": sources + index,
        "approved_lessons": lesson_text + lesson_index,
    }


def _totals(rows):
    return {
        "cases": len(rows),
        **{key: sum(r["outcome"] == key for r in rows) for key in ("success", "false_recall", "missed_evidence")},
        **{key: sum(r[key] for r in rows) for key in ("retrieved_bytes", "storage_bytes")},
    }


def report(observations):
    """A pure function of the observations, so a replay needs no stored content."""
    arms = {}
    for name in ARMS:
        rows = [r for r in observations if r["arm"] == name]
        arms[name] = {
            **_totals(rows),
            "by_depth": {
                str(depth): _totals([r for r in rows if r["depth"] == depth])
                for depth in sorted({r["depth"] for r in rows})
            },
        }
    return {"arms": arms, "exposure": {"model_calls": 0, "known_cost_usd": 0, "unknown_charges": 0}}


def latency(observations):
    """Mean lookup time per arm and depth. Machine dependent, so not part of the report."""
    groups = {}
    for row in observations:
        groups.setdefault(row["arm"], {}).setdefault(str(row["depth"]), []).append(row["elapsed_ns"])
    return {arm: {d: sum(v) // len(v) for d, v in depths.items()} for arm, depths in groups.items()}


def manifest():
    files = [FIXTURE, *sorted(Path(__file__).parent.glob("*.py"))]
    return {
        "command": "python3 -m research.memory.trial",
        "python": platform.python_version(),
        "sha256": {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest() for p in files},
    }


def main(argv=None):
    parser = argparse.ArgumentParser()
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--save", type=Path)
    source.add_argument("--replay", type=Path)
    args = parser.parse_args(argv)
    output = {}
    if args.replay:
        observations = json.loads(args.replay.read_text(encoding="utf-8"))
    else:
        try:
            with tempfile.TemporaryDirectory() as tmp:
                observations = run(Path(tmp) / "study")
        except CrossProjectRead:
            print(json.dumps({"severity": "critical", "failure": "cross-project read", "trial": "stopped"}))
            return 1
        output["manifest"] = manifest()
        output["machine_dependent"] = {"mean_lookup_ns": latency(observations)}
    if args.save:
        kept = [{k: v for k, v in row.items() if k != "elapsed_ns"} for row in observations]
        args.save.write_text("[\n" + ",\n".join(json.dumps(row) for row in kept) + "\n]\n", encoding="utf-8")
    output["report"] = report(observations)
    print(json.dumps(output, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
