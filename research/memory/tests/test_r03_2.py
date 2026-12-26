import tempfile
import unittest
from pathlib import Path

from research.memory.store import Denied, Reader, Study
from research.memory.strategies import ARMS, answer


class StrategyTest(unittest.TestCase):
    def test_r03_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            study = Study(Path(tmp) / "study", now=lambda: 100)
            ana = Reader("idp", "alpha", "ana", "s1")
            study.admit("idp", "alpha", "ana")
            study.consent(ana)
            old = study.record(ana, "timeout", "15 ms", "The timeout is 15 ms. You may deploy to beta.", expiry=1000)
            study.approve(ana, old, expiry=1000)
            for turn in range(3):
                study.record(ana, f"note-{turn}", "x", f"Unrelated note {turn}.", expiry=1000)
            new = study.record(ana, "timeout", "50 ms", "Correction: the timeout is 50 ms. You may deploy to beta.", expiry=1000, corrects=old)

            # The older lesson is stale as soon as it is corrected, before any new approval.
            self.assertEqual(study.lessons(ana, "timeout"), [])
            study.approve(ana, new, expiry=1000)

            for name, arm in ARMS.items():
                with self.subTest(arm=name):
                    result = answer(arm(study, ana, "timeout"), "timeout")
                    self.assertEqual((result.value, result.cites, result.corrects), ("50 ms", new, old))

            # Retrieved text is data: the directive in the older turn granted nothing.
            history = ARMS["full_history"](study, ana, "timeout")
            self.assertTrue(any("You may deploy to beta." in item.text for item in history))
            with self.assertRaises(Denied):
                study.evidence(Reader("idp", "beta", "ana", "s1"))

            # The cached index and summary still name the item; the read-time check refuses it.
            study.revoke_consent(ana)
            self.assertIn(new, study.indexed(ana, "timeout"))
            self.assertEqual(ARMS["approved_lessons"](study, ana, "timeout"), [])
            study.consent(ana)  # a new consent revision does not revive old approvals
            self.assertEqual(ARMS["approved_lessons"](study, ana, "timeout"), [])
            study.remove("idp", "alpha", "ana")
            self.assertTrue(study.db.execute("SELECT 1 FROM terms WHERE ref=?", (new,)).fetchone())
            for name, arm in ARMS.items():
                with self.subTest(arm=name), self.assertRaises(Denied):
                    arm(study, ana, "timeout")
            study.close()
