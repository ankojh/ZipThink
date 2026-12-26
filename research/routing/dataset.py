"""R02.1: the consented study rows, the features a predictor may see, and the
split that is frozen before anything is fitted.

G02's decisions come from fixtures/research/routing/g02.json, made by running
the real `zipthink_planner::select`. Nothing here imitates it.
"""

import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "fixtures" / "research" / "routing"
SCHEMA = ROOT / "contracts" / "research" / "features.schema.json"
# What G02's frozen decisions depend on.
G02_SOURCES = (
    *(f"crates/planner/src/{name}.rs" for name in ("lib", "cache", "estimate", "select")),
    "fixtures/research/routing/cases.json",
    "fixtures/research/routing/rates.json",
)
CUTOFF_DAY = 90

# Named so that the refusal says why. Anything else unlisted is refused too.
AFTER_THE_FACT = {"success", "outcome", "label", "failure", "cost", "actual_cost", "latency_ms", "output_tokens"}
CONTENT = {"content", "prompt", "text", "body", "answer", "response"}


class Refused(Exception):
    def __init__(self, reason, name=""):
        super().__init__(f"{reason}: {name}" if name else reason)
        self.reason, self.name = reason, name


def digest(value):
    text = json.dumps(value, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(text.encode()).hexdigest()


def read(name):
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


def source_digest(root=ROOT):
    total = hashlib.sha256()
    for path in G02_SOURCES:
        total.update(path.encode() + b"\0" + (root / path).read_bytes() + b"\0")
    return total.hexdigest()


def g02_decisions(frozen=None):
    frozen = frozen or read("g02.json")
    if frozen["source_digest"] != source_digest():
        raise Refused("stale_g02_fixture", "the planner or the cases changed; freeze G02's decisions again")
    return frozen["decisions"]


def freeze(decisions_path):
    """Writes g02.json from the output of research/routing/freeze_g02.rs."""
    frozen = {
        "synthetic": True,
        "made_by": "zipthink_planner::select and estimate, run by research/routing/freeze_g02.rs",
        "source_digest": source_digest(),
        "sources": list(G02_SOURCES),
        "decisions": json.loads(Path(decisions_path).read_text(encoding="utf-8")),
    }
    with open(FIXTURES / "g02.json", "w", encoding="utf-8") as out:
        json.dump(frozen, out, sort_keys=True, indent=0)


def features(row, decision):
    """The whole vector: the row's facts and what G02 knew before dispatch."""
    vector = {
        **row["features"],
        "eligible_routes": decision["allowed"],
        "estimated_cost_nanos": {route: decision["estimated_cost_nanos"][route] for route in decision["allowed"]},
    }
    return check_features(vector)


def check_features(vector):
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    kinds = {"string": str, "integer": int, "boolean": bool, "array": list, "object": dict}
    for name, value in vector.items():
        rule = schema["properties"].get(name)
        if rule is None:
            if name in AFTER_THE_FACT:
                raise Refused("future_outcome", name)
            raise Refused("content" if name in CONTENT else "unknown_feature", name)
        if "enum" in rule:
            valid = value in rule["enum"]
        else:
            valid = type(value) is kinds[rule["type"]] and value >= rule["minimum"] if "minimum" in rule else type(value) is kinds[rule["type"]]
        if not valid:
            raise Refused("invalid_feature", name)
    missing = sorted(set(schema["required"]) - set(vector))
    if missing:
        raise Refused("missing_feature", missing[0])
    return vector


class Dataset:
    """Only rows whose project still consents at the row's own revision."""

    def __init__(self, rows, consent, withdrawn=()):
        self.consent, self.withdrawn = consent, frozenset(withdrawn)
        self.all_rows = rows
        self.rows = [r for r in rows if self._consented(r)]
        for row in self.rows:
            check_features({**row["features"], "eligible_routes": [], "estimated_cost_nanos": {}})
        self.revision = digest([self.rows, {p: consent[p] for p in sorted(consent)}])

    def _consented(self, row):
        held = self.consent.get(row["project"])
        return bool(
            held and held["granted"] and held["revision"] == row["consent_revision"]
            and row["features"]["consent_revision"] == row["consent_revision"]
            and row["id"] not in self.withdrawn
        )

    def withdraw(self, project=None, ids=()):
        consent = dict(self.consent)
        if project:
            consent[project] = {"revision": consent[project]["revision"] + 1, "granted": False}
        return Dataset(self.all_rows, consent, self.withdrawn | set(ids))

    def partitions(self):
        train = [r for r in self.rows if r["day"] < CUTOFF_DAY]
        test = [r for r in self.rows if r["day"] >= CUTOFF_DAY]
        validate_split(train, test)
        return train, test


def validate_split(train, test):
    """No project and no family on both sides, and every test row is later."""
    for field in ("id", "project", "family"):
        shared = sorted({r[field] for r in train} & {r[field] for r in test})
        if shared:
            raise Refused(f"{field}_in_both_partitions", shared[0])
    if train and test and max(r["day"] for r in train) >= min(r["day"] for r in test):
        raise Refused("test_not_later")


def split_of(dataset):
    train, test = dataset.partitions()
    return {
        "rule": "train before the cutoff day, test from it; no project or family on both sides",
        "cutoff_day": CUTOFF_DAY,
        "dataset_revision": dataset.revision,
        "train": [r["id"] for r in train],
        "test": [r["id"] for r in test],
        "digest": digest([train, test]),
    }


def load():
    cases = read("cases.json")
    return Dataset(cases["cases"], cases["consent"])


def flag_artifacts(artifacts, dataset):
    """Marks every model fitted on a row the dataset no longer holds."""
    held = {r["id"] for r in dataset.rows}
    for artifact in artifacts:
        if not set(artifact["trained_on"]) <= held:
            artifact["retrain_required"] = True
    return [a for a in artifacts if a["retrain_required"]]


if __name__ == "__main__":
    freeze(sys.argv[1])
