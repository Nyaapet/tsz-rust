from dataclasses import asdict
from unittest import TestCase

from ops.choice_quality.batch import evaluate
from ops.choice_quality.policy import Candidate, Draft
from ops.choice_quality.release import Audit


class BatchTest(TestCase):
    def setUp(self):
        pair = [
            Draft(
                "I visited the [bank] on Monday.",
                tuple(
                    Candidate(
                        x,
                        "pub" + x,
                        "meaning" + x,
                        "def" + x,
                        x,
                        zh,
                        "noun",
                        "A1",
                        region,
                    )
                    for x, zh in [
                        ("bank", "银行"),
                        ("school", "学校"),
                        ("hospital", "医院"),
                        ("temple", "寺庙"),
                    ]
                ),
                0,
                "A1",
                region,
            )
            for region in ("AmE", "BrE")
        ]
        self.source = {x.entry: x.publication for x in pair[0].options}
        self.record = {
            "prior": [asdict(x) for x in pair],
            "alternatives": [],
            "audits": [
                asdict(Audit(x.fingerprint(), (0, 0), True, True, (0,), (2, 2, 2, 1)))
                for x in pair
            ],
        }

    def test_unchanged_and_unavailable(self):
        self.assertEqual(evaluate(self.record, self.source)["state"], "keep")
        self.assertEqual(evaluate(self.record, {})["state"], "hold")
        self.assertEqual(
            evaluate(dict(self.record, audits=[]), self.source)["state"], "hold"
        )

    def test_missing_scope_inconsistent_review_and_malformed_prior_fail(self):
        for record in [
            dict(self.record, prior=[]),
            dict(self.record, prior=None),
            dict(self.record, audits=self.record["audits"] * 2),
        ]:
            with self.assertRaises(ValueError):
                evaluate(record, self.source)
