import copy
import unittest

from ops.multiselect_context_replay import narrow


def publication(second_sentence="Please seed the peppers before chopping them."):
    entry_id = "11111111-1111-4111-8111-111111111111"
    publication_id = "22222222-2222-4222-8222-222222222222"
    senses, links, resources = [], [], []
    for i, text in enumerate(
        ("Farmers seed the fields in spring.", second_sentence), 1
    ):
        senses.append(
            {
                "id": f"sense-{i}",
                "definitions": [
                    {
                        "id": f"definition-{i}",
                        "definition_mode": "zh_definition",
                        "grammar_structure_id": "broad",
                    },
                ],
            }
        )
        links.append({"id": f"sense-{i}", "sentence_ids": [f"sentence-{i}"]})
        resources.append(
            {
                "id": f"sentence-{i}",
                "draft": {
                    "variants": [
                        {
                            "id": f"variant-{i}",
                            "locale": "en-US",
                            "content": {"text": text},
                        }
                    ]
                },
            }
        )
    return {
        "version": 1,
        "english_variant": "AmE",
        "members": [entry_id],
        "publications": [
            {
                "entry_id": entry_id,
                "publication_id": publication_id,
                "headword": "seed",
                "revision": 1,
                "lifecycle_revision": 1,
                "lookup_document": {
                    "draft": {"senses": links},
                    "sentence_resources": resources,
                },
                "learner_document": {
                    "forms": {
                        "pos": [
                            {
                                "pos": "verb",
                                "pos_id": "verb-pos",
                                "form_groups": [
                                    {
                                        "scope": "general",
                                        "members": [{"form_id": "base"}],
                                    }
                                ],
                                "forms": [
                                    {
                                        "id": "base",
                                        "regional_variants": {
                                            "us": {"spelling": "seed"}
                                        },
                                    }
                                ],
                            }
                        ]
                    },
                    "meanings": {
                        "pos": [
                            {
                                "pos_id": "verb-pos",
                                "senses": senses,
                                "grammar_structures": [
                                    {
                                        "id": "broad",
                                        "variants": [
                                            {
                                                "dialect": "us",
                                                "content": {"text": "seed + object"},
                                            }
                                        ],
                                    }
                                ],
                            }
                        ]
                    },
                },
            }
        ],
        "index": [{"publication_id": publication_id}],
    }


class ContextReplayTest(unittest.TestCase):
    def test_published_examples_get_separate_existing_sense_bindings(self):
        bundle = publication()
        before = copy.deepcopy(bundle)
        result = narrow(bundle, "seed", "seed + object")
        self.assertEqual(
            [row["text"] for row in result["contexts"]],
            [
                "Farmers seed the fields in spring.",
                "Please seed the peppers before chopping them.",
            ],
        )
        self.assertTrue(all(len(row["sense_ids"]) == 1 for row in result["contexts"]))
        pos = bundle["publications"][0]["learner_document"]["meanings"]["pos"][0]
        self.assertEqual(pos["grammar_structures"][0]["id"], "broad")
        self.assertEqual(
            len({s["definitions"][0]["grammar_structure_id"] for s in pos["senses"]}),
            2,
        )
        self.assertNotEqual(
            bundle["index"][0]["publication_id"], before["index"][0]["publication_id"]
        )
        self.assertEqual(bundle["members"], before["members"])

    def test_same_text_linked_to_multiple_senses_does_not_get_split(self):
        bundle = publication("Farmers seed the fields in spring.")
        before = copy.deepcopy(bundle)
        result = narrow(bundle, "seed", "seed + object")
        self.assertEqual(result["contexts"], [])
        self.assertEqual(bundle, before)

    def test_different_target_word_is_not_created_from_a_sentence(self):
        bundle = publication("Please reseed the field.")
        before = copy.deepcopy(bundle)
        self.assertEqual(narrow(bundle, "seed", "seed + object")["contexts"], [])
        self.assertEqual(bundle, before)


if __name__ == "__main__":
    unittest.main()
