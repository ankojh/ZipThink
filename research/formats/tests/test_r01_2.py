import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import formats  # noqa: E402
import trials  # noqa: E402


class IsolateTransformations(unittest.TestCase):
    def test_r01_2(self):
        manifest = trials.load("manifest.json")
        # The frozen observations are exactly what the harness produces.
        self.assertEqual(trials.run(manifest), trials.load("observations.json"))

        wanted = {"dense-archive", "short-tests"}
        manifest["cases"] = [c for c in manifest["cases"] if c["id"] in wanted]
        rows = trials.run(manifest)["trials"]

        # One change per comparison.
        for row in rows:
            changed = [row["input_format"], row["output_format"]]
            self.assertEqual(changed.count("direct"), 2 if row["profile"] == "direct" else 1)

        def find(case_id, profile, name, pair="pair-a", source=rows):
            (row,) = [
                r
                for r in source
                if (r["case_id"], r["model_pair"], r["profile"]) == (case_id, pair, profile)
                and (profile == "direct" or r[profile + "_format"] == name)
            ]
            return row

        # The wrapper, schema and references are all counted: negative savings stay.
        direct = find("short-tests", "direct", None)
        wrapped = find("short-tests", "input", "schema")
        self.assertTrue(wrapped["quality"]["success"])
        self.assertGreater(wrapped["bytes"]["source"], direct["bytes"]["source"])
        self.assertGreater(wrapped["usage"]["cost_nanos"], direct["usage"]["cost_nanos"])
        (case,) = [c for c in manifest["cases"] if c["id"] == "short-tests"]
        sent = case["task"] + "\n" + formats.ENCODERS["schema.1"](case["statements"])
        self.assertEqual(
            wrapped["usage"]["main"]["input_tokens"], formats.TOKENIZERS["synthetic-a"](sent)
        )
        # An output profile pays for its instruction.
        self.assertGreater(
            find("short-tests", "output", "prose")["usage"]["main"]["input_tokens"],
            direct["usage"]["main"]["input_tokens"],
        )

        # One changed executable byte disqualifies an otherwise passing reply.
        def tampered(case, version):
            text = trials.replay(case, version)
            return text.replace("-mtime +30", "-mtime +3O") if version == "prose.1" else text

        self.assertTrue(find("dense-archive", "output", "prose")["quality"]["success"])
        broken = find(
            "dense-archive", "output", "prose", source=trials.run(manifest, tampered)["trials"]
        )
        self.assertFalse(broken["quality"]["success"])
        self.assertEqual(broken["quality"]["failures"], ["output:altered_bytes"])

        # The terse fixture reply also widens the permission.
        terse = find("dense-archive", "output", "keyword")["quality"]["failures"]
        self.assertIn("output:altered_scope", terse)

        # Order: seeded, and each arm starts once over as many repeats.
        arms = ["direct", "labeled", "schema"]
        starts = [trials.order(1, "case", "pair-a", arms, r)[0] for r in range(3)]
        self.assertEqual(sorted(starts), arms)
        self.assertEqual(
            trials.order(1, "case", "pair-a", arms, 0),
            trials.order(1, "case", "pair-a", arms[::-1], 0),
        )


if __name__ == "__main__":
    unittest.main()
