"""Add reviewed document categories to exact dictionary readings for recall."""

import argparse
import csv
import json
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from .multiselect_replay_enrichment import digest, file_digest, key, write_json


def verify_witnesses(page, section, terms):
    text = key(page)
    start, end = (key(section[edge]) for edge in ("start", "end"))
    if not start or not end or text.count(start) != 1 or text.count(end) != 1:
        raise ValueError("document section is missing or ambiguous")
    first, last = text.index(start), text.index(end)
    if first >= last:
        raise ValueError("document section boundaries are out of order")
    for term in terms:
        word = key(term)
        if not word or not re.search(
            rf"(?<!\w){re.escape(word)}(?!\w)", text[first:last]
        ):
            raise ValueError(f"source does not attest {term!r} in the reviewed section")


def reviewed_topics(config, sources):
    from pypdf import PdfReader

    if config["version"] != 1:
        raise ValueError("unsupported topic crosswalk version")
    patches = {}
    topics = set()
    for category in config["categories"]:
        topic = f"source:{category['id']}"
        if topic in topics or not re.fullmatch(r"source:[a-z0-9-]+:[a-z0-9-]+", topic):
            raise ValueError(f"invalid or duplicate category: {topic}")
        topics.add(topic)
        source = category["source"]
        filename = Path(source["file"])
        if filename.name != str(filename) or filename.suffix != ".pdf":
            raise ValueError("document must be a PDF in the source directory")
        path = sources / filename
        if file_digest(path) != source["sha256"]:
            raise ValueError(f"document version changed: {filename}")
        members = category["members"]
        pages = PdfReader(path).pages
        number = source["page"]
        if not 1 <= number <= len(pages):
            raise ValueError(f"document page is out of range: {filename}")
        page = pages[number - 1].extract_text()
        verify_witnesses(page, source["section"], [row["term"] for row in members])
        for row in members:
            identity = row["word"], row["pos"], row["synset"]
            gloss, linked = patches.setdefault(identity, (row["gloss_sha256"], set()))
            if gloss != row["gloss_sha256"] or topic in linked:
                raise ValueError(f"inconsistent or duplicate crosswalk: {identity}")
            linked.add(topic)
    return patches


def attach_topics(evidence, output, patches):
    remaining = set(patches)
    with (
        evidence.open(encoding="utf-8", newline="") as source,
        output.open("x", encoding="utf-8", newline="") as target,
    ):
        writer = csv.writer(target, delimiter="\t", lineterminator="\n")
        for word, pos, synset, raw in csv.reader(source, delimiter="\t"):
            identity = word, pos, synset
            if identity in patches:
                gloss, topics = patches[identity]
                reading = json.loads(raw)
                if identity not in remaining or digest(reading["gloss"]) != gloss:
                    raise ValueError(f"duplicate evidence or changed gloss: {identity}")
                remaining.remove(identity)
                reading["topic_keys"] = sorted(
                    set(reading.get("topic_keys", ())) | topics
                )
                raw = json.dumps(reading, ensure_ascii=False, separators=(",", ":"))
            writer.writerow((*identity, raw))
    if remaining:
        raise ValueError(f"source readings missing: {sorted(remaining)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("evidence", "manifest", "topics", "sources", "output"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    manifest = json.loads(args.manifest.read_text())
    if file_digest(args.evidence) != manifest["rows_sha256"]:
        raise ValueError("evidence manifest mismatch")
    topics = json.loads(args.topics.read_text())
    patches = reviewed_topics(topics, args.sources)
    if args.output.exists():
        parser.error("--output must be a new directory")
    with TemporaryDirectory(
        prefix=".topic-evidence-", dir=args.output.parent
    ) as scratch:
        release = Path(scratch) / "release"
        release.mkdir(mode=0o700)
        evidence = release / "evidence.tsv"
        attach_topics(args.evidence, evidence, patches)
        write_json(
            release / "manifest.json",
            {
                **manifest,
                "rows_sha256": file_digest(evidence),
                "topic_crosswalk_sha256": file_digest(args.topics),
                "topic_sources": [
                    {"id": item["id"], "source": item["source"]}
                    for item in topics["categories"]
                ],
            },
        )
        release.rename(args.output)
    print(f"{len(patches)} source-checked topic readings")


if __name__ == "__main__":
    main()
