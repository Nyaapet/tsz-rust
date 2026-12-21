"""Validate the authored pilot and optionally compare registered groups in a read-only session."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parent


def require(condition, message):
    if not condition:
        raise ValueError(message)


def candidates():
    manifest = json.loads((ROOT / "lessons.json").read_text())
    groups = manifest["groups"]
    require(manifest["level"] == manifest["definition_level"] == "Pre-A1", "wrong ceiling")
    require([g["position"] for g in groups] == list(range(1, 21)), "expected groups 1..20")
    require(sum(g["first_lesson"] for g in groups) >= 2, "missing backup lesson")
    with (ROOT / "inventory.csv").open() as f:
        inventory = list(csv.DictReader(f))
    require(len(inventory) == 100, "expected 100 inventory rows")
    seen = set()
    for group in groups:
        words = group["words"]
        require(len(words) == len({item["zh"] for item in words}) == 5, group["title"])
        for item in words:
            word = item["word"]
            row = inventory[len(seen)]
            require(row["词头"] == word and row["拟用中文"] == item["zh"], word)
            require(int(row["组序"]) == group["position"], word)
            require(word not in seen and re.fullmatch("[a-z]+", word), word)
            seen.add(word)
            require(item["sub_pos"] in {"N-SING", "N-COUNT", "N-UNCOUNT"}, word)
            require(item["source_key"].startswith(f"kaikki:{word}:noun:"), word)
            require(item["source_sense_id"] and item["uk"] and item["us"], word)
            require(item["translation"] and re.search(rf"\b{word}\b", item["example"], re.I), word)
            require(item["english_level"] in {"A1", "A2", "B1"}, word)
            require(not re.search(rf"\b{word}\b", item["english"], re.I), word)
    return manifest


def check_signoff(manifest):
    packet = json.loads((ROOT / "signoff-package.json").read_text())
    for name in ("lessons.json", "inventory.csv"):
        digest = hashlib.sha256((ROOT / name).read_bytes()).hexdigest()
        require(packet["generated_from"][name + "_sha256"] == digest, f"stale {name}")
    require(packet["review_status"] == manifest["review_status"] == "pending", "review status")
    require(packet["formal_write_status"] == "blocked", "write gate")
    with (ROOT / "inventory.csv").open() as f:
        inventory = list(csv.DictReader(f))
    words = {w["word"]: w for group in manifest["groups"] for w in group["words"]}
    require(len(packet["rows"]) == 100, "packet row count")
    for index, (row, source) in enumerate(zip(packet["rows"], inventory, strict=True), 1):
        word = source["词头"]
        item = words[word]
        require(row["row"] == index and row["word"] == word, word)
        require(row["source_key"] == item["source_key"] and
                row["source_sense_id"] == item["source_sense_id"], word)
        stock = row["inventory"]
        require(stock["entry_id"] == source["测试环境词条ID"] and
                stock["publication_id"] == source["来源发布ID"] and
                stock["candidate_sense_id"] == source["候选词义ID"], word)
        require(stock["withdrawal_notes"] and stock["inventory_action"] == source["处理建议"], word)
        candidate = row["candidate"]
        for field, key in (("pre_a1_zh", "zh"), ("english_definition", "english"),
                           ("example", "example"), ("example_translation", "translation"),
                           ("brE_ipa", "uk"), ("amE_ipa", "us")):
            require(candidate[field] == item[key], word)
        options = candidate["same_level_distractors"]
        require(len(options) == 3 and len({item["zh"], *(words[o]["zh"] for o in options)}) == 4, word)
        require(row["checks"]["formal_approval"] == "pending" and
                row["checks"]["formal_write"] == "blocked_pending_approval", word)
    print("100 pending rows, 300 proposed distractors, formal write blocked")


def compare(manifest):
    # The deployment environment supplies PGHOST, PGDATABASE and credentials.
    # Read only the course's registered bindings and public candidate projection.
    require(os.environ.get("PGDATABASE") and os.environ.get("PGHOST"), "set PGDATABASE and PGHOST explicitly")
    sql = """BEGIN READ ONLY;
    SET LOCAL statement_timeout = '15s';
    SELECT json_build_object('slot',g.position,'level',g.level,'title',g.title,
           'first',g.first_lesson,'audio',g.audio_checked,'dialect',v.profile,
           'actual',array_agg(c.spelling ORDER BY i.position),
           'meanings',array_agg(c.definition ORDER BY i.position))
      FROM starter_groups g
     CROSS JOIN (VALUES('BrE'),('AmE')) v(profile)
      LEFT JOIN wordlists w ON w.id=g.wordlist_id AND w.state='published'
       AND w.deleted_at IS NULL AND w.revision=g.revision
       AND w.learning_public_generation=g.public_generation
      LEFT JOIN wordlist_items i ON i.wordlist_id=w.id
      LEFT JOIN learning_source.next_entries e ON e.id=i.entry_id AND e.teaching_eligible
       AND e.archived_at IS NULL
      LEFT JOIN learning_source.next_choice_candidates c ON c.publication_id=e.current_publication_id

       AND EXISTS (SELECT FROM lexicon_next.publications pub
         CROSS JOIN LATERAL jsonb_array_elements(pub.snapshot#>'{draft,senses}') sense
         WHERE pub.id=c.publication_id AND sense->>'id'=c.sense_id::text
         AND sense->>'level'=ANY(public.cefr_levels_through(g.level)))
       AND c.entry_id=i.entry_id AND c.level=g.level AND c.answer_profile=v.profile
       AND c.sense_id=g.sense_ids[array_position(g.entry_ids,i.entry_id)]
       AND c.publication_id=g.publication_ids[array_position(g.entry_ids,i.entry_id)]
     WHERE g.enabled AND g.entry_ids=ARRAY(
       SELECT item.entry_id FROM wordlist_items item
       WHERE item.wordlist_id=g.wordlist_id ORDER BY item.position)
     GROUP BY g.id,v.profile ORDER BY g.level,g.position,v.profile;
    ROLLBACK;"""
    result = subprocess.run(["psql", "-XqAt", "-v", "ON_ERROR_STOP=1"],
                            input=sql, check=True, capture_output=True, text=True)
    rows = [json.loads(line) for line in result.stdout.splitlines() if line]
    expected = {(level, slot, dialect) for level in ["Pre-A1", "A1"]
                for slot in (range(1, 21) if level == "Pre-A1" else [1])
                for dialect in ["BrE", "AmE"]}
    for row in rows:
        key = row["level"], row["slot"], row["dialect"]
        require(key in expected, f"unexpected group {key}")
        expected.remove(key)
        group = manifest["groups"][row["slot"] - 1]
        meaning = "zh" if row["level"] == "Pre-A1" else "bridge_zh"
        require(row["audio"] and row["first"] == group["first_lesson"], f"approval {key}")
        require(row["actual"] == [w["word"] for w in group["words"]], f"source {key}")
        require(row["meanings"] == [w[meaning] for w in group["words"]], f"meaning {key}")
        print(*key, "5/5")
    require(not expected, f"missing registrations {sorted(expected)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--registered", action="store_true")
    parser.add_argument("--signoff", action="store_true")
    args = parser.parse_args()
    lesson_data = candidates()
    print("20 groups, 100 words. Editorial review:", lesson_data["review_status"])
    if args.signoff:
        check_signoff(lesson_data)
    if args.registered:
        compare(lesson_data)
