import tempfile
import unittest
from pathlib import Path

from research.memory.store import Denied, Reader, Study


class IsolationTest(unittest.TestCase):
    def test_r03_1(self):
        with tempfile.TemporaryDirectory() as tmp:
            study = Study(Path(tmp) / "study", now=lambda: 100)
            alpha = Reader("idp", "alpha", "ana", "s1")
            beta = Reader("idp", "beta", "bo", "s1")
            refs = {}
            for who in (alpha, beta):
                study.admit(who.issuer, who.project, who.principal)
                study.consent(who)
                refs[who.project] = study.record(who, "timeout", "15 ms", "Use a 15 ms timeout.", expiry=1000)
                study.approve(who, refs[who.project], expiry=1000)

            found = study.lessons(alpha, "timeout")
            self.assertEqual([item.ref for item in found], [refs["alpha"]])
            lesson = found[0]
            self.assertEqual((lesson.project, lesson.issuer, lesson.scope), ("alpha", "idp", "timeout"))
            with self.assertRaises(Denied):  # ana is not a member of beta
                study.lessons(Reader("idp", "beta", "ana", "s1"), "timeout")

            # A second session gets the approved lesson but none of the session evidence.
            later = Reader("idp", "alpha", "ana", "s2")
            self.assertEqual(study.evidence(later), [])
            self.assertEqual([item.ref for item in study.lessons(later, "timeout")], [refs["alpha"]])
            self.assertEqual([item.ref for item in study.evidence(alpha)], [refs["alpha"]])

            # Evidence alone is not a lesson, and cross-session use needs its own consent.
            study.record(alpha, "retries", "2", "Retry twice.", expiry=1000)
            self.assertEqual(study.lessons(later, "retries"), [])
            study.admit("idp", "alpha", "cy")
            cy = Reader("idp", "alpha", "cy", "s9")
            private = study.record(cy, "region", "eu", "Run in eu.", expiry=1000)
            with self.assertRaises(Denied):
                study.approve(cy, private, expiry=1000)

            for field in ("issuer", "project", "principal", "session"):
                unscoped = Reader(**{**alpha.__dict__, field: ""})
                for read in (study.evidence, lambda r: study.lessons(r, "timeout")):
                    with self.assertRaises(Denied):
                        read(unscoped)
            with self.assertRaises(Denied):
                study.evidence(None)
            with self.assertRaises(Denied):  # same names under another issuer
                study.lessons(Reader("other-idp", "alpha", "ana", "s1"), "timeout")
            study.close()
