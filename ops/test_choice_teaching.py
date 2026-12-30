from unittest import TestCase

from ops.choice_quality.teaching_inventory import collect


class InventoryTest(TestCase):
    def test_attested_group_members_and_untrusted_suggestions_are_separated(self):
        rows = [
            dict(w="coach", pos="noun", level="B1", terms=["教师", "教员"]),
            dict(w="coach", pos="noun", level="B1", terms=["长途客车"]),
            dict(w="coach", pos="verb", level="B1", terms=["教师"]),
            dict(w="coach", pos="noun", level="B1", terms=["教师", "教员"]),
        ]
        linked, suggestions = collect(rows, {("noun", "职业"): {"教师", "农民", "水手"}})
        self.assertEqual(linked, {("noun", "职业", "B1", "coach", "教师")})
        self.assertEqual(suggestions, {("noun", "职业", "B1", "coach", "教员")})

    def test_no_unverified_content_promoted_across_senses(self):
        group = {("noun", "食物"): {"饼干", "面包", "牛奶"}}
        linked, pending = collect([dict(w="cookie", pos="noun", level="A2", terms=["浏览记录"])],group)
        self.assertFalse(linked or pending)
