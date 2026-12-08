"""Narrow one replay structure to its published, sense-linked examples."""

import argparse
import json
import re
from collections import defaultdict
from pathlib import Path

from .multiselect_replay_enrichment import (
    american,
    key,
    replay_revision,
    sentence_examples,
    snapshot_id,
    unique,
    write_json,
)

DEFINITIONS = {"en_definition", "zh_definition"}


def surfaces_for(form_pos, sense, excluded):
    bound_groups = set(sense.get("form_group_ids") or ())
    if not bound_groups and sense.get("form_group_id"):
        bound_groups.add(sense["form_group_id"])
    eligible = {
        member["form_id"]
        for group in form_pos["form_groups"]
        if group["scope"] == "general" or group.get("id") in bound_groups
        for member in group["members"]
    }
    return {
        key(spelling)
        for form in form_pos["forms"]
        if form["id"] in eligible - excluded
        and (spelling := american(form["regional_variants"]).get("spelling"))
        and spelling.strip()
    }


def unique_occurrence(text, forms):
    token_chars = r"\w'’-"
    return (
        len(
            {
                match.span()
                for form in forms
                for match in re.finditer(
                    rf"(?<![{token_chars}]){re.escape(form)}(?![{token_chars}])",
                    key(text),
                )
            }
        )
        == 1
    )


def narrow(bundle, word, template):
    if bundle["version"] != 1 or bundle["english_variant"] != "AmE":
        raise ValueError("expected an AmE replay bundle")
    members = set(bundle["members"])
    publication = unique(
        (
            row
            for row in bundle["publications"]
            if row["entry_id"] in members and key(row["headword"]) == key(word)
        ),
        "published wordlist member",
    )
    doc = publication["learner_document"]
    pos, original = unique(
        (
            (pos, structure["id"])
            for pos in doc["meanings"]["pos"]
            for structure in pos["grammar_structures"]
            if any(
                variant["dialect"] in {"us", "common"}
                and key(variant["content"]["text"]) == key(template)
                for variant in structure["variants"]
            )
            and any(
                definition.get("grammar_structure_id") == structure["id"]
                and definition["definition_mode"] in DEFINITIONS
                for sense in pos["senses"]
                for definition in sense["definitions"]
            )
        ),
        "current bound structure",
    )
    form_pos = unique(
        (row for row in doc["forms"]["pos"] if row["pos_id"] == pos["pos_id"]),
        "published POS forms",
    )

    # A repeated sentence with a different approved reading is not evidence
    # that this exact example distinguishes the intended one.
    witnesses = {
        sense["id"]: sentence_examples(publication, sense["id"])
        for group in doc["meanings"]["pos"]
        for sense in group["senses"]
    }
    readings = defaultdict(set)
    for sense_id, examples in witnesses.items():
        for _, text in examples:
            readings[key(text)].add(sense_id)

    before = publication["publication_id"]
    updates = []
    audit = {
        "word": publication["headword"],
        "template": template,
        "source_publication": before,
        "source_structure": original,
        "contexts": [],
        "without_unique_witness": [],
    }
    excluded = set(doc.get("excluded_forms", ()))
    for sense in pos["senses"]:
        definitions = [
            row
            for row in sense["definitions"]
            if row["definition_mode"] in DEFINITIONS
            and row.get("grammar_structure_id") == original
        ]
        if not any(row["definition_mode"] == "zh_definition" for row in definitions):
            continue
        sid = sense["id"]
        forms = surfaces_for(form_pos, sense, excluded)
        choices = [
            (witness, text.strip())
            for witness, text in witnesses[sid]
            if 3 <= len(text.strip()) <= 500
            and readings[key(text)] == {sid}
            and unique_occurrence(text, forms)
        ]
        if not choices:
            audit["without_unique_witness"].append(sid)
            continue
        witness, text = min(choices, key=lambda x: (len(x[1]), key(x[1]), x[0]))
        structure = snapshot_id(before, f"replay:context:{original}:{sid}:{witness}")
        updates.append((definitions, structure, text))
        audit["contexts"].append(
            {
                "text": text,
                "sense_ids": [sid],
                "source_example": witness,
                "structure": structure,
            }
        )
    if audit["without_unique_witness"]:
        audit["contexts"] = []
        return audit

    for definitions, structure, text in updates:
        pos["grammar_structures"].append(
            {
                "id": structure,
                "variants": [
                    {
                        "id": snapshot_id(structure, "en-US"),
                        "dialect": "us",
                        "content": {"version": 2, "text": text, "annotations": []},
                    }
                ],
            }
        )
        for definition in definitions:
            definition["grammar_structure_id"] = structure
    if updates:
        _, after = replay_revision(publication, audit["contexts"])
        for row in bundle["index"]:
            if row["publication_id"] == before:
                row["publication_id"] = after
        audit["replay_publication"] = after
    return audit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", required=True, type=Path)
    parser.add_argument("--word", required=True)
    parser.add_argument("--template", required=True)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    bundle = json.loads(args.bundle.read_text())
    audit = narrow(bundle, args.word, args.template)
    args.output.mkdir(mode=0o700)
    write_json(args.output / "bundle.json", bundle)
    write_json(args.output / "audit.json", audit)


if __name__ == "__main__":
    main()
