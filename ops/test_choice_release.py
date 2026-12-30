from dataclasses import replace
from unittest import TestCase

from ops.choice_quality.policy import Candidate, Draft
from ops.choice_quality.release import Audit, result, select_pair
from ops.choice_quality.witness import substitution


class ReleaseTest(TestCase):
    def setUp(self):
        opts = tuple(
            Candidate(x, "p" + x, x, x, x, y, "noun", "A1", "AmE")
            for x, y in zip(
                ["school", "bank", "temple", "cafe"],
                ["学校", "银行", "寺庙", "咖啡馆"],
                strict=True,
            )
        )
        us = Draft("I visited the [school] yesterday.", opts, 0, "A1", "AmE")
        uk = replace(
            us, options=tuple(replace(x, region="BrE") for x in opts), region="BrE"
        )
        self.pair = (us, uk)
        self.stamps = {
            x.fingerprint(): Audit(
                x.fingerprint(), (0, 0), True, True, (0,), (2, 2, 2, 0)
            )
            for x in self.pair
        }
        self.live = {c.entry: c.publication for c in opts}

    def test_stale_peer_and_incomplete_receipts_block_both_regions(self):
        self.assertEqual(select_pair(self.pair, [], self.stamps, self.live), self.pair)
        self.assertIsNone(
            select_pair(self.pair, [], self.stamps, dict(self.live, bank="changed"))
        )
        self.assertIsNone(select_pair(self.pair, [], {}, self.live))
        for key in self.stamps:
            stamp = self.stamps[key]
            for change in (
                {"third": (0, 2)},
                {"solves": (0, 1)},
                {"match": False},
                {"fair": False},
                {"substitutions": (2, 2, 1, 0)},
                {"fingerprint": "previous"},
                {"solves": (0, False)},
                {"substitutions": (2, 2, 2, 9)},
            ):
                with self.subTest(change=change):
                    self.assertIsNone(
                        select_pair(
                            self.pair,
                            [],
                            {**self.stamps, key: replace(stamp, **change)},
                            self.live,
                        )
                    )

    def test_position_preserved_and_never_restore_expired_questions(self):
        us, uk = self.pair
        self.assertEqual("I visited the [temple] yesterday.", substitution(us, 2)["s"])
        self.assertTrue(result(us, self.stamps[uk.fingerprint()], self.live))
        self.assertIsNone(select_pair(None, [self.pair], self.stamps, {}))
        self.assertIsNone(select_pair(None, [(uk, us)], self.stamps, self.live))
