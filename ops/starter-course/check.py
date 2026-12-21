"""Validate the authored pilot and optionally compare registered groups in a read-only session."""

import argparse
from collections import Counter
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


def check_receipts(packet, summary):
    intake = packet["draft_intake"]
    require(intake == summary["draft_intake"] and intake["environment"] == "tshb-test" and
            intake["publication"] == "not_requested", "draft intake scope")
    with (ROOT / "entry-receipts.csv").open() as f:
        receipts = list(csv.DictReader(f))
    counts = Counter(r["结果"] for r in receipts)
    require(set(intake["counts"]) == {"新增", "更新", "已符合", "待处理", "失败"} and
            all(counts[key] == n for key, n in intake["counts"].items()) and
            sum(intake["counts"].values()) == 100, "draft outcomes")
    verified = 0
    entry_ids = set()
    for r, source in zip(receipts, packet["rows"], strict=True):
        word = source["word"]
        record = source["draft_intake"]
        review = source["non_audio_review"]
        require(r["环境"] == intake["environment"] and r["正式发布"] == "未执行" and
                r["人工签收"] == "pending" and r["词头"] == word and int(r["行号"]) == source["row"], word)
        require(r["结果"] == record["status"] and r["说明"] == record["reason"] and
                r["平台等级"] == review["sense_level"] and r["目标义"] == review["zh"], word)
        require(r["回读词条ID"] == (record["verified_entry_id"] or "") and
                r["回读修订"] == str(record["verified_revision"] or "") and
                r["例句ID"] == (record["verified_sentence_id"] or ""), word)
        require(r["原词条ID"] == (review["target_entry_id"] or "") and
                r["原修订"] == str(review["revision_before"] or "") and
                r["原发布ID"] == (review["publication_before"] or ""), word)
        require(r["词义ID"] == (record["verified_sense_id"] or ""), word)
        if r["结果"] in ("待处理", "失败"):
            require(not r["回读词条ID"] and not r["回读修订"] and not r["例句ID"], word)
            continue
        require(r["回读词条ID"] and r["词义ID"] and r["中文释义ID"] and r["英文释义ID"] and
                r["例句ID"] and r["回读时间"] and int(r["回读修订"]) > 0 and int(r["例句修订"]) > 0, word)
        require(all(re.fullmatch("[0-9a-f]{64}", r[k]) for k in
                    ("原稿SHA256", "回读草稿SHA256", "回读例句SHA256")), word)
        require(r["回读词条ID"] not in entry_ids, word)
        entry_ids.add(r["回读词条ID"])
        if r["结果"] == "新增":
            require(r["新建请求ID"] and not r["原词条ID"] and not r["原修订"] and
                    not r["原发布ID"] and int(r["回读修订"]) == 2, word)
        else:
            require(not r["新建请求ID"] and r["原词条ID"] == r["回读词条ID"] and
                    int(r["回读修订"]) == int(r["原修订"]) + (r["结果"] == "更新"), word)
        if review["target_sense_id"]:
            require(r["词义ID"] == review["target_sense_id"], word)
        verified += 1
    require(intake["read_back"] == verified, "draft readback count")
    print(f"{verified} confirmed draft readbacks, {counts['待处理']} pending, {counts['失败']} failed")


def check_non_audio_review(packet, summary):
    """The original pilot and the reviewed entry levels are distinct snapshots."""
    for name in ("entry-review.csv", "level-review.csv", "entry-receipts.csv"):
        digest = hashlib.sha256((ROOT / name).read_bytes()).hexdigest()
        require(summary["sha256"][name] == packet["generated_from"][name + "_sha256"] == digest,
                f"stale {name}")
    with (ROOT / "entry-review.csv").open() as f:
        entries = list(csv.DictReader(f))
    with (ROOT / "level-review.csv").open() as f:
        levels = list(csv.DictReader(f))
    stats = summary["non_audio_review"]
    require(stats["reviewer"] == "AI" and stats["human_signoff"] == "pending" and
            stats["publish"] == "blocked", "non-audio review gate")
    require(stats["reviewed"] == len(entries) == 100 and
            stats["level_reviewed"] == len(levels) == 27, "non-audio review count")
    targets = {row["词头"]: row for row in entries}
    require(Counter(row["平台词义等级"] for row in entries) == stats["recommended_levels"], "levels")
    deferred = [row for row in entries if row["平台词义等级"] == "A1"]
    require([r["词头"] for r in deferred] == stats["a1_only"] and
            sorted({int(r["组序"]) for r in deferred}) == stats["groups_short_of_five"], "A1 targets")
    for row, level in zip((r for r in entries if r["参考级别"] != "Pre-A1"), levels, strict=True):
        require(row["词头"] == level["词头"] and row["行号"] == level["行号"] and
                row["平台词义等级"] == level["平台建议"] and row["分级依据"] == level["判断依据"] and
                level["审核主体"] == "AI" and level["人工签收"] == "pending", row["词头"])
    for row, source in zip(entries, packet["rows"], strict=True):
        review = source["non_audio_review"]
        word = source["word"]
        receipt = source["draft_intake"]
        for column, field in (("正式草稿", "status"), ("回读词条ID", "verified_entry_id"),
                              ("回读词义ID", "verified_sense_id"), ("回读修订", "verified_revision")):
            require(row[column] == str(receipt[field] or ""), word)
        require(row["词头"] == word and int(row["行号"]) == source["row"] and
                int(row["组序"]) == source["group_position"] and row["义项标识"] == source["source_sense_id"], word)
        require(review["reviewer"] == row["审核主体"] == "AI" and review["status"] == "reviewed"
                and row["教研签收"] == "pending" and row["发布"] == "未授权", word)
        for column, field in (("平台词义等级", "sense_level"), ("中文释义等级", "zh_level"),
                              ("目标义", "zh"), ("英文释义", "english"), ("英文等级", "english_level"),
                              ("例句", "example"), ("例句等级", "example_level"), ("译文", "translation"),
                              ("分级依据", "level_reason"), ("非音频审核", "decision"), ("库存动作", "action"),
                              ("录前修订", "revision_before"), ("录前发布ID", "publication_before"),
                              ("新版词条ID", "target_entry_id"), ("新版目标词义ID", "target_sense_id")):
            require(row[column] == str(review[field] or ""), word)
        options = review["same_level_distractors"]
        require(review["sense_level"] == review["zh_level"] in {"Pre-A1", "A1"}, word)
        require(options == row["同级干扰词"].split() and len(options) == 3 and
                all(o in targets and targets[o]["平台词义等级"] == review["sense_level"] for o in options), word)
        meanings = [targets[o]["目标义"] for o in options]
        require(len({review["zh"], *meanings}) == 4 and row["干扰释义"] == " / ".join(meanings), word)
        require(re.search(rf"\b{word}\b", review["example"], re.I) and review["translation"], word)
    print("100 non-audio AI reviews, 27 level decisions, 300 same-level options")


def check_review(manifest, packet, inventory):
    summary = json.loads((ROOT / "review-summary.json").read_text())
    require(summary["status"] == packet["status"] == "pending", "summary status")
    require(summary["total"] == len(inventory) and
            summary["pending_rows"] == list(range(1, len(inventory) + 1)), "pending rows")
    require(Counter(r["处理建议"] for r in inventory) == summary["actions"], "inventory actions")
    check_non_audio_review(packet, summary)
    check_receipts(packet, summary)
    audit = summary["ai_review"]
    require(audit["source_dataset"] == manifest["source_dataset"] ==
            packet["generated_from"]["source_dataset"], "source dataset")
    require(audit["listening_review"] == "pending" and audit["formal_write"] == "blocked", "audio gate")
    with (ROOT / "word-review.csv").open() as f:
        reviews = list(csv.DictReader(f))
    with (ROOT / "group-review.csv").open() as f:
        groups = list(csv.DictReader(f))
    levels = {r["词头"]: r["参考级别"] for r in reviews}
    require(Counter(levels.values()) == audit["reference_levels"], "reference levels")
    for group, report in zip(manifest["groups"], groups, strict=True):
        require(str(group["position"]) == report["组序"] and group["title"] == report["组名"] and
                [w["word"] for w in group["words"]] == report["词头"].split(), group["title"])
        require(report["教研待签"] == "5" and report["正式写入"] == "blocked", group["title"])
    for row, review in zip(packet["rows"], reviews, strict=True):
        word = row["word"]
        require(str(row["row"]) == review["行号"] and word == review["词头"] and
                review["教研签收"] == "pending" and review["写入"] == "blocked", word)
        require(review["来源键"] == row["source_key"] and review["来源义项"] == row["source_sense_id"]
                and re.fullmatch("[0-9a-f]{64}", review["来源义项SHA256"]), word)
        ordinal = int(review["义项序号"])
        require(ordinal > 0 and ordinal == row.get("source_sense_ordinal", ordinal) and
                review["独立概念候选"] == row.get("concept_id", ""), word)
        candidate = row["candidate"]
        for column, key in (("拟用中文", "pre_a1_zh"), ("英文释义", "english_definition"),
                            ("例句", "example"), ("翻译", "example_translation"),
                            ("英音", "brE_ipa"), ("美音", "amE_ipa")):
            require(review[column] == candidate[key], word)
        stock = row["inventory"]
        require(review["候选词义ID"] == stock["candidate_sense_id"] and
                review["发布ID"] == stock["publication_id"] and review["词条ID"] == stock["entry_id"], word)
        options = candidate["same_level_distractors"]
        require(options == review["干扰词"].split() and all(levels[o] == "Pre-A1" for o in options), word)
    for name in ("word-review.csv", "group-review.csv", "signoff-package.json"):
        require(summary["sha256"][name] == hashlib.sha256((ROOT / name).read_bytes()).hexdigest(),
                f"stale {name}")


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
        for key in ("concept_id", "source_sense_ordinal", "sub_pos"):
            require(row.get(key) == item.get(key), word)
        stock = row["inventory"]
        require(stock["entry_id"] == source["测试环境词条ID"] and
                stock["publication_id"] == source["来源发布ID"] and
                stock["candidate_sense_id"] == source["候选词义ID"], word)
        require(stock["withdrawal_notes"] and stock["inventory_action"] == source["处理建议"], word)
        require(stock["original_level"] == source["原等级"] and stock["review_focus"] == source["核校重点"]
                and stock["published_audio_reference_count"] == int(source["新版发布音频引用数"]), word)
        candidate = row["candidate"]
        for field, key in (("pre_a1_zh", "zh"), ("english_definition", "english"),
                           ("example", "example"), ("example_translation", "translation"),
                           ("brE_ipa", "uk"), ("amE_ipa", "us"),
                           ("example_level", "example_level"), ("english_definition_level", "english_level")):
            require(candidate[field] == item[key], word)
        options = candidate["same_level_distractors"]
        require(len(options) == 3 and len({item["zh"], *(words[o]["zh"] for o in options)}) == 4, word)
        require(row["checks"]["formal_approval"] == "pending" and
                row["checks"]["formal_write"] == "blocked_pending_approval", word)
        require(all(value == "pending" for key, value in row["checks"].items() if key != "formal_write"), word)
    check_review(manifest, packet, inventory)
    print("100 pending human approvals, public release blocked")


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
