import json
import tempfile
import unittest
from pathlib import Path

from ops.multiselect_replay_enrichment import (
    file_digest,
    neutral_frame,
    sentence_examples,
    unique,
    verify_verbnet_crosswalk,
)


class ReplayEnrichmentTest(unittest.TestCase):
    def test_countable_article_comes_from_attested_usage(self):
        self.assertEqual(
            neutral_frame(
                "ecosystem", "noun", "N-COUNT", ["An ecosystem can recover."], []
            ),
            "an ecosystem",
        )
        self.assertIsNone(
            neutral_frame(
                "ecosystem", "noun", "N-COUNT", ["A healthy ecosystem can recover."], []
            ),
        )

    def test_a_possessive_only_witness_does_not_license_a_bare_noun(self):
        self.assertIsNone(
            neutral_frame(
                "seed", "noun", "N-COLL-UNCOUNT", ["His seed will inherit."], []
            ),
        )
        self.assertEqual(
            neutral_frame(
                "fermentation",
                "noun",
                "N-UNCOUNT-ABSTRACT",
                ["Yeast fermentation helps bread rise."],
                [],
            ),
            "fermentation",
        )

    def test_only_verified_monotransitive_uses_get_an_object_slot(self):
        examples = ["Farmers seed the fields."]
        self.assertEqual(
            neutral_frame("seed", "verb", "V-T-MONO", examples, ["seed the fields"]),
            "seed + object",
        )
        self.assertIsNone(
            neutral_frame("seed", "verb", "V-T-COMPLEX", examples, ["seed the fields"]),
        )

    def test_sentence_with_a_conflicting_link_is_not_a_witness(self):
        publication = {
            "entry_id": "entry",
            "lookup_document": {
                "draft": {"senses": [{"id": "wanted", "sentence_ids": ["shared"]}]},
                "sentence_resources": [
                    {
                        "id": "shared",
                        "draft": {
                            "variants": [
                                {
                                    "id": "sentence",
                                    "locale": "en-US",
                                    "content": {"text": "An ecosystem can recover."},
                                    "associations": [
                                        {
                                            "target": {
                                                "state": "linked",
                                                "target_entry_id": "entry",
                                                "target_sense_id": "other",
                                            }
                                        }
                                    ],
                                }
                            ]
                        },
                    }
                ],
            },
        }
        self.assertEqual(sentence_examples(publication, "wanted"), [])

    def test_crosswalk_requires_exactly_one_current_match(self):
        with self.assertRaisesRegex(ValueError, "source reading"):
            unique([], "source reading")
        with self.assertRaisesRegex(ValueError, "source reading"):
            unique([1, 2], "source reading")


class SourceCrosswalkTest(unittest.TestCase):
    def test_requires_a_matching_sense_key_and_same_version_class(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            frames = root / "frames"
            frames.mkdir()
            pb = frames / "seed.xml"
            pb.write_text("""<frameset><predicate><roleset id="seed.03">
              <aliases><alias pos="v">seed</alias></aliases>
              <roles><role><rolelinks>
                <rolelink class="classify-29.10" resource="VerbNet" version="verbnet3.3">theme</rolelink>
              </rolelinks></role></roles>
            </roleset></predicate></frameset>""")
            vn = root / "classify-29.10.xml"
            vn.write_text("""<VNCLASS ID="classify-29.10"><MEMBERS>
              <MEMBER name="seed" wn="seed%2:31:00"/>
            </MEMBERS></VNCLASS>""")
            sem = root / "pb-vn.json"
            sem.write_text(json.dumps({"seed.03": {"29.10": {"ARG1": "theme"}}}))
            idx = root / "index.sense"
            idx.write_text("seed%2:31:00:: 00658913 5 0\n")
            mapping = {
                "word": "seed",
                "pos": "verb",
                "roleset": "seed.03",
                "propbank_sha256": file_digest(pb),
                "synset": "00658913-v",
                "crosswalk": {
                    "class": "classify-29.10",
                    "version": "verbnet3.3",
                    "sense_key": "seed%2:31:00",
                    "verbnet_sha256": file_digest(vn),
                    "semlink_sha256": file_digest(sem),
                    "index_sha256": file_digest(idx),
                },
            }
            verify_verbnet_crosswalk(mapping, root, root, sem, idx)
            mapping["synset"] = "00179718-v"
            with self.assertRaisesRegex(ValueError, "WordNet reading"):
                verify_verbnet_crosswalk(mapping, root, root, sem, idx)


if __name__ == "__main__":
    unittest.main()
