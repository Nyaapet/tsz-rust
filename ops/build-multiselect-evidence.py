#!/usr/bin/env python3
"""Project versioned PWN/COW and explicit SUMO disjointness into a local TSV."""
import argparse
import base64
import csv
import getpass
import hashlib
import itertools
import json
import os
import re
import subprocess
import tempfile
import unicodedata
from collections import Counter, defaultdict
from functools import cache
from pathlib import Path
from urllib.parse import unquote, urlparse
from zipfile import ZipFile


def document_axioms(text):
    # Strings and comments are opaque to the axiom reader.
    stack = []
    tokens = re.findall(r'"(?:\\.|[^"\\])*"|;[^\n]*|[()]|[^\s();"]+', text)
    for token in tokens:
        if token.startswith(";"):
            continue
        if token == "(":
            stack.append([])
        elif token == ")":
            if not stack:
                raise ValueError("unbalanced SUMO file")
            node = stack.pop()
            if stack:
                stack[-1].append(node)
            else:
                yield node
        elif stack:
            stack[-1].append(token)
    if stack:
        raise ValueError("unbalanced SUMO file")


def identifier(value):
    return isinstance(value, str) and value.isidentifier()


def graph(axioms):
    parents, opposite = defaultdict(set), defaultdict(set)
    for op, *args in filter(lambda row: len(row) > 1, axioms):
        if not all(identifier(arg) for arg in args):
            continue
        if op == "subclass" and len(args) == 2:
            parents[args[0]].add(args[1])
        elif op in {"disjoint", "disjointDecomposition", "partition"}:
            classes = args if op == "disjoint" else args[1:]
            for a, b in itertools.combinations(classes, 2):
                opposite[a].add(b)
                opposite[b].add(a)
    return parents, opposite


def documented_exclusions(axioms, parents, opposite):
    """Use explicit defining exclusions from the source, never commented axioms."""
    references = []
    for row in axioms:
        if len(row) != 4 or row[0] != "documentation":
            continue
        _, concept, language, definition = row
        if language != "EnglishWrittenLanguage" or not identifier(concept) or not isinstance(definition, str):
            continue
        match = re.search(
            r"The formal definition is: anything that occurs in time but is not an &%([A-Za-z]+)\.",
            " ".join(definition.split()),
        )
        if not match:
            continue
        excluded = match[1]
        if "Physical" not in parents[concept] & parents[excluded]:
            continue
        opposite[concept].add(excluded)
        opposite[excluded].add(concept)
        references.append((concept, excluded))
    return sorted(set(references))


def role_topics(axioms, parents, topical_classes):
    """Extract explicit subject/participant type links for recall and ranking."""
    result = defaultdict(set)
    for row in axioms:
        if len(row) != 3 or row[0] != "=>" or not isinstance(row[1], list) or row[1][:1] != ["and"]:
            continue
        conditions = [x for x in row[1][1:] if isinstance(x, list) and len(x) == 3]
        types = defaultdict(set)
        for op, name, cls in conditions:
            if op == "instance" and isinstance(name, str) and name.startswith("?") and identifier(cls):
                types[name].add(cls)
        for op, first, second in conditions:
            if (
                not isinstance(op, str) or op not in {"patient", "instrument", "resource", "result"}
                or not isinstance(first, str) or not isinstance(second, str) or first == second
                or len(types[first]) != 1 or len(types[second]) != 1
            ):
                continue
            process = next(iter(types[first]))
            participant = next(iter(types[second]))
            if (
                {process, participant} <= topical_classes
                and "Process" in ancestors(process, parents)
                and "Object" in ancestors(participant, parents)
            ):
                topic = f"sumo-role:{process}:{op}:{participant}"
                result[process].add(topic)
                result[participant].add(topic)
    return result


def ancestors(node, edges):
    pending, seen = [node], set()
    while pending:
        current = pending.pop()
        if current not in seen:
            seen.add(current)
            pending.extend(edges.get(current, ()))
    return seen


def spelling(word):
    return unicodedata.normalize("NFKC", word).lower().translate(
        str.maketrans("‘’ʼ‐‑‒–—−_", chr(39) * 3 + "-" * 6 + " ")
    )


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def synsets(path, pos):
    for line in path.read_text().splitlines():
        if not re.match(r"^[0-9]{8} ", line):
            continue
        data, gloss = line.split("|", 1)
        row = data.split()
        words = int(row[3], 16)
        pointers = int(row[4 + words * 2])
        start = 5 + words * 2
        relations = [
            (kind, f"{offset}-{target_pos}")
            for kind, offset, target_pos, _ in zip(*[iter(row[start : start + pointers * 4])] * 4)
            if target_pos == pos or (kind == ";c" and target_pos == "n")
        ]
        yield (
            f"{row[0]}-{pos}",
            [spelling(word) for word in row[4 : 4 + 2 * words : 2]],
            gloss.split('; "')[0].strip(),
            relations,
        )


def build(dict_dir, omw, sumo, output):
    parts = {"n": "noun", "v": "verb"}
    paths = {pos: dict_dir / f"data.{name}" for pos, name in parts.items()}
    mappings = {
        pos: sumo / "WordNetMappings" / f"WordNetMappings30-{name}.txt"
        for pos, name in parts.items()
    }
    ontology = [sumo / name for name in ("Merge.kif", "Mid-level-ontology.kif", "Food.kif", "ClimateStatecraft.kif", "Geography.kif")]
    merge = list(document_axioms(ontology[0].read_text()))
    axioms = merge + [
        row for path in ontology[1:] for row in document_axioms(path.read_text())
    ]
    parents, opposite = graph(axioms)
    defining_exclusions = documented_exclusions(merge, parents, opposite)
    lexical = {key: (words, gloss, rel) for pos, path in paths.items()
               for key, words, gloss, rel in synsets(path, pos)}
    lexical_parents = {key: {other for kind, other in rel if kind in {"@", "@i"}}
                       for key, (_, _, rel) in lexical.items()}
    labels = defaultdict(set)
    with ZipFile(omw) as archive:
        content = archive.read("omw-1.4/cow/wn-data-cmn.tab").decode()
        for line in content.splitlines():
            fields = line.split("\t")
            if len(fields) == 3 and fields[1] == "cmn:lemma" and fields[0] in lexical:
                labels[fields[0]].add(fields[2])
    mapped = {}
    for pos, path in mappings.items():
        for line in path.read_text().splitlines():
            if not re.match(r"^[0-9]{8} ", line):
                continue
            key = f"{line[:8]}-{pos}"
            if key not in lexical:
                raise ValueError(f"SUMO mapping does not match WordNet 3.0: {key}")
            refs = re.findall(r"&%([^\s]+)", line.split("|", 1)[-1])
            # Accept equality and the narrower WordNet-to-SUMO direction only.
            if len(refs) == 1 and re.fullmatch(r"[A-Za-z][A-Za-z0-9]*[=+]", refs[0]):
                mapped[key] = refs[0][:-1]

    @cache
    def class_evidence(term):
        classes = ancestors(term, parents)
        excludes = set().union(*(opposite.get(c, ()) for c in classes))
        # Inconsistent projections are unusable.
        return (set(), set()) if classes & excludes else (classes, excludes)

    class_frequency = Counter(
        cls for term in mapped.values() for cls in class_evidence(term)[0]
    )
    # This is a relevance feature only. Exclude broad classes and abstract
    # meta-types, while retaining concrete branches such as BiologicalProcess.
    topical_classes = {
        cls for cls, count in class_frequency.items()
        if count * 20 <= len(lexical) and "Physical" in ancestors(cls, parents)
    }

    topics_by_role = role_topics(axioms, parents, topical_classes)

    with output.open("w", encoding="utf-8", newline="") as dest:
        writer = csv.writer(dest, delimiter="\t", lineterminator="\n")
        for key, (words, gloss, rel) in sorted(lexical.items()):
            classes, excludes = class_evidence(mapped[key]) if key in mapped else (set(), set())
            near = ancestors(key, lexical_parents) | {
                related for kind, related in rel if kind in {"*", ">", "$"}
            }
            topics = {f"wn:{target}" for kind, target in rel if kind == ";c"}
            topics.update(f"sumo:{cls}" for cls in classes & topical_classes)
            topics.update(topic for cls in classes for topic in topics_by_role.get(cls, ()))
            evidence = json.dumps(
                {"labels": sorted(labels[key]), "gloss": gloss, "classes": sorted(classes),
                 "excludes": sorted(excludes), "near": sorted(near), "topic_keys": sorted(topics)},
                ensure_ascii=False, separators=(",", ":"),
            )
            for word in sorted(set(words)):
                writer.writerow((word, parts[key[-1]], key, evidence))

    return {
        "projection": "pwn30-cow14-sumo-v6",
        "defining_exclusions": defining_exclusions,
        "files": {path.name: digest(path)
                  for path in [*paths.values(), omw, *mappings.values(), *ontology]},
        "rows_sha256": digest(output),
    }


def load_local(output, manifest):
    dsn = os.environ["DATABASE_URL"]
    parsed = urlparse(dsn)
    if (
        parsed.scheme not in {"postgresql", "postgres"}
        or parsed.hostname not in {"localhost", "127.0.0.1", "::1"}
        or parsed.path.count("/") != 1 or len(parsed.path) == 1 or parsed.query or parsed.fragment
    ):
        raise ValueError("load requires an explicit loopback DATABASE_URL without query overrides")
    if manifest.get("projection") != "pwn30-cow14-sumo-v6":
        raise ValueError("unsupported evidence projection")
    body = json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode()
    revision = hashlib.sha256(body).hexdigest()
    encoded_manifest = base64.b64encode(body).decode("ascii")
    with tempfile.TemporaryFile("w+b") as script, output.open("rb") as source:
        script.write(f"""
BEGIN;
INSERT INTO dictionary.multiselect_evidence_release(revision,manifest)
VALUES ('{revision}',convert_from(decode('{encoded_manifest}','base64'),'UTF8')::jsonb)
ON CONFLICT (singleton) DO UPDATE SET revision=EXCLUDED.revision, manifest=EXCLUDED.manifest;
DELETE FROM dictionary.multiselect_evidence_senses;
COPY dictionary.multiselect_evidence_senses(spelling,pos,synset,evidence)
FROM STDIN WITH (FORMAT csv, DELIMITER E'\\t');
""".encode())
        checksum = hashlib.sha256()
        last_line = b""
        for line in source:
            if line.rstrip(b"\r\n") == b"\\.":
                raise ValueError("unexpected COPY terminator in evidence rows")
            checksum.update(line)
            script.write(line)
            last_line = line
        if not last_line.endswith(b"\n") or checksum.hexdigest() != manifest.get("rows_sha256"):
            raise ValueError("evidence rows do not match the manifest")
        script.write(b"\\.\nCOMMIT;\n")
        script.seek(0)
        environment = {key: value for key, value in os.environ.items()
                       if key not in {"PGHOSTADDR", "PGSERVICE", "PGSERVICEFILE", "PGOPTIONS"}}
        environment.update(
            PGHOST=parsed.hostname, PGPORT=str(parsed.port or 5432),
            PGUSER=unquote(parsed.username) if parsed.username else getpass.getuser(),
            PGDATABASE=unquote(parsed.path[1:]),
        )
        if parsed.password is not None:
            environment["PGPASSWORD"] = unquote(parsed.password)
        subprocess.run(["psql", "-X", "--quiet", "-w", "-v", "ON_ERROR_STOP=1"],
                       env=environment, stdin=script, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wordnet", type=Path, help="Princeton WordNet 3.0 dict/")
    parser.add_argument("--omw", type=Path, help="OMW 1.4 zip containing COW")
    parser.add_argument("--sumo", type=Path, help="pinned SUMO checkout")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--load-local", action="store_true", help="load into an explicit local DATABASE_URL")
    parser.add_argument("--load-projection", type=Path, help="load an existing TSV into the explicit loopback database")
    parser.add_argument("--manifest", type=Path, help="manifest for --load-projection")
    args = parser.parse_args()
    build_inputs = (args.wordnet, args.omw, args.sumo, args.output)
    if args.load_projection:
        if not args.manifest or args.load_local or any(build_inputs):
            parser.error("--load-projection requires --manifest and no build options")
        manifest = json.loads(args.manifest.read_text())
        load_local(args.load_projection, manifest)
    else:
        if args.manifest or not all(build_inputs):
            parser.error("provide the four build options or use --load-projection with --manifest")
        manifest = build(*build_inputs)
        if args.load_local:
            load_local(args.output, manifest)
    print(json.dumps(manifest, sort_keys=True))


if __name__ == "__main__":
    main()
