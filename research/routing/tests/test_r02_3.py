import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from dataset import ROOT, Refused, flag_artifacts, g02_decisions, load, read  # noqa: E402
from evaluate import render, study  # noqa: E402
from predictor import choose  # noqa: E402

REPORT = ROOT / "research" / "reports" / "test-learned-routing-against-fixed-rules.md"


class PerformanceAndDrift(unittest.TestCase):
    def test_r02_3(self):
        first, second = study(), study()
        self.assertEqual(first["provenance"], second["provenance"])
        self.assertEqual(first["provenance"]["split_digest"], read("split.json")["digest"])
        self.assertEqual(first["predictions"], second["predictions"])
        # The committed report is what the frozen data gives.
        self.assertEqual(render(first, read("timing.json")), REPORT.read_text(encoding="utf-8"))
        with self.assertRaises(Refused):
            g02_decisions({**read("g02.json"), "source_digest": "0" * 64})

        model, data = first["model"], load()
        smaller = data.withdraw(project="prj_a")
        self.assertNotEqual(smaller.revision, data.revision)
        self.assertNotIn("prj_a", {r["project"] for r in smaller.rows})
        self.assertEqual(flag_artifacts([model], smaller), [model])
        self.assertTrue(model["retrain_required"])
        row, decisions = data.partitions()[1][0], g02_decisions()
        decision = decisions[row["id"]]
        self.assertEqual(choose(model, row, decision), (decision["selected"], "rules", "retrain_required"))

        # Nothing outside the study names it, so there is nothing to register.
        built = [ROOT / "Cargo.toml", *(p for top in ("crates", "apps/web/src", "packages/client/src", "config")
                                        for p in (ROOT / top).rglob("*") if p.is_file())]
        for path in built:
            text = path.read_bytes()
            self.assertNotIn(b"research/routing", text, path)
            self.assertNotIn(b"features.schema", text, path)


if __name__ == "__main__":
    unittest.main()
