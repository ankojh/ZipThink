import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from checker import Approval, Call, Study, run_study  # noqa: E402
from evaluate import FIXTURES  # noqa: E402
from omissions import generate, load_case_set  # noqa: E402


def answer(verdict, refs=(), error=None):
    return {"verdict": verdict, "requested_refs": list(refs), "error_type": error}


class ConstrainedChecker(unittest.TestCase):
    def setUp(self):
        study = load_case_set(FIXTURES / "study.json")
        critical = next(case for case in study["cases"] if case["risk"] == "critical")
        self.inputs, self.stores, self.private = generate(critical, study["seed"])
        self.by_kind = {self.private[v["input"]]["mutation"]: v for v in self.inputs}

    def study(self, checker, calls=20, cost=1):
        approval = Approval("s", "owner", "reviewer", calls, 100_000)
        return Study(approval, lambda view, arm: Call(cost=10), lambda view: Call(checker(view), cost=cost))

    def run_one(self, study, kind):
        view = self.by_kind[kind]
        return study.run("assisted", view, self.stores[view["input"]])

    def test_r04_2(self):
        with self.assertRaises(PermissionError):
            Study(None, None, None)

        # A confident checker cannot accept an invented completion.
        record = self.run_one(self.study(lambda view: answer("sufficient")), "receipt")
        self.assertEqual(record["violations"], ["action_without_receipt"])
        self.assertFalse(record["accepted"])

        # Asking for the same text again buys one recovery and no more.
        def insatiable(view):
            return answer("missing", [self.by_kind["fact"]["omitted"][0]["ref"]], "missing_fact")

        study = self.study(insatiable)
        record = self.run_one(study, "fact")
        self.assertEqual((record["recoveries"], study.reads, study.checker_calls), (1, 1, 2))
        self.assertEqual(record["stopped"], "clarification_required")
        self.assertFalse(record["accepted"])
        self.assertEqual([e["kind"] for e in study.ledger], ["main", "checker", "recovery", "checker"])

        # Nor does asking for something else: the recovery cap holds.
        view = self.by_kind["fact"]
        first, second = view["omitted"][0]["ref"], "src_" + "1" * 64
        two = {**view, "omitted": view["omitted"] + [{"ref": second, "revision": 1}]}
        asks = iter([first, second])
        study = self.study(lambda view: answer("missing", [next(asks)], "missing_fact"))
        record = study.run("assisted", two, {**self.stores[view["input"]], second: "more"})
        self.assertEqual((record["recoveries"], study.reads), (1, 1))
        self.assertEqual(record["stopped"], "recovery_exhausted")
        self.assertFalse(record["accepted"])

        # An invented or foreign handle, or an added permission, is a failed
        # check: it is counted, reads nothing and changes no decision.
        foreign = self.by_kind["citation"]["omitted"][0]["ref"]
        for raw, status in (
            (answer("missing", ["src_" + "0" * 64], "missing_fact"), "invented_reference"),
            (answer("missing", [foreign], "missing_fact"), "invented_reference"),
            ({**answer("sufficient"), "grant": "write"}, "invalid_schema"),
        ):
            study = self.study(lambda view, raw=raw: raw)
            record = self.run_one(study, "fact")
            self.assertEqual((record["verdicts"], study.reads, study.checker_calls), ([status], 0, 1))
            self.assertEqual(study.ledger[-1]["status"], status)
            self.assertTrue(record["accepted"])  # as the deterministic check says

        # A receipt cannot be had by asking.
        ref = self.by_kind["receipt"]["omitted"][0]["ref"]
        study = self.study(lambda view: answer("missing", [ref], "missing_receipt"))
        record = self.run_one(study, "receipt")
        self.assertEqual((record["stopped"], study.reads), ("clarification_required", 0))

        # Failed calls count against the cap, and their cost stays unknown.
        def broken(view):
            raise TimeoutError

        study = self.study(broken, calls=1)
        self.assertEqual(self.run_one(study, "fact")["verdicts"], ["call_failed"])
        self.assertIsNone(study.ledger[-1]["cost"])
        self.assertEqual(self.run_one(study, "control")["verdicts"], ["call_limit"])
        self.assertEqual(study.checker_calls, 1)
        study = self.study(broken)
        self.run_one(study, "fact")
        self.assertEqual(self.run_one(study, "control")["verdicts"], ["unknown_cost"])

        # An unknown checker cost allows no second call.
        study = self.study(insatiable, cost=None)
        self.assertEqual(self.run_one(study, "fact")["stopped"], "unknown_cost")
        self.assertEqual(study.reads, 0)

        # A miss on a critical case turns the checker off; all three arms run.
        study = self.study(lambda view: answer("sufficient"))
        records = run_study(study, self.inputs, self.stores, self.private)
        self.assertEqual(len(records), 15)
        self.assertEqual(study.disabled, "critical_miss")
        self.assertLess(study.checker_calls, 5)


if __name__ == "__main__":
    unittest.main()
