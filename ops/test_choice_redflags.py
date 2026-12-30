from unittest import TestCase

from ops.choice_quality.challenge import decision
from ops.choice_quality.redflags import Conflicts


class ConflictsTest(TestCase):
    def test_known_context_errors_with_different_options(self):
        rules = Conflicts.defaults()
        self.assertIn(
            "usage",
            rules.check(
                "speaker",
                "noun",
                "She is a fluent [speaker] of English.",
                ["发言者", "老师", "律师", "记者"],
            ),
        )
        self.assertIn(
            "usage",
            rules.check(
                "fighting",
                "adjective",
                "The [fighting] between the two groups ended.",
                ["战斗的", "闲置的", "快乐的", "时尚的"],
            ),
        )
        self.assertFalse(
            rules.check(
                "speaker",
                "noun",
                "The [speaker] stood on the stage.",
                ["发言者", "老师", "律师", "记者"],
            )
        )

    def test_repaired_readings_do_not_reintroduce_old_failures(self):
        rules = Conflicts.defaults()
        self.assertIn(
            "usage",
            rules.check(
                "family",
                "noun",
                "We visit my [family] every year.",
                ["家庭", "妈妈", "朋友", "叔叔"],
            ),
        )
        self.assertIn(
            "usage",
            rules.check(
                "yesterday",
                "noun",
                "She called [yesterday].",
                ["昨天", "今天", "明天", "夜间"],
            ),
        )
        self.assertIn(
            "semantic_veto",
            rules.check(
                "pack", "noun", "A [pack] of cards.", ["一套；一组", "包", "堆", "片"]
            ),
        )
        self.assertIn(
            "semantic_veto",
            rules.check(
                "uncomfortable",
                "adjective",
                "She felt [uncomfortable].",
                ["身体不舒服的", "紧张的", "活泼的", "快乐的"],
            ),
        )
        self.assertIn(
            "semantic_veto",
            rules.check(
                "silly",
                "adjective",
                "A [silly] mistake.",
                ["愚蠢的", "不必要的", "糟糕的", "滑稽的"],
            ),
        )
        self.assertFalse(
            rules.check(
                "family",
                "noun",
                "This [family] has three children.",
                ["家庭", "老师", "朋友", "邻居"],
            )
        )

    def test_same_idea_or_unsafe_contrast_veto_even_when_models_disagree(self):
        rules = Conflicts.defaults()
        for word, a, b in (
            ("ancient", "古代的", "古董的；古老的"),
            ("seminar", "研讨课", "课程"),
            ("notable", "值得注意的", "引人注目"),
            ("affordable", "价格合理的", "经济实惠的"),
            ("prime", "主要的", "关键的"),
            ("minor", "轻微的", "微小的"),
            ("course", "课程", "一节课"),
            ("lethargic", "无精打采的", "疲倦的；厌倦的"),
            ("originate", "起源", "开始；启动"),
            ("crisis", "危机", "问题"),
        ):
            with self.subTest(word=word):
                self.assertIn(
                    "semantic_veto",
                    rules.check(
                        word, "noun", f"a [{word}] example", [b, "公交车", "沙发", a]
                    ),
                )
        self.assertFalse(
            rules.check(
                "course",
                "noun",
                "a [course] in painting",
                ["课程", "练习", "考试", "演讲"],
            )
        )

    def test_evidence_does_not_promote_unknown_or_duplicate_indices(self):
        s = {"meaning": 1, "separate": 1, "all": "A"}
        t = {"clear": 1, "credible": "BC", "pick": "A"}
        self.assertFalse(decision("A", s, t))
        for changed in ["B", "AB", "BB", "", "?"]:
            self.assertIn("weak", decision("A", s, dict(t, credible=changed)))
        self.assertIn("answer_set", decision("A", dict(s, all="AD"), t))
        self.assertIn("usage", decision("A", dict(s, meaning=True), t))
