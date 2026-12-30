from dataclasses import replace
from unittest import TestCase

from ops.choice_quality.frames import Frame, proposals
from ops.choice_quality.policy import Candidate


def noun(w, z):
    return Candidate(w, w + "-pub", w + "-s", w + "-d", w, z, "noun", "A1", "AmE")


class FramesTest(TestCase):
    def setUp(self):
        self.bank = [
            noun("bank", "银行"),
            noun("school", "学校"),
            noun("cafe", "咖啡馆"),
            noun("hospital", "医院"),
            noun("cinema", "电影院"),
        ]
        self.frame = Frame(
            "place",
            "noun",
            "We passed the {word} on our way home.",
            {
                "school": "学校",
                "bank": "银行",
                "cafe": "咖啡馆",
                "hospital": "医院",
                "cinema": "电影院",
            },
        )

    def test_member_is_a_reading_not_a_spelling(self):
        self.assertFalse(self.frame.matches(noun("bank", "河岸")))
        self.assertFalse(self.frame.matches(replace(self.bank[0], pos="verb")))
        self.assertTrue(self.frame.matches(noun("cafe", "咖啡馆；小餐馆")))
        self.assertFalse(self.frame.matches(noun("school", "学校教育")))

    def test_only_published_alternatives_in_same_family(self):
        one = proposals(
            self.bank[0], self.bank[1:] + [noun("dog", "狗")], "A1", [self.frame], 2
        )
        self.assertEqual(len(one), 2)
        for item in one:
            self.assertEqual(item.options[item.key], self.bank[0])
            self.assertNotIn("dog", [o.word for o in item.options])
            self.assertEqual(item.prompt, "We passed the [bank] on our way home.")
        self.assertEqual(
            one,
            proposals(
                self.bank[0], list(reversed(self.bank[1:])), "A1", [self.frame], 2
            ),
        )

    def test_no_level_promotion_to_fill_a_hole(self):
        few = self.bank[1:3] + [replace(self.bank[3], level="A2")]
        self.assertEqual(proposals(self.bank[0], few, "A1", [self.frame], 1), [])
