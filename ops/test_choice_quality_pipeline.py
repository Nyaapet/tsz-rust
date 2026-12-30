"""Integration contracts between proposal, review and frozen selection."""

from dataclasses import replace
from unittest import TestCase

from ops.choice_quality.pipeline import best, joins, pair_scope, propose, review_batch
from ops.choice_quality.policy import Candidate, Draft


def make(c, label):
    return Candidate(c, "P" + c, "S" + c, "id" + c, c, label, "noun", "A1", "AmE")


class PipelineTest(TestCase):
    def setUp(self):
        self.correct = make("table", "桌子")
        self.others = [make("chair", "椅子"), make("lamp", "台灯"), make("bed", "床")]
        self.item = Draft(
            "I moved the [table] yesterday.",
            (self.correct, *self.others),
            0,
            "A1",
            "AmE",
        )
        self.rows = [self.item]
        self.verdicts = {
            kind: review_batch(kind, self.rows) for kind in ("mask", "sense", "bind")
        }

    def verdict(self, kind, **attrs):
        return dict(i=self.verdicts[kind][0]["i"], **attrs)

    def test_bad_choices_do_not_fall_back_to_positions(self):
        for wrong in (
            [0, 2, 3],
            [1, 1, 2],
            [1, 2, 4],
            [1, 2, True],
            [1, 2],
            [1, "2", 3],
        ):
            self.assertIsNone(
                propose(
                    self.correct,
                    self.others,
                    "I moved the table yesterday.",
                    wrong,
                    "A1",
                )
            )
        q = propose(
            self.correct, self.others, "I moved the table yesterday.", [1, 2, 3], "A1"
        )
        self.assertEqual(q.options[q.key], self.correct)
        self.assertEqual(q.prompt, self.item.prompt)
        self.assertIsNone(
            propose(
                self.correct, self.others, "The timetable changed.", [1, 2, 3], "A1"
            )
        )

    def test_blind_contract_never_sends_key_or_word_position(self):
        m = self.verdicts["mask"][0]
        self.assertNotIn("table", m["s"])
        self.assertEqual(set(m), {"i", "s", "p", "choices"})
        self.assertEqual(len(m["choices"]), 4)
        self.assertEqual(
            set(self.verdicts["sense"][0]), {"i", "s", "p", "l", "options"}
        )
        self.assertNotEqual(m["i"], self.verdicts["sense"][0]["i"])

    def test_fail_closed_with_duplicate_missing_or_stale_responses(self):
        m = self.verdict("mask", fits="1111", role="1111")
        s = self.verdict("sense", match="1000", natural=1, distinct=1)
        b = self.verdict("bind", usage=1, fair=1)
        ev = joins(self.rows, [m], [s], [b])
        self.assertEqual(best(self.rows, ev), self.item)
        for responses in [
            ([m, m], [s], [b]),
            ([m], [s], []),
            ([m], [s, s], [b]),
            ([m], [dict(s, match="10?0")], [b]),
            ([m], [s], [dict(b, fair=0)]),
            ([m], [s], [dict(b, usage="true")]),
        ]:
            self.assertIsNone(best(self.rows, joins(self.rows, *responses)))
        updated = replace(self.item, prompt="We moved the [table] yesterday.")
        self.assertIsNone(best([updated], ev))

    def test_region_pair_requires_the_same_four_senses(self):
        uk = replace(
            self.item,
            region="BrE",
            options=tuple(replace(x, region="BrE") for x in self.item.options),
        )
        self.assertTrue(pair_scope(self.item, uk))
        self.assertFalse(pair_scope(self.item, self.item))
        self.assertFalse(pair_scope(self.item, replace(uk, key=1)))
        self.assertFalse(
            pair_scope(
                self.item,
                replace(
                    uk,
                    options=uk.options[:3] + (replace(uk.options[3], meaning="other"),),
                ),
            )
        )
