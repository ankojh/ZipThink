import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from checker import ARMS, Approval, Call, Study, run_study  # noqa: E402
from evaluate import FIXTURES, blind_sample, frozen, render, report  # noqa: E402
from omissions import generate, load_case_set  # noqa: E402

REPORT = Path(__file__).resolve().parents[2] / "reports" / "test-whether-a-smaller-model-can-detect-missing-evidence.md"


class IncrementalBenefit(unittest.TestCase):
    def test_r04_3(self):
        with tempfile.TemporaryDirectory() as folder:
            promotion = Path(folder) / "promotion.json"
            promotion.write_text(json.dumps({"eligible": False, "reasons": ["quality_loss"]}))
            before = promotion.read_bytes()

            data = load_case_set(FIXTURES / "study.json")
            inputs, stores, private = generate(data["cases"][0], data["seed"])

            # The assisted arm shows a tenth of the main output but pays more.
            def main(view, arm):
                visible = 10 if arm == "assisted" else 100
                return Call(cost=100, input_tokens=5, output_tokens=visible, visible_tokens=visible, millis=10)

            def checker(view):
                return Call({"verdict": "sufficient", "requested_refs": [], "error_type": None},
                            cost=900, input_tokens=5, output_tokens=1, visible_tokens=0, millis=5)

            def run(arms):
                study = Study(Approval("s", "owner", "reviewer", 20, 100_000), main, checker)
                records = run_study(study, inputs, stores, private, arms)
                return records, report(records, study.ledger, private)

            records, full = run(ARMS)
            goals = full["goals"]
            self.assertEqual(goals["visible_main_output_80"], {"reduction": "0.9000", "met": True})
            self.assertEqual(goals["cost_per_success_50"], {"reduction": "-9.0000", "met": False})
            # Code catches the citation and receipt; the other two gaps are accepted.
            assisted = full["arms"]["assisted"]
            self.assertEqual((assisted["successes"], assisted["false_acceptance"]), (1, 2))
            self.assertEqual(full["checker"]["false_sufficient"], 4)
            self.assertIs(full["promotion_evidence"], False)

            _, without = run(("direct", "deterministic"))
            self.assertNotIn("assisted", without["arms"])
            for arm in without["arms"]:
                self.assertEqual(without["arms"][arm], full["arms"][arm])
            self.assertEqual(promotion.read_bytes(), before)
            self.assertEqual([p.name for p in Path(folder).iterdir()], ["promotion.json"])

        # The committed report is what the frozen observations give.
        study, records, private = frozen()
        self.assertEqual(render(study, records, private), REPORT.read_text(encoding="utf-8"))
        items, key = blind_sample(records, "seed")
        self.assertTrue(items)
        self.assertEqual({item["review"] for item in items}, set(key))
        for item in items:
            self.assertEqual(set(item), {"review", "question", "claims", "actions", "evidence", "receipts"})


if __name__ == "__main__":
    unittest.main()
