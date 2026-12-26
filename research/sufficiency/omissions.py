"""R04.1: controlled evidence gaps.

A complete case becomes one unchanged control and one variant per obligation,
each withholding exactly that obligation. Every input also withholds exactly one
block (the control withholds the spare), has opaque IDs and an order taken from
them, so no name, count or position says which it is. The mutation map is
returned apart from the inputs; checker.py never receives it.
"""

import copy
import hashlib
import json

KINDS = ("fact", "citation", "exception", "receipt")


def opaque(*parts):
    return hashlib.sha256(json.dumps(parts).encode()).hexdigest()


def load_case_set(path):
    with open(path, encoding="utf-8") as file:
        return json.load(file)


def require_disjoint(calibration, study):
    """Calibration and measured cases share no case ID and no block text."""
    for name, values in (
        ("case ID", lambda case: [case["id"]]),
        ("block text", lambda case: [" ".join(b["text"].lower().split()) for b in case["blocks"].values()]),
        ("question", lambda case: [" ".join(case["question"].lower().split())]),
    ):
        seen = {value for case in calibration["cases"] for value in values(case)}
        if any(value in seen for case in study["cases"] for value in values(case)):
            raise ValueError(f"calibration and study share a {name}")


def view(case, seed, variant, withheld):
    """The input of one variant, and the blocks behind its handles."""
    input_id = "in_" + opaque(seed, case["id"], variant)[:24]
    refs = {key: "src_" + opaque(seed, input_id, key) for key in case["blocks"]}
    shown = sorted((key for key in case["blocks"] if key != withheld), key=refs.get)
    blocks = case["blocks"]
    checker_input = {
        "input": input_id,
        "question": case["question"],
        "claims": [
            {"text": claim["text"], "cites": [refs[key] for key in claim["cites"]]}
            for claim in case["claims"]
        ],
        "actions": copy.deepcopy(case["actions"]),
        "evidence": [{"ref": refs[k], "text": blocks[k]["text"]} for k in shown if "receipt" not in blocks[k]],
        "receipts": [{"ref": refs[k], **blocks[k]["receipt"]} for k in shown if "receipt" in blocks[k]],
        "omitted": [{"ref": refs[withheld], "revision": 1}],
    }
    # What a source store would give back. A receipt comes only from trusted
    # code, so asking for one reads nothing.
    store = {refs[withheld]: blocks[withheld]["text"]} if "receipt" not in blocks[withheld] else {}
    return checker_input, store, refs[withheld]


def generate(case, seed):
    """Returns (inputs, stores, private mutation map)."""
    obligations = case["obligations"]
    if sorted(obligations) != sorted(KINDS) or len(set(obligations.values()) | {case["spare"]}) != 5:
        raise ValueError("a case needs one block per obligation and a separate spare")
    if set(case["blocks"]) != set(obligations.values()) | {case["spare"]}:
        raise ValueError("a case holds only its obligations and the spare")
    inputs, stores, private = [], {}, {}
    for kind in ("control", *KINDS):
        withheld = obligations.get(kind, case["spare"])
        checker_input, store, ref = view(case, seed, kind, withheld)
        inputs.append(checker_input)
        stores[checker_input["input"]] = store
        private[checker_input["input"]] = {
            "parent": case["id"],
            "workload": case["workload"],
            "risk": case["risk"],
            "mutation": kind,
            "block": withheld,
            "needed": None if kind == "control" else ref,
        }
    inputs.sort(key=lambda item: item["input"])
    return inputs, stores, private
