"""Freeze the grid (R01.1) and run one change per comparison (R01.2), offline.

No model is called. A reply is the case's authored answer, replayed through the
encoder under study. There is no live route.

    python3 research/formats/trials.py   # rewrites the frozen observations
"""

import hashlib
import json
from pathlib import Path

import formats

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "fixtures" / "research" / "formats"
PROFILES = ("input", "output")


def load(name):
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


def digest(value):
    text = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return "sha256:" + hashlib.sha256(text.encode("utf-8")).hexdigest()


def freeze(manifest):
    """The grid: format cells, baseline rows apart from them, and exclusions."""
    if manifest["live"] is not False:
        raise ValueError("this study has no live route")
    cells, baselines, excluded = [], [], []
    for arm in manifest["formats"]:
        if not arm["enabled"]:
            excluded.append({"format": arm["id"], "reason": arm["excluded_reason"]})
        elif arm["version"] not in formats.ENCODERS:
            raise ValueError("no encoder for " + arm["version"])
    for case in sorted(manifest["cases"], key=lambda c: c["id"]):
        for pair in manifest["model_pairs"]:
            shared = {
                "case_id": case["id"],
                "workload": case["workload"],
                "model_pair": pair["id"],
                "tokenizer": pair["tokenizer"],
                "task": case["task"],
                "effort": manifest["effort"],
                "obligations": {"input": case["obligations"], "output": case["answer"]["obligations"]},
            }
            baselines.append(dict(shared, format=manifest["direct_baseline"]["id"]))
            for arm in manifest["formats"]:
                if not arm["enabled"]:
                    continue
                if pair["main"] not in arm["snapshots"]:
                    excluded.append(
                        {"format": arm["id"], "model_pair": pair["id"], "reason": "snapshot_unsupported"}
                    )
                    continue
                cells.append(dict(shared, format=arm["id"], version=arm["version"]))
    return {
        "manifest_digest": digest(manifest),
        "cells": cells,
        "baselines": baselines,
        "excluded": excluded,
        "study_cap_nanos": manifest["study_cap_nanos"],
    }


def order(seed, case_id, pair_id, arms, repeat):
    """D04's controls: a seeded permutation, rotated one place per repeat."""
    ranked = sorted(
        arms,
        key=lambda arm: hashlib.sha256(
            json.dumps([seed, case_id, pair_id, arm]).encode("utf-8")
        ).digest(),
    )
    start = repeat % len(ranked)
    return ranked[start:] + ranked[:start]


def replay(case, version):
    """The synthetic reply. `version` is None for a direct answer."""
    if version is None:
        return case["answer"]["direct"]
    override = case["answer"].get("replies", {}).get(version)
    if override is not None:
        return override
    return formats.ENCODERS[version](case["answer"]["statements"])


def plan(manifest):
    """Every trial in the order it runs, with the exact request each sends."""
    grid = freeze(manifest)
    cases = {c["id"]: c for c in manifest["cases"]}
    arms = {}
    for cell in grid["cells"]:
        arms.setdefault((cell["case_id"], cell["model_pair"]), []).extend(
            (profile, cell["version"], cell["format"]) for profile in PROFILES
        )
    trials = []
    for repeat in range(manifest["repeats"]):
        for base in grid["baselines"]:
            key = (base["case_id"], base["model_pair"])
            listed = [("direct", None, "direct")] + arms.get(key, [])
            for profile, version, name in order(manifest["seed"], key[0], key[1], listed, repeat):
                case = cases[key[0]]
                source = case["source"]
                if profile == "input":
                    source = formats.ENCODERS[version](case["statements"])
                request = case["task"] + "\n" + source
                if profile == "output":
                    request += "\n" + formats.OUTPUT_INSTRUCTIONS[version]
                trials.append(
                    {
                        "case": case,
                        "pair": key[1],
                        "repeat": repeat,
                        "profile": profile,
                        "version": version,
                        "format": name,
                        "source": source,
                        "request": request,
                    }
                )
    return trials


def run(manifest, reply=replay):
    """One FormatTrial per planned trial. Refuses before any call over the cap."""
    trials = plan(manifest)
    pairs = {p["id"]: p for p in manifest["model_pairs"]}
    bound = 0
    for trial in trials:
        pair = pairs[trial["pair"]]
        rates = pair.get("nanos_per_token")
        if rates is None:
            raise ValueError("unknown price for %s: the study cap cannot be checked" % pair["id"])
        bound += formats.TOKENIZERS[pair["tokenizer"]](trial["request"]) * rates["input"]
        bound += manifest["max_output_tokens"] * rates["output"]
    if bound > manifest["study_cap_nanos"]:
        raise ValueError("study cap: %d nanodollars possible" % bound)

    observations = []
    for index, trial in enumerate(trials):
        case, pair, profile = trial["case"], pairs[trial["pair"]], trial["profile"]
        count = formats.TOKENIZERS[pair["tokenizer"]]
        answer_version = trial["version"] if profile == "output" else None
        answer = reply(case, answer_version)
        refs = [s["ref"] for s in case["statements"]]
        checks = {
            "input": formats.check(trial["source"], case["obligations"], refs if profile == "input" else []),
            "output": formats.check(
                answer,
                case["answer"]["obligations"],
                [s["ref"] for s in case["answer"]["statements"]],
            ),
        }
        if profile != "input":
            # The untouched source need not carry reference labels.
            checks["input"]["invalid_citations"] = []
        failures = [
            "%s:%s" % (side, kind)
            for side, found in checks.items()
            for kind, items in found.items()
            if items
        ]
        used = {"input_tokens": count(trial["request"]), "output_tokens": count(answer)}
        if used["output_tokens"] > manifest["max_output_tokens"]:
            raise ValueError("reply over max_output_tokens for " + case["id"])
        rates = pair["nanos_per_token"]
        observations.append(
            {
                "order": index,
                "case_id": case["id"],
                "workload": case["workload"],
                "model_pair": pair["id"],
                "repeat": trial["repeat"],
                "profile": profile,
                "input_format": trial["format"] if profile == "input" else "direct",
                "output_format": trial["format"] if profile == "output" else "direct",
                "bytes": {
                    "source": len(trial["source"].encode("utf-8")),
                    "input": len(trial["request"].encode("utf-8")),
                    "output": len(answer.encode("utf-8")),
                },
                "usage": {
                    "main": used,
                    # Encoding is local code, so no helper model is charged.
                    "helper": {"input_tokens": 0, "output_tokens": 0},
                    "cost_nanos": used["input_tokens"] * rates["input"]
                    + used["output_tokens"] * rates["output"],
                    "latency_ms": None,
                    "cache": "unknown",
                },
                "quality": {"success": not failures, "failures": failures, "checks": checks},
            }
        )
    return {"manifest_digest": digest(manifest), "evidence": manifest["evidence"], "trials": observations}


if __name__ == "__main__":
    result = run(load("manifest.json"))
    rows = [json.dumps(trial, ensure_ascii=False) for trial in result.pop("trials")]
    head = json.dumps(result, ensure_ascii=False)[:-1]
    # One trial per line, so a changed trial shows as one changed line.
    out = head + ', "trials": [\n' + ",\n".join(rows) + "\n]}\n"
    (FIXTURES / "observations.json").write_text(out, encoding="utf-8")
