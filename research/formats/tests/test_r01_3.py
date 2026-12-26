import copy
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import report  # noqa: E402
import trials  # noqa: E402


def config_digest():
    files = sorted((trials.ROOT / "config").rglob("*"))
    return trials.digest({str(f): f.read_text(encoding="utf-8") for f in files if f.is_file()})


class ReplayableComparison(unittest.TestCase):
    def test_r01_3(self):
        manifest = trials.load("manifest.json")
        observations = trials.load("observations.json")
        before = config_digest()
        calls = AssertionError("the report made a call")
        with mock.patch.object(trials, "run", side_effect=calls), mock.patch.object(
            trials, "replay", side_effect=calls
        ), mock.patch("socket.socket", side_effect=calls):
            result = report.build(manifest, observations)
            published = report.markdown(manifest, observations)
        self.assertEqual(published.encode("utf-8"), report.REPORT.read_bytes())
        self.assertEqual(config_digest(), before)

        for row in result["comparisons"]:
            sizes = row["denominators"]
            self.assertEqual({sizes["direct"], sizes["candidate"]}, {sizes["matched"]})
            # Uncertainty only with enough independent cases.
            if row["workload"] == "all":
                low, high = row["interval_95_percent"]
                self.assertLessEqual(low, high)
            else:
                self.assertIn("inconclusive", row["interval_reason"])
        self.assertEqual(set(result["workload_decisions"].values()), {"retest"})
        self.assertNotIn("adopt", {r["decision"] for r in result["comparisons"]})

        def rows(built):
            return {
                (r["workload"], r["model_pair"], r["profile"], r["format"]): r
                for r in built["comparisons"]
            }

        # Removing one arm removes its comparisons and changes no other.
        fewer = copy.deepcopy(observations)
        fewer["trials"] = [t for t in fewer["trials"] if t["output_format"] != "keyword"]
        left = rows(report.build(manifest, fewer))
        kept = {k: v for k, v in rows(result).items() if k[2:] != ("output", "keyword")}
        self.assertEqual(left, kept)

        # A missing trial or an unknown charge blocks the figure; neither is zero.
        key = ("all", "pair-a", "input", "labeled")
        for damage, reason in (("drop", "unmatched"), ("unknown", "unknown_cost")):
            partial = copy.deepcopy(observations)
            (index, trial) = next(
                (i, t)
                for i, t in enumerate(partial["trials"])
                if t["input_format"] == "labeled" and t["model_pair"] == "pair-a"
            )
            if damage == "drop":
                del partial["trials"][index]
            else:
                trial["usage"]["cost_nanos"] = None
            row = rows(report.build(manifest, partial))[key]
            self.assertIsNone(row["savings_percent"])
            self.assertEqual(row["savings_reason"], reason)

        # Observations of another manifest are refused.
        with self.assertRaises(ValueError):
            report.build(dict(manifest, seed=manifest["seed"] + 1), observations)


if __name__ == "__main__":
    unittest.main()
