import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from evaluate import FIXTURES  # noqa: E402
from omissions import KINDS, generate, load_case_set, require_disjoint  # noqa: E402


class ControlledGaps(unittest.TestCase):
    def test_r04_1(self):
        study = load_case_set(FIXTURES / "study.json")
        require_disjoint(load_case_set(FIXTURES / "calibration.json"), study)
        with self.assertRaises(ValueError):
            require_disjoint(study, study)
        for case in study["cases"]:
            inputs, _, private = generate(case, study["seed"])
            self.assertEqual(len(inputs), 5)
            self.assertEqual(sorted(t["mutation"] for t in private.values()), sorted(("control", *KINDS)))
            self.assertEqual(inputs, sorted(inputs, key=lambda view: view["input"]))
            parent = {block["text"] for block in case["blocks"].values() if "receipt" not in block}
            for view in inputs:
                truth = private[view["input"]]
                texts = {item["text"] for item in view["evidence"]}
                actions = {r["action"] for r in view["receipts"]}
                gone = {
                    kind for kind, key in case["obligations"].items()
                    if (case["blocks"][key]["receipt"]["action"] not in actions
                        if kind == "receipt" else case["blocks"][key]["text"] not in texts)
                }
                self.assertEqual(gone, set() if truth["mutation"] == "control" else {truth["mutation"]})
                # Only that block, or the spare, differs from the parent.
                self.assertLessEqual(texts, parent)
                self.assertEqual(len(view["evidence"]) + len(view["receipts"]), 4)
                self.assertEqual(len(view["omitted"]), 1)
                self.assertEqual(view["question"], case["question"])
                self.assertEqual([c["text"] for c in view["claims"]], [c["text"] for c in case["claims"]])
                self.assertEqual(view["actions"], case["actions"])
                # No label: fixed fields, opaque IDs, none of the private words.
                self.assertEqual(set(view), {"input", "question", "claims", "actions", "evidence", "receipts", "omitted"})
                self.assertRegex(view["input"], r"^in_[0-9a-f]{24}$")
                for item in view["evidence"] + view["receipts"] + view["omitted"]:
                    self.assertRegex(item["ref"], r"^src_[0-9a-f]{64}$")
                for word in (case["id"], case["risk"], case["workload"], "control", "mutation", "spare"):
                    self.assertNotIn(word, repr(view))


if __name__ == "__main__":
    unittest.main()
