"""Writes the synthetic cases.json and outcomes.json, seeded, so both come out
the same every time. Outcomes follow G02's frozen decisions, so freeze those
first (freeze_g02.rs) if the cases or the planner changed. No model is called.
"""

import json
import random

from dataset import FIXTURES, read


def write(name, value, **options):
    with open(FIXTURES / name, "w", encoding="utf-8") as out:
        json.dump(value, out, indent=0, **options)


def make_cases():
    r = random.Random(202)
    TRAIN_P, TEST_P = ["prj_a","prj_b","prj_c"], ["prj_d","prj_e"]
    TRAIN_F = ["fam_%02d"%i for i in range(1,13)]
    TEST_F = ["fam_%02d"%i for i in range(13,25)]
    rows=[]
    def add(project,family,day,workload,part):
        big = r.choice([1500,3000,9000,20000,45000,90000])
        native = r.random()<0.2
        rows.append({"id":"case_%03d"%len(rows),"project":project,"family":family,"day":day,"consent_revision":1,
          "features":{"workload":workload,"input_bytes":big,"cached_prefix_bytes":0,"cache_state":"cold",
            "stream":r.random()<0.15,"delivery":"immediate" if r.random()<0.15 else "buffered",
            "output_contract":"native" if native else "text","data_class":"general",
            "main_model":"main","helper_model":"small","price_revision":"routing-rates-synthetic-1","consent_revision":1},
          "max_spend_usd": r.choice(["1","1","1","1","0.2"])})
    W=["log_triage","document_answer","code_review"]
    for i,f in enumerate(TRAIN_F):
        for k in range(6): add(TRAIN_P[i%3], f, 1+r.randrange(60), W[i%3 if i<9 else (i+1)%3], "train")
    for i,f in enumerate(TEST_F):
        window=i//4
        workload = "translation" if f in ("fam_16","fam_23") else W[i%3]
        for k in range(5): add(TEST_P[i%2], f, 100+window*30+r.randrange(30), workload, "test")
    # failure cases: a data class no connection accepts
    rows[-1]["features"]["data_class"]="restricted"
    consent = {project: {"revision": 1, "granted": True} for project in TRAIN_P + TEST_P}
    write("cases.json", {"synthetic": True, "cases": rows, "consent": consent})


def make_outcomes():
    cases = read("cases.json")["cases"]
    g02 = read("g02.json")["decisions"]
    r = random.Random(7)
    out = {}
    for c in cases:
        d, f, w = g02[c["id"]], c["features"], c["features"]["workload"]
        n, day = f["input_bytes"], c["day"]
        rows = {}
        for route in d["allowed"]:
            squeezed, rendered = route in ("input","both"), route in ("output","both")
            p, why = 0.95, "wrong_answer"
            if squeezed:
                bad = {"code_review":0.45, "log_triage":0.95, "document_answer": 0.55 if n>=20000 else 0.93, "translation":0.35}[w]
                if w=="log_triage" and day>=160: bad = 0.5   # drift in the last window
                p *= bad; why = "missing_fact"
            if rendered:
                p *= 0.6 if w=="translation" else 0.93
            ok = r.random() < p
            rows[route] = {"success": ok,
                "failure": None if ok else (why if squeezed else "rejected_rendering" if rendered else "wrong_answer"),
                "cost_nanos": int(d["estimated_cost_nanos"][route]*r.uniform(0.7,1.0)),
                "latency_ms": {"direct":1300,"input":1900,"output":1400,"both":1900}[route] + n//100 + r.randrange(400)}
        out[c["id"]] = rows
    note = "Written by a seeded script with a hidden rule. No model was called."
    write("outcomes.json", {"synthetic": True, "note": note, "outcomes": out}, sort_keys=True)


if __name__ == "__main__":
    make_cases()
    make_outcomes()
