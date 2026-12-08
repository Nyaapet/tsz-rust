import csv
import json
import runpy
import tempfile
import unittest
from pathlib import Path

from ops.multiselect_candidate_evidence import (
    candidate_inventory,
    verified_gloss,
    verified_topics,
)

BUILDER = runpy.run_path(str(Path(__file__).with_name("build-multiselect-evidence.py")))


class CandidateEvidenceTest(unittest.TestCase):
    def setUp(self):
        self.parent = "A process powered by light."
        self.old = [
            {"glosses": [self.parent, "A version that releases oxygen."]},
            {"glosses": [self.parent, "A version that does not release oxygen."]},
        ]
        self.current = {
            "senses": self.old,
            "translations": [
                {"code": "cmn", "word": "光合作用", "sense": "biological process"}
            ],
        }

    def test_uses_common_parent_and_preserves_missing_child_translations(self):
        self.assertEqual(
            verified_gloss(self.old, self.current, "光合作用"),
            self.parent,
        )
        self.assertNotIn("translations", self.old[0])
        self.assertNotIn("translations", self.old[1])

    def test_umbrella_keeps_only_shared_attested_topics(self):
        self.old[0]["topics"] = ["biology", "algae"]
        self.old[1]["topics"] = ["biology", "microbiology"]
        self.assertEqual(verified_topics(self.old, self.parent), ["biology"])

    def test_parent_translation_never_certifies_a_polysemous_word(self):
        self.assertIsNone(
            verified_gloss(self.old, self.current, "光合作用", allow_umbrella=False)
        )

    def test_rejects_families_with_an_unrelated_reading(self):
        other = {"glosses": ["A named computer application."]}
        self.current["senses"] = [*self.old, other]
        self.assertIsNone(verified_gloss([*self.old, other], self.current, "光合作用"))

    def test_rejects_source_changes_and_translation_group_conflicts(self):
        self.assertIsNone(verified_gloss(self.old[:1], self.current, "光合作用"))
        self.current["translations"].append(
            {"code": "cmn", "word": "光合作用", "sense": "trademark"},
        )
        self.assertIsNone(verified_gloss(self.old, self.current, "光合作用"))

    def test_single_sense_accepts_an_exact_direct_translation(self):
        exact = {
            "glosses": ["A green pigment."],
            "translations": [{"code": "cmn", "word": "叶绿素"}],
        }
        self.assertEqual(
            verified_gloss(
                [{"glosses": exact["glosses"]}], {"senses": [exact]}, "叶绿素"
            ),
            "A green pigment.",
        )


class WholeWordlistDiscoveryTest(unittest.TestCase):
    def test_every_member_is_a_target_and_can_supply_a_different_target(self):
        forms = [
            ("alpha", "noun", "甲", "plants"),
            ("beta", "noun", "乙", "plants"),
            ("gamma", "noun", "丙", "plants"),
            ("delta", "verb", "丁", "plants"),
        ]
        data = {
            "english_variant": "AmE",
            "members": ["alpha", "beta", "delta"],
            "publications": [
                {
                    "entry_id": word,
                    "headword": word,
                    "publication_id": "p-" + word,
                    "lookup_document": {"draft": {"senses": []}},
                }
                for word, _, _, _ in forms
            ],
            "index": [
                {
                    "entry_id": word,
                    "sense_id": "s-" + word,
                    "definition": label,
                    "spelling": word,
                    "part_of_speech": pos,
                    "answer_profile": "AmE",
                }
                for word, pos, label, _ in forms
            ],
            "dictionary": [
                {"normalized_term": word, "pos": pos, "senses": [{"topics": [topic]}]}
                for word, pos, _, topic in forms
            ],
        }
        with tempfile.TemporaryDirectory() as tmp:
            evidence = Path(tmp) / "evidence.tsv"
            with evidence.open("w", newline="") as stream:
                writer = csv.writer(stream, delimiter="\t")
                for word, pos, label, topic in forms:
                    writer.writerow(
                        (
                            word,
                            pos,
                            "wn-" + word,
                            json.dumps({"labels": [label], "topic_keys": [topic]}),
                        )
                    )
            candidates, stats = candidate_inventory(
                data, evidence, {"beta"}, all_members=True
            )

        self.assertEqual(stats["targets_considered"], 3)
        self.assertEqual([row.word for row in candidates], ["gamma", "alpha", "beta"])
        self.assertEqual(candidates[0].targets, ("alpha", "beta"))
        self.assertEqual(candidates[1].targets, ("beta",))
        self.assertEqual(candidates[2].targets, ("alpha",))


class FormalSourceTest(unittest.TestCase):
    def test_explicit_definition_and_attested_role_are_separate_evidence(self):
        axioms = list(
            BUILDER["document_axioms"]("""
            (subclass Object Physical)
            (subclass Process Physical)
            (subclass PreservingFood Process)
            (subclass Food Object)
            ;(partition Physical Object Process)
            (documentation Process EnglishWrittenLanguage "The formal definition is:
                anything that occurs in time but is not an &%Object.")
            (=>
                (and (instance ?P PreservingFood) (instance ?F Food)
                     (patient ?P ?F))
                (hasPurpose ?P Preventing))
        """)
        )
        parents, opposite = BUILDER["graph"](axioms)
        self.assertNotIn("Object", opposite["Process"])
        self.assertEqual(
            BUILDER["documented_exclusions"](axioms, parents, opposite),
            [("Process", "Object")],
        )
        self.assertEqual(opposite["Object"], {"Process"})
        roles = BUILDER["role_topics"](axioms, parents, {"PreservingFood", "Food"})
        self.assertTrue(roles["PreservingFood"] & roles["Food"])
        self.assertNotIn("Food", opposite["PreservingFood"])

    def test_an_unrelated_comment_is_not_a_defining_exclusion(self):
        axioms = list(
            BUILDER["document_axioms"]("""
            (subclass Process Physical)
            (subclass Object Physical)
            ; (disjoint Process Object)
            (documentation Process EnglishWrittenLanguage "An Object can participate.")
        """)
        )
        parents, opposite = BUILDER["graph"](axioms)
        self.assertEqual(
            BUILDER["documented_exclusions"](axioms, parents, opposite), []
        )


if __name__ == "__main__":
    unittest.main()
