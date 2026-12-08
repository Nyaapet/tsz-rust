"""Produce a separate, sourced C2/AmE replay bundle from reviewed publications."""

import argparse
import csv
import hashlib
import json
import re
import unicodedata
import uuid
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

POSITIONS = {"noun": "n", "verb": "v"}
MASS_NOUNS = {"N-UNCOUNT-ABSTRACT", "N-UNCOUNT-MASS", "N-COLL-UNCOUNT"}
NEUTRAL_WORDS = {
    "a",
    "an",
    "the",
    "to",
    "of",
    "on",
    "in",
    "at",
    "for",
    "with",
    "from",
    "by",
    "as",
    "into",
    "subject",
    "object",
    "noun",
    "adjective",
    "adverb",
    "verb",
    "something",
    "somebody",
    "someone",
    "somewhere",
    "sb",
    "sth",
    "s",
    "v",
    "n",
    "adj",
    "adv",
    "np",
    "vp",
}
DETERMINER = r"a|an|the|this|that|these|those|its|their|my|our|his|her"


def key(text):
    text = unicodedata.normalize("NFKC", text).translate(
        str.maketrans("‘’ʼ‐‑‒–—−", "'''------")
    )
    return " ".join(text.lower().split())


def digest(text):
    return hashlib.sha256(key(text).encode()).hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unique(rows, label):
    values = list(rows)
    if len(values) != 1:
        raise ValueError(f"{label} requires exactly one match, got {len(values)}")
    return values[0]


def snapshot_id(source, suffix):
    return str(uuid.uuid5(uuid.UUID(source), suffix))


def american(data):
    return data.get("us") or data.get("common") or {}


def english_definition(row):
    text = american(row["content"]).get("variant", {}).get("value", {})
    return text.get("text", "").strip()


def sentence_examples(publication, sense_id):
    lookup = publication["lookup_document"]
    sense = unique(
        (s for s in lookup["draft"]["senses"] if s["id"] == sense_id), "published sense"
    )
    own_ids = set(sense.get("sentence_ids") or ())
    witnesses = []
    for resource in lookup["sentence_resources"]:
        if resource["id"] not in own_ids:
            continue
        for variant in resource["draft"]["variants"]:
            if variant["locale"] not in {"en", "en-US"}:
                continue
            links = (a["target"] for a in variant.get("associations") or ())
            if any(
                link["state"] == "linked"
                and link["target_entry_id"] == publication["entry_id"]
                and link.get("target_source") in {None, "lexicon_next"}
                and link["target_sense_id"] != sense_id
                for link in links
            ):
                continue
            text = variant["content"].get("text", "")
            if text:
                witnesses.append((variant["id"], text))
    return witnesses


def neutral_frame(head, pos, sub_pos, examples, templates, surfaces=()):
    head_rx = re.escape(key(head))
    lines = [key(value) for value in examples]
    if pos == "noun" and sub_pos == "N-COUNT":
        articles = {
            m[1]
            for line in lines
            for m in re.finditer(rf"\b(a|an|the) {head_rx}\b", line)
        }
        indef = articles & {"a", "an"}
        if len(indef) == 1:
            return f"{next(iter(indef))} {head}"
        if not indef and "the" in articles:
            return f"the {head}"
    if pos == "noun" and sub_pos in MASS_NOUNS:
        for line in lines:
            for match in re.finditer(rf"\b{head_rx}\b", line):
                before = line[: match.start()].split()
                if not before or not re.fullmatch(
                    r"(?:a|an|my|our|your|its|his|her|their|[\w-]+'s)", before[-1]
                ):
                    return head
    if pos == "verb" and sub_pos == "V-T-MONO":
        if any(key(t).split(" (", 1)[0] == f"{key(head)} + object" for t in templates):
            return f"{head} + object"
        for form in (head, *surfaces):
            if any(
                re.search(rf"\b{re.escape(key(form))} (?:{DETERMINER})\b", line)
                for line in lines
            ):
                return f"{head} + object"
    return None


def already_neutral(template, forms):
    for alternative in key(template).split(" / "):
        for form in forms:
            match = re.search(rf"\b{re.escape(key(form))}\b", alternative)
            if match:
                remaining = (
                    alternative[: match.start()] + " " + alternative[match.end() :]
                )
                if set(re.findall(r"\b[\w'-]+\b", remaining)) <= NEUTRAL_WORDS:
                    break
        else:
            return False
    return True


def grammar_patch(publication):
    doc = publication["learner_document"]
    changes = []
    for pos in doc["meanings"]["pos"]:
        forms = unique(
            (x for x in doc["forms"]["pos"] if x["pos_id"] == pos["pos_id"]), "POS"
        )
        if forms["pos"] not in POSITIONS:
            continue
        available = {
            american(form["regional_variants"]).get("spelling")
            for form in forms["forms"]
            if form["id"] not in doc.get("excluded_forms", ())
        } - {None, ""}
        base = {
            american(form["regional_variants"]).get("spelling")
            for form in forms["forms"]
            if form["form_type"] == "base"
            and form["id"] not in doc.get("excluded_forms", ())
        } - {None, ""}
        if len(base) != 1:
            continue
        head = next(iter(base))
        structures = {x["id"]: x for x in pos["grammar_structures"]}
        for sense in pos["senses"]:
            if (
                sense["depends_on_context"]
                or sense.get("form_group_ids")
                or sense.get("form_group_id")
            ):
                continue
            definitions = [
                x
                for x in sense["definitions"]
                if x["definition_mode"] in {"zh_definition", "en_definition"}
            ]
            if not any(x["definition_mode"] == "zh_definition" for x in definitions):
                continue
            old = {x.get("grammar_structure_id") for x in definitions}
            templates = [
                v["content"]["text"]
                for sid in old
                if sid in structures
                for v in structures[sid]["variants"]
                if v["dialect"] in {"us", "common"}
            ]
            if any(already_neutral(text, available) for text in templates):
                continue
            if any(
                re.search(
                    r"\b(?:only|requires?|obligatory|reflexive|archaic|obsolete)\b",
                    text,
                    re.IGNORECASE,
                )
                for text in templates
            ):
                continue
            examples = sentence_examples(publication, sense["id"])
            candidate = neutral_frame(
                head,
                forms["pos"],
                sense["sub_pos"],
                [text for _, text in examples],
                templates,
                sorted(available),
            )
            if candidate is None:
                continue
            sid = snapshot_id(
                publication["publication_id"],
                f"replay:grammar:{pos['pos_id']}:{candidate}",
            )
            if sid not in structures:
                added = {
                    "id": sid,
                    "variants": [
                        {
                            "id": snapshot_id(sid, "en-US"),
                            "dialect": "us",
                            "content": {
                                "version": 2,
                                "text": candidate,
                                "annotations": [],
                            },
                        }
                    ],
                }
                structures[sid] = added
                pos["grammar_structures"].append(added)
            for definition in definitions:
                definition["grammar_structure_id"] = sid
            changes.append(
                {
                    "kind": "grammar",
                    "sense_id": sense["id"],
                    "old_structure_ids": sorted(old - {None}),
                    "structure_id": sid,
                    "text": candidate,
                    "pos": forms["pos"],
                    "sub_pos": sense["sub_pos"],
                    "witnesses": [example for example, _ in examples],
                }
            )
    return changes


def propbank_roleset(mapping, propbank):
    external = propbank / "frames" / f"{mapping['word']}.xml"
    if file_digest(external) != mapping["propbank_sha256"]:
        raise ValueError("PropBank frame version changed")
    roleset = unique(
        (
            r
            for r in ET.parse(external).getroot().iter("roleset")
            if r.attrib["id"] == mapping["roleset"]
        ),
        "PropBank roleset",
    )
    if not any(
        alias.attrib["pos"] == POSITIONS[mapping["pos"]]
        and key(alias.text or "") == key(mapping["word"])
        for alias in roleset.findall("./aliases/alias")
    ):
        raise ValueError("PropBank no longer attests the published spelling and POS")
    return roleset


def verify_verbnet_crosswalk(mapping, propbank, verbnet, semlink, wordnet_index):
    """Confirm the same pinned roleset, VerbNet class and WordNet reading."""
    link = mapping["crosswalk"]
    roleset = propbank_roleset(mapping, propbank)
    class_id = link["class"]
    class_number = re.fullmatch(r"[A-Za-z_-]+-(\d+(?:\.\d+)*(?:-\d+)*)", class_id)
    if not class_number or not any(
        role.attrib["class"] == class_id
        and role.attrib["resource"] == "VerbNet"
        and role.attrib["version"] == link["version"]
        for role in roleset.iter("rolelink")
    ):
        raise ValueError(
            "PropBank does not identify the specified VerbNet class and version"
        )
    source = verbnet / f"{class_id}.xml"
    for path, digest_key in (
        (source, "verbnet_sha256"),
        (semlink, "semlink_sha256"),
        (wordnet_index, "index_sha256"),
    ):
        if file_digest(path) != link[digest_key]:
            raise ValueError(f"crosswalk source version changed: {path.name}")
    rolesets = json.loads(semlink.read_text())
    if class_number[1] not in rolesets.get(mapping["roleset"], {}):
        raise ValueError("SemLink does not attest the roleset and class pairing")
    frame = ET.parse(source).getroot()
    if frame.attrib["ID"] != class_id or not any(
        member.attrib["name"] == mapping["word"]
        and link["sense_key"] in member.attrib.get("wn", "").split()
        for member in frame.findall("./MEMBERS/MEMBER")
    ):
        raise ValueError("VerbNet does not attest this WordNet sense key")
    with wordnet_index.open(encoding="utf-8") as stream:
        offset = unique(
            (
                fields[1]
                for line in stream
                if (fields := line.split())
                and fields[0].rstrip(":") == link["sense_key"]
            ),
            "WordNet reading",
        )
    if f"{offset}-{POSITIONS[mapping['pos']]}" != mapping["synset"]:
        raise ValueError("crosswalk does not identify the requested WordNet reading")


def sense_patch(
    publication, bundle, mapping, readings, propbank, additions, crosswalk_sources=None
):
    doc = publication["learner_document"]
    pos_ids = {x["pos_id"] for x in doc["forms"]["pos"] if x["pos"] == mapping["pos"]}
    sense = unique(
        (
            s
            for group in doc["meanings"]["pos"]
            if group["pos_id"] in pos_ids
            for s in group["senses"]
            if any(
                d["definition_mode"] == "en_definition"
                and digest(english_definition(d)) == mapping["published_en"]
                for d in s["definitions"]
            )
        ),
        "published meaning",
    )
    wn = readings[(mapping["word"], mapping["pos"], mapping["synset"])]
    if digest(wn["gloss"]) != mapping["wordnet_gloss"]:
        raise ValueError("WordNet meaning changed")
    label = mapping["label"]
    lookup = unique(
        (
            s
            for s in publication["lookup_document"]["draft"]["senses"]
            if s["id"] == sense["id"]
        ),
        "lookup meaning",
    )
    aliases = lookup.get("equivalents") or []
    lookup["equivalents"] = aliases
    translation = {"code": "cmn", "word": label}
    if "kaikki_gloss" in mapping:
        if "crosswalk" in mapping:
            if crosswalk_sources is None:
                raise ValueError(
                    "the reviewed crosswalk requires its three pinned sources"
                )
            if not any(
                e["locale"] == "zh-Hans" and e["text"] == label for e in aliases
            ):
                raise ValueError(
                    "the bilingual publication no longer attests this label"
                )
            verify_verbnet_crosswalk(mapping, propbank, *crosswalk_sources)
            additions[mapping["synset"]].add(label)
        elif label not in wn["labels"]:
            raise ValueError("bilingual source does not attest this label")
        row, source = unique(
            (
                (r, s)
                for r in bundle["dictionary"]
                if r["normalized_term"] == mapping["word"]
                and r["pos"] == mapping["pos"]
                for s in r["senses"]
                if any(
                    digest(g) == mapping["kaikki_gloss"] for g in s.get("glosses", ())
                )
            ),
            "versioned Kaikki meaning",
        )
        source["translations"].append(translation)
        for projected in bundle["semantics"]:
            if projected["source_key"] == row["source_key"]:
                meaning = unique(
                    (
                        s
                        for s in projected["meanings"]
                        if any(
                            digest(g) == mapping["kaikki_gloss"] for g in s["glosses"]
                        )
                    ),
                    "projected Kaikki meaning",
                )
                meaning["translations"].append(label)
        if not any(e["locale"] == "zh-Hans" and e["text"] == label for e in aliases):
            aliases.append({"locale": "zh-Hans", "text": label})
    else:
        roleset = propbank_roleset(mapping, propbank)
        if key(roleset.attrib["name"]) != key(wn["gloss"]):
            raise ValueError("PropBank and WordNet do not identify the same reading")
        if not any(e["locale"] == "zh-Hans" and e["text"] == label for e in aliases):
            raise ValueError("the bilingual publication no longer attests this label")
        if any(
            key(g) == key(wn["gloss"])
            for r in bundle["dictionary"]
            if r["normalized_term"] == mapping["word"] and r["pos"] == mapping["pos"]
            for s in r["senses"]
            for g in s.get("glosses", ())
        ):
            raise ValueError(
                "the active dictionary already contains the supplied reading"
            )
        additions[mapping["synset"]].add(label)
        source_key = f"replay:propbank:{mapping['roleset']}:{mapping['wordnet_gloss']}"
        bundle["dictionary"].append(
            {
                "source_key": source_key,
                "normalized_term": mapping["word"],
                "pos": mapping["pos"],
                "senses": [{"glosses": [wn["gloss"]], "translations": [translation]}],
                "source_locator": mapping["source"],
            }
        )
    return {
        "kind": "reading",
        "sense_id": sense["id"],
        "synset": mapping["synset"],
        "source": mapping["source"],
    }


def replay_revision(publication, changes):
    """Give a changed local projection its own reproducible publication identity."""
    before = publication["publication_id"]
    after = snapshot_id(before, json.dumps(changes, sort_keys=True))
    publication["publication_id"] = after
    publication["revision"] += 1
    publication["publication_lifecycle"] = publication["lifecycle_revision"] + 1
    publication["lifecycle_revision"] = publication["publication_lifecycle"]
    publication["wordlist_archive_generation"] = -publication["lifecycle_revision"]
    return before, after


def revise(bundle, mappings, readings, propbank, crosswalk_sources=None):
    if (
        bundle["version"] != 1
        or bundle["english_variant"] != "AmE"
        or bundle.get("replay_enrichment")
    ):
        raise ValueError("expected an original AmE replay export")
    dictionary = bundle["dictionary_release"]
    if any(
        dictionary.get(k) != value
        for k, value in mappings["dictionary_release"].items()
    ):
        raise ValueError("active dictionary version changed")
    members = set(bundle["members"])
    by_word = defaultdict(list)
    for mapping in mappings["readings"]:
        by_word[mapping["word"]].append(mapping)
    additions = defaultdict(set)
    report = []
    replacements = {}
    for publication in bundle["publications"]:
        if publication["entry_id"] not in members:
            continue
        word = publication["headword"]
        changes = grammar_patch(publication)
        for mapping in by_word.pop(word, []):
            changes.append(
                sense_patch(
                    publication,
                    bundle,
                    mapping,
                    readings,
                    propbank,
                    additions,
                    crosswalk_sources,
                )
            )
        if not changes:
            continue
        before, after = replay_revision(publication, changes)
        replacements[before] = after
        report.append(
            {"word": word, "source": before, "replay": after, "changes": changes}
        )
    if by_word:
        raise ValueError(
            f"reviewed mappings outside the selected list: {sorted(by_word)}"
        )
    for row in bundle["index"]:
        row["publication_id"] = replacements.get(
            row["publication_id"], row["publication_id"]
        )
    bundle["replay_enrichment"] = {"grammar": True, "affected_entries": len(report)}
    return report, additions


def write_json(path, value):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, sort_keys=True)
        stream.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bundle", "evidence", "manifest", "readings", "propbank", "output"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--supplemental-readings", type=Path)
    for name in ("verbnet", "semlink", "wordnet-index"):
        parser.add_argument(f"--{name}", type=Path)
    parser.add_argument("--grammar-only", action="store_true")
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    if file_digest(args.evidence) != manifest["rows_sha256"]:
        raise ValueError("WordNet projection does not match its manifest")
    mappings = json.loads(args.readings.read_text())
    if args.supplemental_readings and not args.grammar_only:
        supplemental = json.loads(args.supplemental_readings.read_text())
        if supplemental["dictionary_release"] != mappings["dictionary_release"]:
            raise ValueError(
                "supplemental readings require the same dictionary release"
            )
        mappings["readings"].extend(supplemental["readings"])
    if args.grammar_only:
        mappings["readings"] = []
    source_paths = (args.verbnet, args.semlink, args.wordnet_index)
    crosswalk_sources = source_paths if all(source_paths) else None
    keys = {(m["word"], m["pos"], m["synset"]) for m in mappings["readings"]}
    with args.evidence.open(encoding="utf-8", newline="") as stream:
        readings = {
            (word, pos, synset): json.loads(data)
            for word, pos, synset, data in csv.reader(stream, delimiter="\t")
            if (word, pos, synset) in keys
        }
    bundle = json.loads(args.bundle.read_text())
    changes, additions = revise(
        bundle, mappings, readings, args.propbank, crosswalk_sources
    )
    args.output.mkdir(mode=0o700)
    output_evidence = args.output / "evidence.tsv"
    with (
        args.evidence.open(encoding="utf-8", newline="") as source,
        output_evidence.open("x", encoding="utf-8", newline="") as output,
    ):
        writer = csv.writer(output, delimiter="\t", lineterminator="\n")
        for word, pos, synset, data in csv.reader(source, delimiter="\t"):
            if synset in additions:
                value = json.loads(data)
                value["labels"] = sorted(set(value["labels"]) | additions[synset])
                data = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
            writer.writerow((word, pos, synset, data))
    manifest["rows_sha256"] = file_digest(output_evidence)
    manifest["reviewed_bindings"] = (
        file_digest(args.readings) if mappings["readings"] else None
    )
    if args.supplemental_readings and mappings["readings"]:
        manifest["supplemental_bindings"] = file_digest(args.supplemental_readings)
    write_json(args.output / "manifest.json", manifest)
    write_json(args.output / "bundle.json", bundle)
    write_json(args.output / "changes.json", changes)


if __name__ == "__main__":
    main()
