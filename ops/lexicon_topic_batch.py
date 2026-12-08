"""Prepare an isolated lexicon batch from pinned learner entries and dictionary records."""

import argparse
import csv
import json
import re
from pathlib import Path

from .multiselect_candidate_evidence import CHINESE, fetch_reference, translations
from .multiselect_replay_enrichment import digest, file_digest, key, unique, write_json

VERB_FORM_TAGS = {
    "third_person_singular": {"present", "singular", "third-person"},
    "present_participle": {"participle", "present"},
    "past_tense": {"past"},
    "past_participle": {"participle", "past"},
}


def grouped_label(rows, label, group):
    for row in rows:
        if (row.get("code") or row.get("lang_code")) not in CHINESE:
            continue
        if key(row.get("sense", "")) != key(group):
            continue
        if any(
            label == key(part)
            for word in translations([row])
            for part in re.split(r"[/／]", word)
        ):
            return True
        # In some dictionary tables the literal Mandarin form is printed in
        # the note, with its transcription in parentheses.
        if not row.get("word") and re.fullmatch(
            rf"{re.escape(label)} \([^()]+\)", row.get("note", "").strip()
        ):
            return True
    return False


def project_reading(reference, label, group, gloss_sha256):
    if not grouped_label(reference.get("translations", ()), label, group):
        raise ValueError(f"unattested Mandarin label in group {group}")
    senses = reference["senses"]
    matched = unique(
        (
            i
            for i, sense in enumerate(senses)
            if sense.get("glosses") and digest(sense["glosses"][-1]) == gloss_sha256
        ),
        "versioned Kaikki reading",
    )
    for i, sense in enumerate(senses):
        if i != matched and label in translations(sense.get("translations", ())):
            raise ValueError("another reading already uses this Mandarin label")
    result = list(senses)
    sense = result[matched].copy()
    if label not in translations(sense.get("translations", ())):
        sense["translations"] = [
            *sense.get("translations", ()),
            {"code": "cmn", "word": label},
        ]
    result[matched] = sense
    return result


def reviewed_synset_label(entry, reading, other_readings):
    label = key(entry["chinese_label"])
    expected_gloss = entry.get("wordnet_gloss_sha256")
    if (
        expected_gloss is not None
        and digest(reading.get("gloss", "")) != expected_gloss
    ):
        raise ValueError(f"{entry['word']}: WordNet gloss changed")
    if label not in {key(item) for item in reading["labels"]} and not expected_gloss:
        raise ValueError(
            f"{entry['word']}: no exact WordNet/COW label or reviewed gloss"
        )
    if any(label == key(item) for row in other_readings for item in row["labels"]):
        raise ValueError(f"{entry['word']}: another WordNet reading uses this label")
    return label


def attested_forms(forms, records):
    recorded = {
        (row["form"], frozenset(row.get("tags", ())))
        for record in records
        for row in record.get("forms", ())
    }
    for form, spelling in forms.items():
        if (
            form not in VERB_FORM_TAGS
            or (spelling, frozenset(VERB_FORM_TAGS[form])) not in recorded
        ):
            raise ValueError(f"unattested verb form: {form}={spelling}")
    return forms


def prepare(batch, evidence, manifest, sources):
    if batch["version"] != 1 or file_digest(evidence) != manifest["rows_sha256"]:
        raise ValueError("unsupported batch or evidence manifest mismatch")
    entries = batch["entries"]
    words = {key(row["word"]) for row in entries}
    if not entries or len(words) != len(entries) or len(words) > 32:
        raise ValueError("empty, duplicate or oversized batch")
    expected = {(r["word"], r["pos"], r["wordnet"]): r for r in entries}
    word_pos = {(word, pos) for word, pos, _ in expected}
    with evidence.open(encoding="utf-8", newline="") as stream:
        readings = {pair: {} for pair in word_pos}
        for word, pos, sid, raw in csv.reader(stream, delimiter="\t"):
            if (word, pos) in word_pos:
                readings[word, pos][sid] = json.loads(raw)
    output = []
    additions = {}
    for source, entry in expected.items():
        word, pos, sid = source
        other = readings[word, pos]
        reading = other.get(sid)
        if not re.fullmatch(r"[a-z]{2,40}", word) or reading is None:
            raise ValueError(f"{word}: no exact WordNet reading")
        label = reviewed_synset_label(
            entry,
            reading,
            (row for identifier, row in other.items() if identifier != sid),
        )
        url, source_hash, raw = fetch_reference(word, sources)
        if source_hash != entry["kaikki_sha256"]:
            raise ValueError(f"{word}: Kaikki source version changed")
        records = [
            r for r in raw if r.get("lang_code") == "en" and key(r["word"]) == word
        ]
        selected = unique(
            (
                i
                for i, row in enumerate(records)
                if row["pos"] == pos
                and any(
                    s.get("glosses")
                    and digest(s["glosses"][-1]) == entry["kaikki_gloss_sha256"]
                    for s in row["senses"]
                )
            ),
            "Kaikki source entry",
        )
        # Keep all readings and POS from the pinned source, including the
        # ones that are outside this teaching batch.
        dictionary = [
            {
                "source_key": f"replay:kaikki:{word}:{source_hash}:{i}",
                "normalized_term": word,
                "pos": row["pos"],
                "source_locator": url,
                "senses": project_reading(
                    row,
                    label,
                    entry["kaikki_group"],
                    entry["kaikki_gloss_sha256"],
                )
                if i == selected
                else row["senses"],
            }
            for i, row in enumerate(records)
        ]
        if pos == "verb":
            forms = entry.get("forms", {})
            if forms.keys() != VERB_FORM_TAGS.keys():
                raise ValueError(f"{word}: missing required verb forms")
            if any(
                form["ipa"].keys() != {"uk", "us"}
                or not all(ipa.strip() for ipa in form["ipa"].values())
                for form in forms.values()
            ):
                raise ValueError(f"{word}: missing UK or US inflection pronunciation")
            attested_forms(
                {kind: form["spelling"] for kind, form in forms.items()},
                [records[selected]],
            )
        if label not in reading["labels"]:
            additions[source] = label
        output.append({**entry, "dictionary": dictionary})
    return {"version": 1, "topic": batch["topic"], "entries": output}, additions


def write_evidence(output, evidence, manifest, additions, batch):
    output.mkdir(mode=0o700)
    projection = output / "evidence.tsv"
    with (
        evidence.open(encoding="utf-8", newline="") as source,
        projection.open("x", encoding="utf-8", newline="") as target,
    ):
        rows = csv.reader(source, delimiter="\t")
        writer = csv.writer(target, delimiter="\t", lineterminator="\n")
        for word, pos, sid, raw in rows:
            label = additions.get((word, pos, sid))
            if label is not None:
                reading = json.loads(raw)
                reading["labels"] = sorted({*reading["labels"], label})
                raw = json.dumps(reading, ensure_ascii=False, separators=(",", ":"))
            writer.writerow((word, pos, sid, raw))
    write_json(
        output / "manifest.json",
        {
            **manifest,
            "rows_sha256": file_digest(projection),
            "reviewed_topic_batch": file_digest(batch),
        },
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("batch", "evidence", "manifest", "sources", "output"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--evidence-output", type=Path)
    args = parser.parse_args()
    args.sources.mkdir(mode=0o700, exist_ok=True)
    manifest = json.loads(args.manifest.read_text())
    prepared, additions = prepare(
        json.loads(args.batch.read_text()),
        args.evidence,
        manifest,
        args.sources,
    )
    if additions and args.evidence_output is None:
        parser.error("--evidence-output is required when a batch adds labels")
    if args.evidence_output is not None:
        write_evidence(
            args.evidence_output, args.evidence, manifest, additions, args.batch
        )
    write_json(args.output, prepared)
    print(f"{len(prepared['entries'])} source-checked teaching entries")


if __name__ == "__main__":
    main()
