"""Offline inventory for editorial review. Never writes learner or lexicon data.

Feed JSON lines with w, pos, level, terms (zh-Hans equivalents of ONE
published sense). An optional first metadata record has time, size, set.
Only use current teaching-eligible public English word publications. Do
not join equivalents on spelling: a homograph is not evidence of a link.
Run python3 -m ops.choice_quality.teaching_inventory input.jsonl output_dir.
"""

import argparse
import csv
import json
from collections import Counter, defaultdict
from pathlib import Path


def normalize(text):
    return text.strip().rstrip("的")


def load_groups():
    rows = Path(__file__).with_name("teaching_groups.tsv").read_text().splitlines()
    groups = {}
    for line in rows:
        if not line or line.startswith("#"):
            continue
        pos, name, values = line.split("\t")
        if (pos, name) in groups:
            raise ValueError("duplicate teaching group")
        groups[pos, name] = {normalize(t) for t in values.split()}
    return groups


def collect(senses, groups):
    by_label = defaultdict(set)
    for (pos, name), labels in groups.items():
        for label in labels:
            by_label[pos, label].add(name)
    linked, review = set(), set()
    for sense in senses:
        pos, word, level = sense["pos"], sense["w"], sense["level"]
        if not pos or not word or level not in ("Pre-A1", "A1", "A2", "B1", "B2", "C1", "C2"):
            continue
        terms = {v.strip() for v in sense["terms"] if isinstance(v, str) and v.strip()}
        names = set()
        for label in terms:
            for name in by_label[pos, normalize(label)]:
                names.add(name)
                linked.add((pos, name, level, word, label))
        for name in names:
            for label in terms:
                if normalize(label) not in groups[pos, name] and len(label) <= 12:
                    review.add((pos, name, level, word, label))
    return linked, review


def source(path):
    with path.open(encoding="utf-8") as src:
        for n, line in enumerate(src):
            row = json.loads(line)
            if n == 0 and "set" in row and "w" not in row:
                continue
            yield row


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("source", type=Path)
    args.add_argument("output", type=Path)
    opts = args.parse_args()
    groups = load_groups()
    linked, review = collect(source(opts.source), groups)
    opts.output.mkdir(parents=True, exist_ok=True)
    for name, data in [("matches", linked), ("review", review)]:
        with (opts.output / (name + ".csv")).open("x", encoding="utf-8-sig", newline="") as out:
            writer = csv.writer(out)
            writer.writerow(["词性", "教学组", "等级", "英文词形", "中文译词"])
            for row in sorted(data):
                writer.writerow(["'" + t if t.lstrip().startswith(("=", "+", "-", "@")) else t for t in row])
    with (opts.output / "summary.csv").open("x", encoding="utf-8-sig", newline="") as out:
        writer = csv.writer(out)
        writer.writerow(["词性", "教学组", "匹配词形数", "匹配记录数", "待审同义译词数"])
        counts = Counter((r[0], r[1]) for r in linked)
        pending = Counter((r[0], r[1]) for r in review)
        for k in sorted(groups):
            words = {r[3] for r in linked if r[:2] == k}
            writer.writerow([*k, len(words), counts[k], pending[k]])
    print(len({r[3] for r in linked}), "headwords,", len(linked), "matches,", len(review), "for review")


if __name__ == "__main__":
    main()
