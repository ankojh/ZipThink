import json
import tempfile
import unittest
from pathlib import Path

from research.memory.store import CrossProjectRead, Reader, Study
from research.memory.strategies import ARMS
from research.memory.trial import FIXTURE, report, run


class CleanupTest(unittest.TestCase):
    def test_r03_3(self):
        with tempfile.TemporaryDirectory() as tmp:
            normal = Path(tmp) / "normal.db"
            normal.write_bytes(b"ordinary request data")
            root = Path(tmp) / "study"
            clock = [100]
            study = Study(root, now=lambda: clock[0])
            ana = Reader("idp", "alpha", "ana", "s1")
            study.admit("idp", "alpha", "ana")
            study.consent(ana)
            ref = study.record(ana, "timeout", "zebra-ms", "Use the zebra timeout.", expiry=1000)
            study.approve(ana, ref, expiry=1000)
            export = study.export(ana, "lessons")
            self.assertIn("zebra", export.read_text())
            for arm in ARMS.values():
                self.assertEqual([item.ref for item in arm(study, ana, "timeout")], [ref])

            study.withdraw(ana, ref)
            for name, arm in ARMS.items():
                with self.subTest(arm=name):
                    self.assertEqual(arm(study, ana, "timeout"), [])
            self.assertEqual(study.indexed(ana, "timeout"), [])
            self.assertEqual(json.loads(export.read_text()), [])
            for path in root.rglob("*"):
                if path.is_file():
                    self.assertNotIn(b"zebra", path.read_bytes(), path.name)

            # Expiry removes content too.
            brief = study.record(ana, "region", "yak-1", "Use yak-1.", expiry=200)
            study.approve(ana, brief, expiry=1000)
            study.export(ana, "lessons")
            clock[0] = 200
            self.assertEqual(study.lessons(ana, "region"), [])
            self.assertNotIn("yak", export.read_text())

            # One cross-project candidate stops the whole trial.
            bo = Reader("idp", "beta", "bo", "s1")
            study.admit("idp", "beta", "bo")
            foreign = study.record(bo, "timeout", "9 ms", "Beta only.", expiry=1000)
            # Fault injection: a corrupt index files the beta source under alpha.
            study.db.execute("INSERT INTO terms VALUES('idp','alpha','timeout',?)", (foreign,))
            with self.assertRaises(CrossProjectRead):
                ARMS["selected_retrieval"](study, ana, "timeout")
            with self.assertRaises(CrossProjectRead):
                study.evidence(bo)
            self.assertTrue(study.halted)
            study.purge()
            self.assertFalse(root.exists())
            self.assertEqual(normal.read_bytes(), b"ordinary request data")

            observations = run(Path(tmp) / "trial", FIXTURE)
            first = report(observations)
            replayed = json.loads(json.dumps(observations))
            self.assertEqual(report(replayed), first)
            saved = json.loads((FIXTURE.parent / "observations.json").read_text())
            self.assertEqual(report(saved), first)  # the committed figures still reproduce
            self.assertFalse((Path(tmp) / "trial").exists())
            for text in json.loads(FIXTURE.read_text())["private_markers"]:
                self.assertNotIn(text, json.dumps([observations, first]))
            self.assertEqual(set(first["arms"]), set(ARMS))
            self.assertEqual(first["exposure"], {"model_calls": 0, "known_cost_usd": 0, "unknown_charges": 0})
