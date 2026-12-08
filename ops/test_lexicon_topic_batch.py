import csv
import json
import tempfile
import unittest
from pathlib import Path

from ops.lexicon_topic_batch import (
    attested_forms,
    grouped_label,
    project_reading,
    reviewed_synset_label,
    write_evidence,
)
from ops.multiselect_replay_enrichment import digest


class TopicBatchSourceTest(unittest.TestCase):
    def test_selected_translation_stays_on_its_attested_reading(self):
        first = {"glosses": ["A microorganism."], "topics": ["biology"]}
        second = {"glosses": ["A froth."]}
        reference = {
            "senses": [first, second],
            "translations": [
                {"code": "cmn", "sense": "fungus", "word": "酵母"},
                {"code": "cmn", "sense": "froth", "word": "酵母"},
            ],
        }
        data = project_reading(
            reference, "酵母", "fungus", digest(first["glosses"][-1])
        )
        self.assertEqual(data[0]["translations"], [{"code": "cmn", "word": "酵母"}])
        self.assertEqual(data[1], second)
        self.assertNotIn("translations", first)

    def test_malformed_unattested_or_duplicate_readings_fail(self):
        sense = {"glosses": ["A single sugar."]}
        ref = {
            "senses": [sense, sense],
            "translations": [{"code": "cmn", "sense": "sugar", "word": "葡萄糖"}],
        }
        with self.assertRaises(ValueError):
            project_reading(ref, "葡萄糖", "sugar", digest("A single sugar."))
        self.assertFalse(
            grouped_label(
                [{"code": "cmn", "sense": "sugar", "note": "see 葡萄糖"}],
                "葡萄糖",
                "sugar",
            )
        )

    def test_dictionary_note_must_explicitly_start_with_the_label(self):
        self.assertTrue(
            grouped_label(
                [{"code": "cmn", "sense": "sugar", "note": "葡萄糖 (pútáotáng)"}],
                "葡萄糖",
                "sugar",
            )
        )


class ReviewedVerbEvidenceTest(unittest.TestCase):
    def test_new_label_is_bound_only_to_the_reviewed_wordnet_reading(self):
        entry = {
            "word": "irrigate",
            "chinese_label": "灌溉",
            "wordnet_gloss_sha256": digest("Supply with water."),
        }
        reading = {"gloss": "Supply with water.", "labels": []}
        self.assertEqual(reviewed_synset_label(entry, reading, []), "灌溉")
        with self.assertRaisesRegex(ValueError, "gloss"):
            reviewed_synset_label(entry, {"gloss": "Wash a wound.", "labels": []}, [])
        with self.assertRaisesRegex(ValueError, "another"):
            reviewed_synset_label(entry, reading, [{"labels": ["灌溉"]}])

    def test_verb_forms_must_be_attested_with_the_specific_form_type(self):
        records = [
            {
                "forms": [
                    {"form": "sowed", "tags": ["past"]},
                    {"form": "sown", "tags": ["participle", "past"]},
                ],
            }
        ]
        expected = {"past_tense": "sowed", "past_participle": "sown"}
        self.assertEqual(attested_forms(expected, records), expected)
        with self.assertRaisesRegex(ValueError, "past_participle"):
            attested_forms({"past_participle": "sowed"}, records)

    def test_release_adds_the_label_only_to_the_selected_word_and_reading(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            evidence = root / "original.tsv"
            batch = root / "batch.json"
            batch.write_text("{}", encoding="utf-8")
            reading = {
                "labels": [],
                "topic_keys": ["sumo:Irrigating"],
                "excludes": ["Abstract"],
            }
            keys = (
                ("irrigate", "verb", "00228236-v"),
                ("water", "verb", "00228236-v"),
                ("irrigate", "verb", "00079951-v"),
            )
            with evidence.open("w", encoding="utf-8", newline="") as stream:
                csv.writer(stream, delimiter="\t").writerows(
                    (*row, json.dumps(reading)) for row in keys
                )
            output = root / "augmented"
            write_evidence(output, evidence, {}, {keys[0]: "灌溉"}, batch)
            with (output / "evidence.tsv").open(encoding="utf-8") as stream:
                actual = {
                    (word, pos, synset): json.loads(row)
                    for word, pos, synset, row in csv.reader(stream, delimiter="\t")
                }
            self.assertEqual(actual[keys[0]], {**reading, "labels": ["灌溉"]})
            self.assertEqual([actual[row] for row in keys[1:]], [reading, reading])


if __name__ == "__main__":
    unittest.main()
