"""Regression tests for the offline single-choice quality policy."""

from dataclasses import replace
from unittest import TestCase

from ops.choice_quality.policy import (
    Candidate,
    Draft,
    Evidence,
    assess,
    choose,
    confusable,
    filter_pool,
    mask,
)


def word(name, meaning):
    return Candidate(
        name,
        "pub-" + name,
        "sense-" + name,
        "def-" + name,
        name,
        meaning,
        "noun",
        "A1",
        "AmE",
    )


class QualityTest(TestCase):
    def setUp(self):
        self.rows = tuple(
            word(*a)
            for a in (
                ("museum", "博物馆"),
                ("school", "学校"),
                ("hospital", "医院"),
                ("cinema", "电影院"),
            )
        )
        self.item = Draft("We visited a [museum] yesterday.", self.rows, 0, "A1", "AmE")

    def evidence(self, item=None):
        return Evidence(
            (item or self.item).fingerprint(),
            (True, False, False, False),
            (True, True, True, True),
            (True, True, True, True),
            True,
            True,
        )

    def test_old_near_synonyms(self):
        self.assertTrue(
            confusable(
                word("affordable", "价格合理的"),
                replace(word("cheap", "经济实惠的；省钱的"), aliases=("价格合理",)),
            )
        )
        self.assertTrue(
            confusable(
                replace(word("ancient", "古代的"), aliases=("古老的",)),
                word("old", "古董的；古老的"),
            )
        )
        self.assertTrue(
            confusable(word("seminar", "研讨课"), word("course", "课；一节课"))
        )
        self.assertFalse(confusable(self.rows[0], self.rows[1]))

    def test_filter_respects_publication_identity_and_context(self):
        good = self.rows[1]
        items = [
            good,
            good,
            replace(good, level="B1"),
            replace(good, region="BrE"),
            replace(good, word="visit", context_only=True),
            replace(good, publication=""),
            replace(good, pos="verb"),
            replace(good, entry="museum"),
            replace(good, word="yesterday"),
        ]
        self.assertEqual([good], filter_pool(self.item, items))

    def test_no_answer_in_masked_view(self):
        self.assertEqual("We visited a ____ yesterday.", mask(self.item.prompt))
        for text in ["No marker", "A [cat] and a [cat]", "[]", "[a [cat]]"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                mask(text)

    def test_missing_or_uncertain_meanings_and_other_acceptable_answers_block(self):
        self.assertIn("missing_evidence", assess(self.item, None))
        for values in [
            (True, True, False, False),
            (True, None, False, False),
            (False, True, False, False),
            (True, False),
            (1, False, False, False),
        ]:
            self.assertIn(
                "answer_set",
                assess(self.item, replace(self.evidence(), accepted=values)),
            )

    def test_two_plausible_distractors_must_also_match_the_role(self):
        # Under separate counts each view has two, but the intersection has one.
        ev = replace(
            self.evidence(),
            role=(True, True, False, True),
            fits=(True, True, True, False),
        )
        self.assertIn("weak", assess(self.item, ev))
        self.assertIn(
            "weak", assess(self.item, replace(ev, role=(False, True, True, True)))
        )
        self.assertEqual(
            (), assess(self.item, replace(ev, role=(True, True, True, False)))
        )

    def test_word_sense_binding_and_collision_between_distractors(self):
        self.assertIn("usage", assess(self.item, replace(self.evidence(), usage=False)))
        self.assertIn(
            "overlap", assess(self.item, replace(self.evidence(), distinct=False))
        )
        collision = replace(
            self.item, options=self.rows[:3] + (word("clinic", "医院；诊所"),)
        )
        self.assertIn("overlap", assess(collision, self.evidence(collision)))

    def test_version_change_requires_fresh_reviews(self):
        for item in (
            replace(self.item, prompt="That [museum] is large."),
            replace(
                self.item,
                options=tuple(replace(w, publication="new") for w in self.rows),
            ),
            replace(self.item, region="BrE"),
            replace(self.item, key=1),
        ):
            self.assertIn("stale", assess(item, self.evidence()))

    def test_keep_verified_prior_and_separate_region(self):
        other = replace(self.item, prompt="We visited the [museum] on Monday.")
        evidence = {x.fingerprint(): self.evidence(x) for x in (self.item, other)}
        self.assertEqual(self.item, choose(self.item, [other], evidence))
        self.assertEqual(
            other,
            choose(self.item, [other], {other.fingerprint(): self.evidence(other)}),
        )
        wrong = replace(other, level="A2")
        self.assertIsNone(
            choose(self.item, [wrong], {wrong.fingerprint(): self.evidence(wrong)})
        )
        self.assertIsNone(choose(self.item, [other], {}))

    def test_position_does_not_determine_the_answer(self):
        item = replace(
            self.item,
            key=2,
            options=(self.rows[1], self.rows[2], self.rows[0], self.rows[3]),
        )
        self.assertEqual(
            (),
            assess(
                item, replace(self.evidence(item), accepted=(False, False, True, False))
            ),
        )
