import copy
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
from ci_test_modules import ClassificationError, classify_targets, discover_targets
from ci_test_shards import (PAGINATION, ROOT, SHARD_MODULES, build, filters_for, list_cases, run, selected_cases, targets_for, verify_manifests)


class IntegrationShardsTests(unittest.TestCase):
    def setUp(self):
        self.grouped = {
            "lexicon": ("lexicon_handler", "learning_runs_handler", "wordlists_test"),
            "admin": ("admin_test",), "identity": ("identity_test",), "platform": ("platform_test",),
        }
        self.reports = []
        for shard in SHARD_MODULES:
            inventory, executed = {}, []
            for target in targets_for(shard, self.grouped):
                names = [PAGINATION, "ordinary", "ignored_case"] if target == "lexicon_handler" else ["ordinary"]
                ignored = ["ignored_case"] if target == "lexicon_handler" else []
                inventory[target] = {"names": names, "ignored": ignored}
                for name in selected_cases(shard, target, names):
                    executed.append({"target": target, "name": name, "status": "ignored" if name in ignored else "ok"})
            self.reports.append({"shard": shard, "sha": "exact-sha", "inventory": inventory, "executed": executed})

    def test_complete_partition_and_workflow_matrix(self):
        self.assertEqual(verify_manifests(self.reports, self.grouped, "exact-sha"), {"targets": 6, "cases": 8, "shards": 8})
        import re
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        matrix = re.search(r"module: \[([^\]]+)\]", workflow)[1].split(", ")
        self.assertEqual(matrix, list(SHARD_MODULES))
        targets = discover_targets(ROOT)
        for discovered in [targets, (*targets, "speech_shard_fixture")]:
            with self.subTest(targets=discovered):
                grouped = classify_targets(discovered)
                covered = {target for shard in SHARD_MODULES for target in targets_for(shard, grouped)}
                self.assertEqual(covered, set(discovered))

    def test_rebalanced_companions_run_whole_targets_once_with_ignored_preserved(self):
        companions = {"wordlists_handler": "lexicon-pagination", "question_bank_handler": "lexicon-learning",
                      "shared_sentences": "lexicon-pagination", "learning_tasks_handler": "lexicon-pagination"}
        self.grouped["lexicon"] += tuple(companions)
        for target, shard in companions.items():
            owner = next(r for r in self.reports if r["shard"] == shard)
            owner["inventory"][target] = {"names": ["ordinary", "ignored"], "ignored": ["ignored"]}
            owner["executed"] += [{"target": target, "name": "ordinary", "status": "ok"},
                                  {"target": target, "name": "ignored", "status": "ignored"}]
            self.assertEqual(filters_for(shard, target, ["ordinary", "ignored"]), [])
            self.assertEqual(selected_cases(shard, target, ["ordinary", "ignored"]), ["ordinary", "ignored"])
            self.assertEqual([s for s in SHARD_MODULES if target in targets_for(s, self.grouped)], [shard])
        self.assertEqual(verify_manifests(self.reports, self.grouped, "exact-sha"), {"targets": 10, "cases": 16, "shards": 8})

    def test_target_relocation_cannot_keep_an_old_or_duplicate_owner(self):
        self.grouped["lexicon"] += ("question_bank_handler",)
        learning = next(r for r in self.reports if r["shard"] == "lexicon-learning")
        learning["inventory"]["question_bank_handler"] = {"names": ["ordinary"], "ignored": []}
        row = {"target": "question_bank_handler", "name": "ordinary", "status": "ok"}
        learning["executed"].append(row)
        self.assertEqual(verify_manifests(self.reports, self.grouped, "exact-sha")["cases"], 9)
        for owner in ("lexicon-pagination", "lexicon-other", "platform"):
            for keep_new_owner in (False, True):
                reports = copy.deepcopy(self.reports)
                if not keep_new_owner:
                    new = next(r for r in reports if r["shard"] == "lexicon-learning")
                    del new["inventory"]["question_bank_handler"]
                    new["executed"].remove(row)
                old = next(r for r in reports if r["shard"] == owner)
                old["inventory"]["question_bank_handler"] = {"names": ["ordinary"], "ignored": []}
                old["executed"].append(row)
                with self.assertRaises(ClassificationError):
                    verify_manifests(reports, self.grouped, "exact-sha")

    def test_omitted_duplicate_or_unexpected_execution_fails(self):
        for mutation in [lambda r: r[1]["executed"].pop(), lambda r: r[1]["executed"].append(r[1]["executed"][0]), lambda r: r[1]["executed"].append({"target": "unknown", "name": "extra", "status": "ok"})]:
            reports = copy.deepcopy(self.reports)
            mutation(reports)
            with self.assertRaises(ClassificationError):
                verify_manifests(reports, self.grouped, "exact-sha")

    def test_missing_duplicate_wrong_version_and_disagreeing_inventory_fail(self):
        for mutation in [lambda r: r.pop(), lambda r: r.append(r[0]), lambda r: r[0].update(sha="old-sha"), lambda r: next(row for row in r if row["shard"] == "lexicon-handler")["inventory"]["lexicon_handler"]["names"].append("new_case")]:
            reports = copy.deepcopy(self.reports)
            mutation(reports)
            with self.assertRaises(ClassificationError):
                verify_manifests(reports, self.grouped, "exact-sha")

    def test_newly_ignored_or_failed_result_cannot_count_as_success(self):
        for status in ["ignored", "FAILED"]:
            reports = copy.deepcopy(self.reports)
            reports[0]["executed"][0]["status"] = status
            with self.assertRaises(ClassificationError):
                verify_manifests(reports, self.grouped, "exact-sha")

    def test_missing_pagination_or_ambiguous_skip_is_rejected(self):
        for names in [["ordinary"], [PAGINATION, PAGINATION], [PAGINATION, PAGINATION + "_extra"]]:
            with self.assertRaises(ClassificationError):
                selected_cases("lexicon-handler", "lexicon_handler", names)
        names = [PAGINATION, "ordinary", "ignored_case"]
        self.assertEqual(filters_for("lexicon-pagination", "lexicon_handler", names), [PAGINATION, "--exact"])
        self.assertEqual(filters_for("lexicon-handler", "lexicon_handler", names), ["--skip", PAGINATION, "--skip", "ordinary"])
        self.assertEqual(filters_for("lexicon-handler-b", "lexicon_handler", names), ["--skip", PAGINATION, "--skip", "ignored_case"])
        # 两片互补且都不重跑分页用例。
        self.assertEqual(selected_cases("lexicon-handler", "lexicon_handler", names), ["ignored_case"])
        self.assertEqual(selected_cases("lexicon-handler-b", "lexicon_handler", names), ["ordinary"])
        self.assertEqual(filters_for("lexicon-pagination", "learning_runs_handler", ["ordinary"]), [])
        self.assertEqual(targets_for("lexicon-pagination", self.grouped), ("lexicon_handler",))
        self.assertEqual(targets_for("lexicon-learning", self.grouped), ("learning_runs_handler",))
        self.assertEqual(targets_for("lexicon-handler-b", self.grouped), ("lexicon_handler",))
        self.assertEqual(targets_for("lexicon-other", self.grouped), ("wordlists_test",))

    def test_overlapping_skipped_names_are_rejected(self):
        # --skip 是子串匹配：若某片要跑的名字包含另一片的名字，两片会漏跑。
        with self.assertRaises(ClassificationError):
            filters_for("lexicon-handler-b", "lexicon_handler", [PAGINATION, "v3_case", "v3_case_extended"])

    def test_build_uses_locked_all_feature_target_and_records_real_executable(self):
        with tempfile.TemporaryDirectory() as directory, mock.patch("ci_test_shards.subprocess.run") as runner:
            runner.return_value.stdout = "\n".join(json.dumps({"reason": "compiler-artifact", "target": {"name": target, "kind": ["test"]}, "executable": f"/{target}"}) for target in ("lexicon_handler", "learning_runs_handler"))
            for shard, target in [("lexicon-pagination", "lexicon_handler"), ("lexicon-learning", "learning_runs_handler")]:
                build(shard, self.grouped, Path(directory))
                self.assertEqual(runner.call_args.args[0], ["cargo", "test", "--locked", "--all-features", "--test", target, "--no-run", "--message-format=json"])
                self.assertEqual(json.loads((Path(directory) / f"{shard}-executables.json").read_text()), {target: f"/{target}"})

    def test_one_build_selects_normal_helper_and_test_binaries(self):
        def artifact(kind, name, executable, test):
            return json.dumps({"reason": "compiler-artifact", "target": {"name": name, "kind": [kind]},
                               "profile": {"test": test}, "executable": executable})

        test = artifact("test", "identity_test", "/target/test", True)
        helper = artifact("bin", "ci-identity-template", "/target/helper", False)
        harness = artifact("bin", "ci-identity-template", "/target/harness", True)
        with tempfile.TemporaryDirectory() as tmp, mock.patch("ci_test_shards.subprocess.run") as runner:
            directory = Path(tmp)
            output = directory / "helper.json"
            runner.return_value.stdout = "\n".join([test, harness, helper])
            runner.return_value.returncode = 0
            build("identity", self.grouped, directory, helper=output)
            runner.assert_called_once()
            self.assertEqual(runner.call_args.args[0][:2], ["cargo", "test"])
            self.assertEqual(json.loads(output.read_text()), "/target/helper")
            for rows in ([test, harness], [test, helper, helper], [test, test, helper], [helper]):
                runner.return_value.stdout = "\n".join(rows)
                with self.assertRaises(ClassificationError):
                    build("identity", self.grouped, directory, helper=output)

    def test_malformed_list_is_rejected(self):
        with mock.patch("ci_test_shards.subprocess.run") as runner:
            runner.return_value.stdout = "ordinary: test\n2 tests, 0 benchmarks\n"
            with self.assertRaises(ClassificationError):
                list_cases("/binary")

    def test_failed_binary_preserves_incomplete_diagnostic_and_no_success_report(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "harness"
            binary.write_text(f'''#!{sys.executable}
import json, sys
if '--list' in sys.argv:
    names = [] if '--ignored' in sys.argv else [{PAGINATION!r}]
    for name in names: print(name + ': test')
    print(str(len(names)) + ' tests, 0 benchmarks')
else:
    print(json.dumps({{"ci_test": "component-pagination", "phase": "content-fixture", "elapsed_ms": 42}}, separators=(',', ':')))
    print('test ' + {PAGINATION!r} + ' ... FAILED')
    sys.exit(1)
''')
            binary.chmod(0o755)
            (root / "lexicon-pagination-executables.json").write_text(json.dumps({"lexicon_handler": str(binary)}))
            report = root / "lexicon-pagination-report.json"
            report.write_text("stale")
            with mock.patch.dict("os.environ", {"GITHUB_SHA": "exact-sha"}):
                with self.assertRaises(ClassificationError):
                    run("lexicon-pagination", self.grouped, root, report)
            self.assertFalse(report.exists())
            diagnostic = json.loads((root / "lexicon-pagination-diagnostic.json").read_text())
            self.assertFalse(diagnostic["complete"])
            self.assertEqual(diagnostic["executed"][0]["status"], "FAILED")
            self.assertEqual(diagnostic["pagination_phases"][0]["elapsed_ms"], 42)

    def test_actual_binary_results_match_both_filters_and_preserve_ignored_cases(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "harness"
            binary.write_text(f'''#!{sys.executable}
import sys
names = { [PAGINATION, 'ordinary', 'ignored_case']!r }
args = sys.argv[1:]
if '--list' in args:
    if '--ignored' in args: names = ['ignored_case']
    for name in names: print(name + ': test')
    print(str(len(names)) + ' tests, 0 benchmarks')
else:
    if '--exact' in args: names = [args[0]]
    skips = [args[index + 1] for index, arg in enumerate(args) if arg == '--skip']
    names = [name for name in names if not any(skip in name for skip in skips)]
    for name in names: print('test ' + name + ' ... ' + ('ignored' if name == 'ignored_case' else 'ok'))
''')
            binary.chmod(0o755)
            learning = root / "learning"
            learning.write_text(f'''#!{sys.executable}
import sys
assert '--exact' not in sys.argv and '--skip' not in sys.argv
if '--list' in sys.argv:
    if '--ignored' not in sys.argv: print('learning_case: test')
    print(('0' if '--ignored' in sys.argv else '1') + ' tests, 0 benchmarks')
else:
    print('test learning_case ... ok')
''')
            learning.chmod(0o755)
            for shard in ["lexicon-pagination", "lexicon-learning", "lexicon-handler", "lexicon-handler-b"]:
                executables = {target: str(binary if target == "lexicon_handler" else learning) for target in targets_for(shard, self.grouped)}
                (root / f"{shard}-executables.json").write_text(json.dumps(executables))
                with mock.patch.dict("os.environ", {"GITHUB_SHA": "exact-sha"}):
                    run(shard, self.grouped, root, root / f"{shard}-report.json")
            heavy = json.loads((root / "lexicon-pagination-report.json").read_text())
            rest = json.loads((root / "lexicon-handler-report.json").read_text())
            tail = json.loads((root / "lexicon-handler-b-report.json").read_text())
            learned = json.loads((root / "lexicon-learning-report.json").read_text())
            self.assertEqual([row["name"] for row in heavy["executed"]], [PAGINATION])
            self.assertEqual([row["name"] for row in learned["executed"]], ["learning_case"])
            self.assertEqual([row["name"] for row in rest["executed"]], ["ignored_case"])
            self.assertEqual([row["name"] for row in tail["executed"]], ["ordinary"])
            self.assertEqual(heavy["inventory"]["lexicon_handler"], rest["inventory"]["lexicon_handler"])
            self.assertEqual(tail["inventory"]["lexicon_handler"], rest["inventory"]["lexicon_handler"])


if __name__ == "__main__":
    unittest.main()
