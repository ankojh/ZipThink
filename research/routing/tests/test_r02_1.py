import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from dataset import Refused, check_features, features, g02_decisions, load, read, split_of, validate_split  # noqa: E402


class ConsentedTrainingSet(unittest.TestCase):
    def test_r02_1(self):
        data, decisions = load(), g02_decisions()
        row = data.rows[0]
        vector = features(row, decisions[row["id"]])
        for name, reason in (("success", "future_outcome"), ("cost", "future_outcome"), ("prompt", "content"), ("note", "unknown_feature")):
            with self.assertRaises(Refused) as refused:
                check_features({**vector, name: 1})
            self.assertEqual((refused.exception.reason, refused.exception.name), (reason, name))

        train, test = data.partitions()
        with self.assertRaises(Refused) as refused:
            validate_split(train, test + [{**test[0], "id": "copy", "family": train[0]["family"]}])
        self.assertEqual(refused.exception.reason, "family_in_both_partitions")
        # The split on disk is the one these rows give.
        self.assertEqual(split_of(data), read("split.json"))

        gone = data.withdraw(ids=[train[0]["id"]])
        self.assertNotIn(train[0]["id"], [r["id"] for r in gone.rows])
        self.assertEqual(len(gone.rows), len(data.rows) - 1)
        self.assertNotEqual(gone.revision, data.revision)


if __name__ == "__main__":
    unittest.main()
