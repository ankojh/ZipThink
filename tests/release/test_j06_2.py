"""J06.2: a clean install works against mocks alone, and an upgrade from the
previous release can be undone."""

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import ROOT, candidate, release  # noqa: E402
from release_drill import drill  # noqa: E402


class InstallUpgradeRollback(unittest.TestCase):
    def test_j06_2(self):
        out = candidate()
        manifest = json.loads((out / "manifest.json").read_text())
        program = next(out.glob(f"*-{release.TARGET}.tar.gz"))
        work = ROOT / "target/release-build"
        work.mkdir(parents=True, exist_ok=True)
        previous = release.previous_build(
            manifest["rollback_target"]["revision"], work
        )
        log = drill(out, program, previous, work)

        # The drill raises on any figure that is wrong; this is what it covered.
        clean = log["clean_install"]
        self.assertEqual(clean["traces_compared"], 2)
        self.assertEqual(clean["failed_expansion"]["reason"], "expansion_unverified")
        self.assertTrue(clean["failed_expansion"]["report_matches"])
        self.assertEqual(
            [step["step"] for step in log["upgrade_and_rollback"]],
            [
                "previous release serves",
                "damaged copy refused",
                "new release staged, not switched",
                "backup made and restored into an empty place",
                "upgrade interrupted before the switch",
                "previous release refuses the upgraded data and writes nothing",
                "previous release and data restored",
                "upgraded, history kept",
                "this release refuses a newer schema and writes nothing",
                "releases removed, data and configuration kept",
            ],
        )


if __name__ == "__main__":
    unittest.main()
