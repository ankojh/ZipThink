import copy
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import trials  # noqa: E402


class FreezeGrid(unittest.TestCase):
    def test_r01_1(self):
        manifest = trials.load("manifest.json")
        manifest["cases"] = manifest["cases"][:2]
        grid = trials.freeze(manifest)

        # 2 cases x 2 tokenizers x 4 formats, with baselines apart.
        self.assertEqual(len(grid["cells"]), 16)
        self.assertEqual(len(grid["baselines"]), 4)
        self.assertEqual({c["tokenizer"] for c in grid["cells"]}, {"synthetic-a", "synthetic-b"})
        self.assertEqual(grid["study_cap_nanos"], manifest["study_cap_nanos"])
        for cell in grid["cells"]:
            (base,) = [
                b
                for b in grid["baselines"]
                if (b["case_id"], b["model_pair"]) == (cell["case_id"], cell["model_pair"])
            ]
            for shared in ("task", "effort", "obligations"):
                self.assertEqual(cell[shared], base[shared])
            self.assertTrue(cell["version"])

        # The disabled third-party encoder is listed and never reached.
        self.assertEqual([e["format"] for e in grid["excluded"]], ["extractive-llmlingua"])
        planned = {t["format"] for t in trials.plan(manifest)}
        self.assertEqual(planned, {"direct", "labeled", "keyword", "prose", "schema"})

        # An unsupported snapshot is excluded, not silently run.
        narrowed = copy.deepcopy(manifest)
        narrowed["formats"][0]["snapshots"] = [manifest["model_pairs"][0]["main"]]
        smaller = trials.freeze(narrowed)
        self.assertEqual(len(smaller["cells"]), 14)
        self.assertIn(
            {"format": "labeled", "model_pair": "pair-b", "reason": "snapshot_unsupported"},
            smaller["excluded"],
        )
        self.assertNotEqual(smaller["manifest_digest"], grid["manifest_digest"])

        # The cap and a live route stop the study before any reply.
        calls = []
        for change in ({"study_cap_nanos": 1}, {"live": True}):
            with self.assertRaises(ValueError):
                trials.run(dict(manifest, **change), reply=lambda *a: calls.append(a))
        self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
