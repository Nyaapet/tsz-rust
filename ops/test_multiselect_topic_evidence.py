import csv
import json
import tempfile
import unittest
from pathlib import Path

from ops.multiselect_replay_enrichment import digest
from ops.multiselect_topic_evidence import attach_topics, verify_witnesses


class ReviewedTopicEvidenceTest(unittest.TestCase):
    def test_members_need_a_whole_term_in_the_reviewed_section(self):
        page = "Knife techniques\n• bâton\n• deseeding\n• dicing\n• basting\n"
        section = {"start": "• bâton", "end": "• basting"}
        verify_witnesses(page, section, ["dicing"])
        with self.assertRaisesRegex(ValueError, "seeding"):
            verify_witnesses(page, section, ["seeding"])
        with self.assertRaisesRegex(ValueError, "basting"):
            verify_witnesses(page, section, ["basting"])

    def test_appending_topic_preserves_other_readings_and_exclusion(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            before = root / "before.tsv"
            evidence = {
                "gloss": "cut into cubes",
                "topic_keys": ["sumo:Slicing"],
                "excludes": ["Abstract"],
                "classes": ["Cutting"],
                "near": [],
            }
            keys = [
                ("dice", "verb", "01256867-v"),
                ("cube", "verb", "01256867-v"),
                ("dice", "verb", "01256800-v"),
            ]
            with before.open("w", newline="", encoding="utf-8") as stream:
                csv.writer(stream, delimiter="\t").writerows(
                    (*row, json.dumps(evidence)) for row in keys
                )
            patches = {keys[0]: (digest(evidence["gloss"]), {"source:trial:knife"})}
            after = root / "after.tsv"
            attach_topics(before, after, patches)
            with after.open(encoding="utf-8") as stream:
                data = [
                    json.loads(line[3]) for line in csv.reader(stream, delimiter="\t")
                ]
            self.assertEqual(
                data[0],
                {**evidence, "topic_keys": ["source:trial:knife", "sumo:Slicing"]},
            )
            self.assertEqual(data[1:], [evidence, evidence])
            with self.assertRaisesRegex(ValueError, "gloss"):
                attach_topics(
                    before,
                    root / "stale.tsv",
                    {keys[0]: ("old", {"source:trial:knife"})},
                )


if __name__ == "__main__":
    unittest.main()
