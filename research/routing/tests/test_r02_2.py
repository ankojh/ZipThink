import copy
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from dataset import Refused, g02_decisions, load, read  # noqa: E402
from predictor import Replay, choose, fit  # noqa: E402


class PredictorBehindTheRules(unittest.TestCase):
    def test_r02_2(self):
        data, decisions, outcomes = load(), g02_decisions(), read("outcomes.json")["outcomes"]
        model = fit(data, read("split.json"), decisions, outcomes)
        row = next(r for r in data.partitions()[1] if "outsider" in decisions[r["id"]]["rejected"]
                   and decisions[r["id"]]["selected"])
        decision = decisions[row["id"]]

        # Nothing reaches the threshold, so G02 decides.
        unsure = {**model, "threshold": 1.0}
        self.assertEqual(choose(unsure, row, decision), (decision["selected"], "rules", "low_confidence"))

        # A predictor that insists on a route G02 refused gets G02's route.
        forced = lambda eligible, features, model: [("outsider", 1.0)]
        route, source, reason = choose(model, row, decision, forced)
        self.assertEqual((route, source, reason), (decision["selected"], "rules", "forbidden_recommendation"))
        replay = Replay(decisions, outcomes)
        replay.call(row["id"], route)
        with self.assertRaises(Refused):
            replay.call(row["id"], "outsider")
        self.assertEqual(replay.calls, [(row["id"], decision["selected"])])

        # New prices: the frozen inputs are refused, and so is the model.
        repriced = copy.deepcopy(row)
        repriced["features"]["price_revision"] = "routing-rates-synthetic-2"
        with self.assertRaises(Refused) as refused:
            choose(model, repriced, decision)
        self.assertEqual(refused.exception.reason, "stale_price")
        refrozen = {**decision, "rate_version": "routing-rates-synthetic-2"}
        self.assertEqual(choose(model, repriced, refrozen), (decision["selected"], "rules", "stale_price"))


if __name__ == "__main__":
    unittest.main()
