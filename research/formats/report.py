"""Build the comparison from frozen observations (R01.3). It calls nothing.

    python3 research/formats/report.py           # rewrites the published report
    python3 research/formats/report.py --json    # prints every comparison
"""

import hashlib
import json
import sys
from fractions import Fraction

from trials import FIXTURES, PROFILES, ROOT, digest, freeze, load

REPORT = ROOT / "research" / "reports" / "compare-model-specific-compression-formats.md"
RESAMPLES = 2000
MIN_FAMILIES = 10


def savings(pairs):
    """1 - (candidate spend per success) / (direct spend per success), or why not."""
    spends = [(d["usage"]["cost_nanos"], c["usage"]["cost_nanos"]) for d, c in pairs]
    if any(value is None for pair in spends for value in pair):
        return None, "unknown_cost"
    good_d = sum(d["quality"]["success"] for d, _ in pairs)
    good_c = sum(c["quality"]["success"] for _, c in pairs)
    if not good_d or not good_c:
        return None, "no_successes"
    direct = Fraction(sum(d for d, _ in spends), good_d)
    if not direct:
        return None, "zero_baseline"
    return 1 - Fraction(sum(c for _, c in spends), good_c) / direct, None


def interval(pairs, seed, key):
    """95% paired bootstrap over whole cases. The draws depend on this key only."""
    families = {}
    for direct, candidate in pairs:
        families.setdefault(direct["case_id"], []).append((direct, candidate))
    names = sorted(families)
    if len(names) < MIN_FAMILIES:
        return None, "inconclusive: fewer than %d families" % MIN_FAMILIES
    drawn = []
    for resample in range(RESAMPLES):
        picked = []
        for slot in range(len(names)):
            raw = hashlib.sha256(json.dumps([seed, key, resample, slot]).encode()).digest()
            picked.extend(families[names[int.from_bytes(raw[:8], "big") % len(names)]])
        value, _ = savings(picked)
        if value is not None:
            drawn.append(value)
    if len(drawn) * 20 < RESAMPLES * 19:
        return None, "inconclusive: too many undefined draws"
    drawn.sort()
    low = drawn[(len(drawn) - 1) * 25 // 1000]
    high = drawn[(len(drawn) - 1) * 975 // 1000]
    return [rounded(low), rounded(high)], None


def rounded(value):
    return None if value is None else round(float(value) * 100, 2)


def compare(key, direct, candidate, manifest, evidence):
    matched = sorted(set(direct) & set(candidate))
    pairs = [(direct[k], candidate[k]) for k in matched]
    complete = set(direct) == set(candidate)
    value, reason = savings(pairs) if complete else (None, "unmatched")
    bounds, why = interval(pairs, manifest["seed"], key) if complete else (None, "unmatched")
    failed = sorted((c for _, c in pairs if not c["quality"]["success"]), key=lambda t: t["order"])
    altered = any(
        f.endswith((":altered_bytes", ":altered_scope"))
        for t in failed
        for f in t["quality"]["failures"]
    )
    threshold = Fraction(str(manifest["min_savings_fraction"]))
    sizes = {"losing": [], "worthwhile": []}
    for d, c in pairs:
        side = "source" if c["profile"] == "input" else "output"
        size = d["bytes"][side]
        before, after = d["usage"]["cost_nanos"], c["usage"]["cost_nanos"]
        if before is None or after is None:
            continue
        if after > before:
            sizes["losing"].append(size)
        if c["quality"]["success"] and before and 1 - Fraction(after, before) >= threshold:
            sizes["worthwhile"].append(size)
    lost = sum(d["quality"]["success"] for d, _ in pairs) > sum(c["quality"]["success"] for _, c in pairs)
    if altered or (value is not None and value <= 0):
        decision = "reject"
    elif (
        evidence == "measured"
        and bounds
        and Fraction(str(bounds[0])) >= threshold * 100
        and not lost
    ):
        decision = "adopt"
    else:
        decision = "retest"
    return {
        "denominators": {"direct": len(direct), "candidate": len(candidate), "matched": len(matched)},
        "successes": {
            "direct": sum(d["quality"]["success"] for d, _ in pairs),
            "candidate": sum(c["quality"]["success"] for _, c in pairs),
        },
        "savings_percent": rounded(value),
        "savings_reason": reason,
        "interval_95_percent": bounds,
        "interval_reason": why,
        "first_failure": None
        if not failed
        else {"case_id": failed[0]["case_id"], "failures": failed[0]["quality"]["failures"]},
        "smallest_worthwhile_bytes": min(sizes["worthwhile"], default=None),
        "largest_losing_bytes": max(sizes["losing"], default=None),
        "decision": decision,
    }


def build(manifest, observations):
    """Comparisons by workload, model pair, profile and format, plus all workloads."""
    if observations["manifest_digest"] != digest(manifest):
        raise ValueError("observations belong to another manifest: run trials.py again")
    evidence = observations["evidence"]
    direct, arms = {}, {}
    for trial in observations["trials"]:
        unit = (trial["case_id"], trial["repeat"])
        for workload in (trial["workload"], "all"):
            stratum = (workload, trial["model_pair"])
            if trial["profile"] == "direct":
                direct.setdefault(stratum, {})[unit] = trial
            else:
                name = trial[trial["profile"] + "_format"]
                arms.setdefault(stratum + (trial["profile"], name), {})[unit] = trial
    comparisons = []
    for key in sorted(arms):
        row = dict(zip(("workload", "model_pair", "profile", "format"), key))
        row.update(compare(list(key), direct.get(key[:2], {}), arms[key], manifest, evidence))
        comparisons.append(row)
    decisions = {}
    for workload in sorted({c["workload"] for c in manifest["cases"]}):
        found = {c["decision"] for c in comparisons if c["workload"] == workload}
        if evidence != "measured":
            # Synthetic figures can neither adopt nor reject a workload.
            decisions[workload] = "retest"
        elif "adopt" in found:
            decisions[workload] = "adopt"
        else:
            decisions[workload] = "reject" if found == {"reject"} else "retest"
    return {
        "manifest_digest": digest(manifest),
        "evidence": evidence,
        "excluded": freeze(manifest)["excluded"],
        "comparisons": comparisons,
        "workload_decisions": decisions,
        "production_policy": "unchanged: a recommendation here changes no default or approval",
    }


def cell(row):
    if row["savings_percent"] is None:
        text = row["savings_reason"]
    else:
        text = "%.2f%%" % row["savings_percent"]
    return "%s (%d/%d)" % (text, row["successes"]["candidate"], row["denominators"]["matched"])


def markdown(manifest, observations):
    result = build(manifest, observations)
    rows = {
        (c["workload"], c["model_pair"], c["profile"], c["format"]): c for c in result["comparisons"]
    }
    arms = [a["id"] for a in manifest["formats"] if a["enabled"]]
    pairs = [p["id"] for p in manifest["model_pairs"]]
    out = [
        "# Compare model-specific compression formats (R01)",
        "",
        "**These figures are synthetic. They exercise the method and prove nothing about real savings.** No model was called. Replies are authored fixtures, `synthetic-a` and `synthetic-b` are stand-in tokenizers, and the prices are invented. Every workload is `retest`.",
        "",
        "Generated by `python3 research/formats/report.py` from `fixtures/research/formats/`. Do not edit by hand.",
        "",
        "Manifest `%s`, %d cases, %d trials." % (result["manifest_digest"], len(manifest["cases"]), len(observations["trials"])),
        "",
        "## Behavior",
        "",
        "- Each comparison changes one thing against `direct`: the input representation, or the requested output representation. Crossed variants are not run.",
        "- Charges cover the whole request and reply, with wrapper, schema, references and the output instruction. Savings are per successful task; negative values are kept.",
        "- A trial fails on a missing fact or citation, a changed executable byte or a changed permission phrase. A changed byte or phrase rejects the arm, and so does saving nothing. An arm rejected here is rejected on these fixtures only; its workload stays `retest`.",
        "- Intervals are 95%% paired bootstraps over cases. Under %d cases is inconclusive, so only the all-workload rows have one. Unmatched or unknown charges give no figure." % MIN_FAMILIES,
        "- Latency is not measured and cache state is unknown.",
        "",
        "## All workloads",
        "",
        "Sizes are bytes of the direct source (input) or direct reply (output). `Saves from` is the smallest successful case saving at least %d%%; `costs more up to` is the largest case where the wrapper cost more than it saved." % round(manifest["min_savings_fraction"] * 100),
        "",
        "| Pair | Profile | Format | Savings (successes/matched) | 95% interval | Saves from | Costs more up to | Decision |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for pair in pairs:
        for profile in PROFILES:
            for arm in arms:
                row = rows.get(("all", pair, profile, arm))
                if row is None:
                    continue
                bounds = row["interval_95_percent"]
                out.append(
                    "| %s | %s | %s | %s | %s | %s | %s | %s |"
                    % (
                        pair,
                        profile,
                        arm,
                        cell(row),
                        "%.2f%% to %.2f%%" % tuple(bounds) if bounds else row["interval_reason"],
                        row["smallest_worthwhile_bytes"] or "never",
                        row["largest_losing_bytes"] or "never",
                        row["decision"],
                    )
                )
    out += [
        "",
        "## By workload",
        "",
        "| Workload | Pair | Format | Input savings | Output savings | Workload decision |",
        "|---|---|---|---|---|---|",
    ]
    for workload, decision in result["workload_decisions"].items():
        for pair in pairs:
            for arm in arms:
                found = [rows.get((workload, pair, p, arm)) for p in PROFILES]
                out.append(
                    "| %s | %s | %s | %s | %s |"
                    % (workload, pair, arm, " | ".join(cell(r) if r else "no observations" for r in found), decision)
                )
    out += ["", "## Counterexamples (first failure per arm)", ""]
    seen = {}
    for row in result["comparisons"]:
        if row["workload"] == "all" and row["first_failure"]:
            key = (row["profile"], row["format"], row["first_failure"]["case_id"], ", ".join(row["first_failure"]["failures"]))
            seen.setdefault(key, []).append(row["model_pair"])
    out += ["- %s `%s`, case `%s` (%s): %s" % (k[0], k[1], k[2], ", ".join(v), k[3]) for k, v in seen.items()]
    out += ["", "## Excluded arms", ""]
    out += ["- `%s`: %s" % (e["format"], e["reason"]) for e in result["excluded"]]
    out += [
        "",
        "## Example",
        "",
        "Case `short-tests` is a one-line request. The `schema` wrapper is several times longer than the request, so that input trial records negative savings and stays in the totals.",
        "",
        "## Failure response",
        "",
        "`observations belong to another manifest` means the manifest changed: run `python3 research/formats/trials.py`, then the report. A study-cap or unknown-price error stops the run before any reply. To withdraw an arm, set `enabled` to false with a reason; to unregister the study, delete `research/formats/`, its fixtures and this file. No runtime code reads them.",
        "",
        "## Unverified",
        "",
        "No provider tokenizer, model behavior, latency, cache effect or price. Fact checks are literal substring matches, not judgments of meaning, and they do not detect a permission added beside an intact phrase.",
    ]
    return "\n".join(out) + "\n"


if __name__ == "__main__":
    loaded = load("manifest.json"), load("observations.json")
    if "--json" in sys.argv[1:]:
        print(json.dumps(build(*loaded), indent=1))
    else:
        REPORT.write_text(markdown(*loaded), encoding="utf-8")
