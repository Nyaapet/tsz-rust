"""Verify supplemental gloss evidence for a bounded set of current published candidates."""

import argparse
import csv
import hashlib
import json
import re
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path
from urllib.error import URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

from .multiselect_replay_enrichment import file_digest, key, write_json

CHINESE = {"cmn", "zh", "zho"}
BROAD_TOPICS = {
    "natural-sciences",
    "physical-sciences",
    "human-sciences",
    "arts",
    "entertainment",
    "sciences",
}


def translations(rows):
    return {
        key(row["word"])
        for row in rows
        if (row.get("code") or row.get("lang_code")) in CHINESE and row.get("word")
    }


def gloss_paths(senses):
    paths = set()
    for sense in senses:
        if set(sense.get("tags", ())) & {"form-of", "alt-of"}:
            return set()
        glosses = tuple(key(x) for x in sense.get("glosses") or ())
        if not glosses or not all(glosses):
            return set()
        paths.add(glosses)
    return paths


def verified_gloss(active, reference, label, *, allow_umbrella=True):
    """Resolve an exact reading or an explicit umbrella. Never assign its label to a child."""
    current = reference.get("senses", ())
    paths = gloss_paths(active)
    if (
        not paths
        or paths != gloss_paths(current)
        or len(paths) != len(active)
        or len(paths) != len(current)
    ):
        return None
    direct = [
        sense
        for sense in current
        if label in translations(sense.get("translations", ()))
    ]
    if direct:
        return direct[0]["glosses"][-1] if len(direct) == 1 else None
    if not allow_umbrella or len(paths) < 2 or any(len(path) < 2 for path in paths):
        return None
    roots = {path[0] for path in paths}
    # Kaikki leaves some translation groups on the whole entry. Accept only
    # a single explicitly grouped label, across a single shared gloss branch.
    groups = {
        key(row.get("sense") or "")
        for row in reference.get("translations", ())
        if label in translations((row,))
    }
    if len(roots) != 1 or len(groups) != 1 or "" in groups:
        return None
    return current[0]["glosses"][0]


def verified_topics(active, gloss):
    """An umbrella keeps only tags attested for every covered reading."""
    normalized = key(gloss)
    groups = [
        {key(topic) for topic in row.get("topics", ())}
        for row in active
        if normalized in (key(row["glosses"][0]), key(row["glosses"][-1]))
    ]
    return sorted(set.intersection(*groups)) if groups else []


@dataclass
class Candidate:
    inside: bool
    word: str
    pos: str
    synset: str
    publication: str
    sense: str
    label: str
    umbrella: bool
    active: dict
    targets: tuple


def candidate_inventory(bundle, evidence, focus, *, all_members=False):
    by_entry = {entry["entry_id"]: entry for entry in bundle["publications"]}
    in_list = set(bundle["members"])
    priority_ids = {
        entry_id for entry_id in in_list if key(by_entry[entry_id]["headword"]) in focus
    }
    if {key(by_entry[i]["headword"]) for i in priority_ids} != focus:
        raise ValueError("every focus must be a member of the replay wordlist")
    focus_ids = in_list if all_members else priority_ids
    if not focus_ids:
        raise ValueError("select a focus or the entire replay wordlist")

    forms_by_target = defaultdict(set)
    for row in bundle["index"]:
        if (
            row["entry_id"] in focus_ids
            and row["answer_profile"] == bundle["english_variant"]
        ):
            forms_by_target[row["entry_id"]].add(
                (key(by_entry[row["entry_id"]]["headword"]), row["part_of_speech"])
            )
    positions = {pos for forms in forms_by_target.values() for _, pos in forms}
    if not positions:
        raise ValueError("focus has no current candidate index")
    published = defaultdict(lambda: defaultdict(set))
    for row in bundle["index"]:
        if (
            row["part_of_speech"] not in positions
            or row["answer_profile"] != bundle["english_variant"]
        ):
            continue
        entry = by_entry[row["entry_id"]]
        word, pos = key(row["spelling"]), row["part_of_speech"]
        # An attestation for a headword is not an attestation for a distinct
        # regional spelling or a form shared with a different entry.
        if word != key(entry["headword"]):
            continue
        published[word, pos][row["entry_id"], row["sense_id"]].add(
            key(row["definition"])
        )

    focus_forms = {form for forms in forms_by_target.values() for form in forms}
    raw = defaultdict(list)
    for row in bundle["dictionary"]:
        raw[row["normalized_term"], row["pos"]].append(row)
    readings = defaultdict(dict)
    with evidence.open(encoding="utf-8", newline="") as stream:
        for word, pos, sid, value in csv.reader(stream, delimiter="\t"):
            if (word, pos) in published or (word, pos) in focus_forms:
                readings[word, pos][sid] = json.loads(value)

    def topics(form):
        all_topics = {
            topic
            for reading in readings[form].values()
            for topic in reading.get("topic_keys", ())
        }
        all_topics.update(
            key(t)
            for row in raw[form]
            for sense in row["senses"]
            for t in sense.get("topics", ())
        )
        return all_topics - BROAD_TOPICS

    targets_by_topic = defaultdict(set)
    for target_id, forms in forms_by_target.items():
        for form in forms:
            for topic in topics(form):
                targets_by_topic[form[1], topic].add(target_id)

    stats = Counter(
        targets_considered=len(focus_ids), targets_indexed=len(forms_by_target)
    )
    candidates = []
    for form, local in published.items():
        outside = all(ref[0] not in in_list for ref in local)
        group = "outside" if outside else "inside"
        stats[f"{group}_published_forms"] += 1
        related_targets = {
            target
            for topic in topics(form)
            for target in targets_by_topic[form[1], topic]
        }
        if not any(related_targets - {entry_id} for entry_id, _ in local):
            continue
        stats[f"{group}_topical_forms"] += 1
        if len(raw[form]) != 1:
            continue
        published_labels = defaultdict(set)
        for (entry_id, sense_id), approved in local.items():
            lookup = by_entry[entry_id]["lookup_document"]["draft"]["senses"]
            for sense in lookup:
                if sense["id"] == sense_id:
                    approved.update(
                        key(a["text"])
                        for a in sense.get("equivalents") or ()
                        if a["locale"] == "zh-Hans"
                    )
            for label in approved:
                published_labels[label].add((entry_id, sense_id))
        reference_labels = defaultdict(set)
        for sid, reading in readings[form].items():
            for label in reading["labels"]:
                reference_labels[key(label)].add(sid)
        active = raw[form][0]
        indexed_labels = {
            label
            for sense in active["senses"]
            for label in translations(sense.get("translations", ()))
        }
        word, pos = form
        if not re.fullmatch(r"[a-z]{2,40}", word):
            continue
        for label in sorted(
            published_labels.keys() & reference_labels.keys() - indexed_labels
        ):
            if len(published_labels[label]) != 1 or len(reference_labels[label]) != 1:
                continue
            entry_id, sense_id = next(iter(published_labels[label]))
            target_names = tuple(
                sorted(
                    {
                        key(by_entry[related]["headword"])
                        for related in related_targets - {entry_id}
                    }
                )
            )
            if not target_names:
                continue
            group = "inside" if entry_id in in_list else "outside"
            sid = next(iter(reference_labels[label]))
            umbrella = len(local) == 1 and len(readings[form]) == 1
            stats[f"{group}_missing_evidence_readings"] += 1
            candidates.append(
                Candidate(
                    entry_id in in_list,
                    word,
                    pos,
                    sid,
                    by_entry[entry_id]["publication_id"],
                    sense_id,
                    label,
                    umbrella,
                    active,
                    target_names,
                )
            )
    return sorted(
        candidates,
        key=lambda row: (
            row.inside,
            not bool(focus.intersection(row.targets)),
            row.word,
            row.pos,
            row.synset,
            row.publication,
            row.sense,
            row.label,
        ),
    ), stats


def fetch_reference(word, cache):
    url = f"https://kaikki.org/dictionary/English/meaning/{word[0]}/{word[:2]}/{quote(word)}.jsonl"
    path = cache / f"{word}.jsonl"
    if not path.exists():
        request = Request(url, headers={"User-Agent": "TSZ dictionary evidence replay"})
        with urlopen(request, timeout=12) as response:
            if response.url != url:
                raise ValueError("dictionary response came from a different locator")
            data = response.read(2_000_001)
        if len(data) > 2_000_000:
            raise ValueError("dictionary reference exceeds the batch size limit")
        path.write_bytes(data)
    return (
        url,
        file_digest(path),
        [
            json.loads(line)
            for line in path.read_text(encoding="utf-8").splitlines()
            if line
        ],
    )


def supplement(bundle, candidates, stats, cache, limit):
    applied = []
    stats["candidate_readings_not_checked"] = max(0, len(candidates) - limit)
    for candidate in candidates[:limit]:
        inside, word, pos, synset = (
            candidate.inside,
            candidate.word,
            candidate.pos,
            candidate.synset,
        )
        publication, sense, label = (
            candidate.publication,
            candidate.sense,
            candidate.label,
        )
        umbrella, active = candidate.umbrella, candidate.active
        group = "inside" if inside else "outside"
        try:
            url, source_hash, data = fetch_reference(word, cache)
            matching = [
                r
                for r in data
                if r.get("lang_code") == "en"
                and key(r["word"]) == word
                and r["pos"] == pos
            ]
        except (URLError, TimeoutError, ValueError):
            stats[f"{group}_source_unavailable"] += 1
            continue
        gloss = (
            verified_gloss(
                active["senses"], matching[0], label, allow_umbrella=umbrella
            )
            if len(matching) == 1
            else None
        )
        if not gloss:
            stats[f"{group}_unverified_reading"] += 1
            continue
        signature = hashlib.sha256(
            f"{source_hash}\0{active['source_key']}\0{synset}\0{label}".encode()
        ).hexdigest()
        source_key = f"replay:verified-gloss:{signature}"
        bundle["dictionary"].append(
            {
                "source_key": source_key,
                "normalized_term": word,
                "pos": pos,
                "source_locator": url,
                "senses": [
                    {
                        "glosses": [gloss],
                        "topics": verified_topics(active["senses"], gloss),
                        "translations": [{"code": "cmn", "word": label}],
                    }
                ],
            }
        )
        # The existing question path still requires an indexed, exact dictionary reading.
        bundle["semantics"].append(
            {
                "source_key": source_key,
                "normalized_term": word,
                "pos": pos,
                "domains": [],
                "equivalents": [],
                "antonyms": [],
                "meanings": [{"glosses": [key(gloss)], "translations": [label]}],
            }
        )
        stats[f"{group}_supplemented"] += 1
        applied.append(
            {
                "word": word,
                "pos": pos,
                "scope": group,
                "synset": synset,
                "publication": publication,
                "sense": sense,
                "source_locator": url,
                "source_sha256": source_hash,
                "active_dictionary_key": active["source_key"],
                "source_key": source_key,
                "targets": candidate.targets,
            }
        )
    return applied


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bundle", "evidence", "manifest", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--focus", action="append", default=[])
    parser.add_argument(
        "--all-members",
        action="store_true",
        help="search separately for each member; --focus prioritizes those targets",
    )
    parser.add_argument("--limit", type=int, choices=range(1, 65), default=32)
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    if file_digest(args.evidence) != manifest["rows_sha256"]:
        raise ValueError("evidence manifest mismatch")
    bundle = json.loads(args.bundle.read_text())
    if bundle["version"] != 1 or bundle["english_variant"] != "AmE":
        raise ValueError("expected an AmE replay bundle")
    previous = bundle.get("candidate_evidence", {}).get("count", 0)
    candidates, stats = candidate_inventory(
        bundle,
        args.evidence,
        {key(x) for x in args.focus},
        all_members=args.all_members,
    )
    args.output.mkdir(mode=0o700)
    cache = args.output / "sources"
    cache.mkdir(mode=0o700)
    applied = supplement(bundle, candidates, stats, cache, args.limit)
    release = bundle["dictionary_release"]
    if applied:
        revision = hashlib.sha256(
            json.dumps(applied, sort_keys=True).encode()
        ).hexdigest()
        release["parser_version"] += f"+verified-gloss-{revision[:16]}"
    bundle["candidate_evidence"] = {"count": previous + len(applied)}
    write_json(args.output / "bundle.json", bundle)
    write_json(args.output / "audit.json", {"counts": dict(stats), "applied": applied})
    print(json.dumps(dict(stats), sort_keys=True))


if __name__ == "__main__":
    main()
