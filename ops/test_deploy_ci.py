import copy
import contextlib
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import urllib.error
import zipfile

sys.path.insert(0, str(Path(__file__).parent))

import deploy_ci as ci
from deploy_test import DeploymentError
from test_deploy_test import plan_fixture


class CandidateTests(unittest.TestCase):
    def fixture(self):
        sha = "a" * 40
        run = {"id": 17, "run_attempt": 2, "name": "CI", "path": ".github/workflows/ci.yml",
               "workflow_id": 8, "head_sha": sha, "head_branch": "main", "event": "push",
               "status": "completed", "conclusion": "success", "created_at": "2026-11-15T00:00:00Z",
               "repository": {"full_name": ci.REPOSITORY}, "head_repository": {"full_name": ci.REPOSITORY}}
        repo = ci.Github()
        def api(path):
            if path == "actions/runs/17/attempts/2":
                return copy.deepcopy(run)
            if path == "branches/main":
                return {"commit": {"sha": sha}}
            if path.startswith("actions/runs?"):
                return {"workflow_runs": [copy.deepcopy(run)]}
            raise AssertionError(path)
        repo.api = Mock(side_effect=api)
        return repo, run, sha

    def test_failed_or_foreign_ci_is_rejected_before_checkout_or_host_access(self):
        for changed in ({"event": "pull_request"}, {"conclusion": "failure"}, {"head_repository": None}):
            repo, run, sha = self.fixture()
            run.update(changed)
            with self.subTest(changed=changed), patch.object(ci, "git") as git:
                with self.assertRaisesRegex(DeploymentError, "candidate_ci_not_successful_main"):
                    repo.candidate(sha, 17, 2)
                git.assert_not_called()

    def test_older_main_or_attempt_is_superseded_without_preparing_deployment(self):
        for reason in ("main", "attempt"):
            repo, run, sha = self.fixture()
            original = repo.api.side_effect
            def api(path):
                if reason == "main" and path == "branches/main":
                    return {"commit": {"sha": "b" * 40}}
                if reason == "attempt" and path.startswith("actions/runs?"):
                    return {"workflow_runs": [{**run, "run_attempt": 3}]}
                return original(path)
            repo.api.side_effect = api
            with self.subTest(reason=reason), patch.object(ci, "git") as git:
                self.assertEqual(repo.candidate(sha, 17, 2)["status"], "superseded")
                git.assert_not_called()

    def test_current_success_requires_clean_exact_main_checkout(self):
        repo, _, sha = self.fixture()
        values = {("branch", "--show-current"): "main", ("rev-parse", "HEAD"): sha,
                  ("rev-parse", "HEAD^{tree}"): "b" * 40, ("status", "--porcelain"): ""}
        with patch.object(ci, "git", side_effect=lambda *args: values[args]):
            self.assertEqual(repo.candidate(sha, 17, 2)["git_tree"], "b" * 40)
            values[("status", "--porcelain")] = " M ops/deploy_ci.py"
            with self.assertRaisesRegex(DeploymentError, "clean_exact_main"):
                repo.candidate(sha, 17, 2)

    def test_pull_address_uses_only_the_verified_artifact_and_keeps_token_local(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "tsz-rust"
            binary.write_bytes(b"binary")
            record = Path(directory) / "artifact.json"
            record.write_text(json.dumps({"id": 7, "expired": False, "size_in_bytes": 24,
                                          "digest": "sha256:" + "a" * 64}))
            plan = {"ci": {"artifact_id": 7}, "artifact_metadata_path": str(record), "artifact_path": str(binary)}
            url = "https://productionresultssa9.blob.core.windows.net/archive?sig=fixture"
            opener = Mock()
            opener.open.side_effect = urllib.error.HTTPError(
                "https://api.github.com/", 302, "Found", {"Location": url}, io.BytesIO()
            )
            with patch.dict(os.environ, {"GH_TOKEN": "token-fixture"}), \
                 patch.object(ci.urllib.request, "build_opener", return_value=opener):
                download = ci.Github().artifact_pull(plan)
                request = opener.open.call_args.args[0]
                self.assertEqual(request.full_url, f"https://api.github.com/repos/{ci.REPOSITORY}/actions/artifacts/7/zip")
                self.assertEqual(request.get_header("Authorization"), "Bearer token-fixture")
                self.assertEqual(download, {"url": url, "archive_bytes": 24, "archive_sha256": "a" * 64,
                                            "binary_bytes": 6})
                plan["ci"]["artifact_id"] = 8
                with self.assertRaisesRegex(DeploymentError, "artifact_missing_or_expired"):
                    ci.Github().artifact_pull(plan)
                self.assertEqual(opener.open.call_count, 1)


class DeploymentTests(unittest.TestCase):
    def test_change_selection_uses_whole_accepted_interval_and_keeps_runtime_renames(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                return subprocess.check_output(["git", "-C", directory, *args], text=True).strip()
            git("init", "-q")
            git("config", "user.name", "fixture")
            git("config", "user.email", "fixture@example.invalid")
            (root / "src").mkdir()
            (root / "src/lib.rs").write_text("fn original() {}")
            git("add", "."); git("commit", "-qm", "baseline")
            baseline = git("rev-parse", "HEAD")
            (root / "AGENTS.md").write_text("test scope")
            git("add", "."); git("commit", "-qm", "rules")
            with patch.object(ci, "ROOT", root):
                self.assertFalse(ci.inputs_changed(baseline, git("rev-parse", "HEAD")))
                (root / "src/lib.rs").write_text("fn changed() {}")
                git("add", "."); git("commit", "-qm", "runtime")
                (root / "AGENTS.md").write_text("more rules")
                git("add", "."); git("commit", "-qm", "rules after runtime")
                self.assertTrue(ci.inputs_changed(baseline, git("rev-parse", "HEAD")))
                (root / "docs").mkdir()
                (root / "src/lib.rs").rename(root / "docs/source.md")
                git("add", "-A"); git("commit", "-qm", "rename")
                self.assertTrue(ci.inputs_changed(baseline, git("rev-parse", "HEAD")))
            self.assertTrue(ci.publication_input(" docs/source.rs"))
            self.assertTrue(ci.publication_input("docs/openapi.json"))
            self.assertTrue(ci.publication_input("docs/runtime.rs"))
            self.assertFalse(ci.publication_input("docs/features/plan.md"))
            self.assertFalse(ci.publication_input("tests/boundary.rs"))

    def test_failed_overlap_reports_only_the_probe_stage_after_cleanup(self):
        cases = [
            ("first_api_ready", False, "overlap_rehearsal_failed:first_api_ready"),
            ("worker_handoff", False, "overlap_rehearsal_failed:worker_handoff"),
            ("worker_handoff", True, "overlap_rehearsal_timeout:worker_handoff"),
            ("unknown", False, "overlap_rehearsal_failed"),
        ]
        for stage, timed_out, expected in cases:
            with self.subTest(stage=stage, timed_out=timed_out), tempfile.TemporaryDirectory() as directory:
                commands = []

                def docker(args, **kwargs):
                    action = args[1]
                    commands.append(action)
                    if action == "start":
                        stderr = f"cutover-stage=setup\ncutover-stage={stage}\nsensitive diagnostic\n"
                        if timed_out:
                            raise subprocess.TimeoutExpired(args, 300, stderr=stderr.encode())
                        return subprocess.CompletedProcess(args, 1, stdout="", stderr=stderr)
                    owned = action == "ps" and "rm" not in commands
                    return subprocess.CompletedProcess(args, 0, stdout="owned" if owned else "")

                def deploy(*args, **kwargs):
                    return ci.run_overlap_rehearsal(Path("old"), Path("new"))

                with patch.object(ci.subprocess, "run", side_effect=docker), patch.object(ci, "deploy", deploy), \
                        patch.object(ci.signal, "signal"), patch.dict(os.environ, GITHUB_STEP_SUMMARY=""):
                    status = ci.main(["deploy", "--sha", "b" * 40, "--run-id", "1", "--attempt", "1",
                                      "--directory", directory])
                result = json.loads((Path(directory) / "result.json").read_text())
                self.assertEqual(status, 1)
                self.assertEqual(result["reason"], expected)
                self.assertEqual(commands[-3:], ["ps", "rm", "ps"])

    def test_uncertain_container_create_cleans_owned_container_and_volumes(self):
        for created in (False, True):
            with self.subTest(created=created):
                commands = []
                def docker(args, **kwargs):
                    action = args[1]
                    commands.append(action)
                    if action == "create":
                        self.assertIn("--label", args)
                        raise subprocess.TimeoutExpired(args, 60)
                    if action == "ps":
                        self.assertTrue(any(arg.startswith("label=tsz.cutover-rehearsal=") for arg in args))
                        stdout = "owner-id" if created and "rm" not in commands else ""
                    elif action == "rm":
                        self.assertEqual(args[2:], ["-fv", "owner-id"])
                        stdout = ""
                    else:
                        stdout = "image"
                    return subprocess.CompletedProcess(args, 0, stdout=stdout)
                with patch.object(ci.subprocess, "run", side_effect=docker), self.assertRaises(subprocess.TimeoutExpired):
                    ci.run_overlap_rehearsal(Path("old"), Path("new"))
                self.assertEqual(commands, ["build", "create", "ps"] + (["rm", "ps"] if created else []))

    def test_auto_cutover_uses_only_rehearsed_pair_without_migrations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plan, host, repo = plan_fixture(root)
            baseline = plan["baseline"]
            old = baseline["deployment_manifest"]["source"]["git_sha"]
            new = plan["source"]["git_sha"]
            with patch.dict(os.environ, {"TSZ_TEST_API_OVERLAP_PAIR": "auto"}), \
                 patch.object(ci, "verify_overlap_pair") as verify:
                self.assertEqual(ci.select_overlap(repo, host, root, baseline, new, False), old)
                verify.assert_called_once_with(repo, host, root, baseline, new)
                verify.reset_mock()
                self.assertIsNone(ci.select_overlap(repo, host, root, baseline, new, True))
                verify.assert_not_called()
                verify.side_effect = DeploymentError("overlap_rehearsal_failed")
                with self.assertRaisesRegex(DeploymentError, "overlap_rehearsal_failed"):
                    ci.select_overlap(repo, host, root, baseline, new, False)

    def test_automatic_deployment_binds_rehearsal_to_verified_binaries_and_plan(self):
        from deploy_test import check_plan
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plan, host, repo = plan_fixture(root)
            old = plan["baseline"]["deployment_manifest"]
            sha = plan["source"]["git_sha"]
            host.verify_existing = Mock(return_value={"verified": True, "git_sha": old["source"]["git_sha"]})
            repo.candidate = Mock(return_value={"status": "current", "candidate_sha": sha})
            checks = {"failures": 0, "admin_refresh_rotations": 10, "in_flight_lexicon_writes": 1,
                      "persisted_entries": 2, "persisted_revisions": 2, "old_reads_candidate_write": True,
                      "worker_handoff": True, "rollback": True, "routing_reconciled": True}
            with patch.dict(os.environ, {"TSZ_TEST_API_OVERLAP_PAIR": "auto"}), \
                 patch.object(ci, "inputs_changed", return_value=True), \
                 patch.object(ci, "prepare_bundle", return_value=root), \
                 patch.object(ci, "download_baseline", return_value=(root / "previous", False)), \
                 patch.object(ci, "run_overlap_rehearsal", return_value=checks) as rehearse, \
                 patch.object(ci, "Controller") as controller:
                controller.return_value.apply.return_value = {"status": "accepted"}
                result = ci.deploy(repo, host, sha, 17, 2, root / "deployment")
            self.assertEqual(result["status"], "accepted")
            rehearse.assert_called_once_with(root / "previous/tsz-rust", root / "tsz-rust")
            saved, = controller.return_value.apply.call_args.args
            self.assertEqual(saved, json.loads((root / "deployment/plan.json").read_text()))
            self.assertEqual(saved["overlap_from"], old["source"]["git_sha"])
            proof = saved["overlap_evidence"]
            self.assertEqual(proof, json.loads((root / "overlap-receipt.json").read_text()))
            for field in ("candidate_sha", "candidate_sha256", "baseline_sha", "baseline_sha256"):
                with self.subTest(field=field), patch.dict(proof, {field: "invalid"}):
                    with self.assertRaisesRegex(DeploymentError, "overlap_artifact_identity_mismatch"):
                        check_plan(saved)
            proof["checks"]["old_reads_candidate_write"] = False
            with self.assertRaisesRegex(DeploymentError, "overlap_rehearsal_incomplete"):
                check_plan(saved)

    def test_unchanged_inputs_verify_old_identity_without_artifact_download_or_apply(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plan, host, repo = plan_fixture(root)
            accepted = plan["baseline"]["deployment_manifest"]["source"]["git_sha"]
            host.verify_existing = Mock(return_value={"verified": True, "git_sha": accepted})
            repo.candidate = Mock(return_value={"status": "current", "candidate_sha": "a" * 40})
            with patch.object(ci, "inputs_changed", return_value=False), patch.object(ci, "prepare_bundle") as prepare, patch.object(ci, "Controller") as controller:
                result = ci.deploy(repo, host, "a" * 40, 17, 2, root / "deployment")
                self.assertEqual(result["status"], "skipped")
                self.assertEqual(result["accepted_sha"], accepted)
                host.verify_existing.assert_called_once()
                prepare.assert_not_called()
                controller.assert_not_called()

    def test_publication_and_failure_use_existing_controller_once_with_persisted_state(self):
        for fail in (None, "formal_verify"):
            with self.subTest(fail=fail), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                plan, host, repo = plan_fixture(root)
                sha = plan["source"]["git_sha"]
                accepted = plan["baseline"]["deployment_manifest"]["source"]["git_sha"]
                host.verify_existing = Mock(return_value={"verified": True, "git_sha": accepted})
                host.fail = fail
                repo.candidate = Mock(return_value={"status": "current", "candidate_sha": sha,
                                                  "ci_run_id": 17, "attempt": 2})
                with patch.object(ci, "inputs_changed", return_value=True), patch.object(ci, "prepare_bundle", return_value=root), patch.object(ci, "migration_evidence"):
                    result = ci.deploy(repo, host, sha, 17, 2, root / "deployment")
                self.assertEqual(result["status"], "recovered" if fail else "accepted")
                state = json.loads((root / "deployment/state" / result["deployment_id"] / "state.json").read_text())
                self.assertEqual(state["status"], result["status"])
                self.assertEqual(state["plan"]["recovery_policy"], {"kind": "forward_only"})
                self.assertEqual(host.actions.count("install"), 1)
                self.assertFalse((root / "deployment/state/active").exists())

    def test_frontend_busy_during_second_baseline_read(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plan, host, repo = plan_fixture(root)
            sha = plan["source"]["git_sha"]
            baseline = host.baseline()
            old = baseline["deployment_manifest"]["source"]["git_sha"]
            host.verify_existing = Mock(return_value={"verified": True, "git_sha": old})
            host.baseline = Mock(side_effect=[baseline, DeploymentError("frontend_deployment_busy"), baseline])
            repo.candidate = Mock(return_value={"status": "current", "candidate_sha": sha})
            with patch.object(ci, "inputs_changed", return_value=True), patch.object(ci, "prepare_bundle", return_value=root), \
                 patch.object(ci, "migration_evidence"), patch.object(ci.time, "sleep"):
                result = ci.deploy(repo, host, sha, 17, 2, root / "deployment")
            self.assertEqual(result["status"], "accepted")
            self.assertEqual(host.actions.count("install"), 1)

    def test_ci_rechecks_source_after_frontend_wins_acquire_race(self):
        for advanced in (False, True):
            with self.subTest(advanced=advanced), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                plan, host, repo = plan_fixture(root)
                sha = plan["source"]["git_sha"]
                old = plan["baseline"]["deployment_manifest"]["source"]["git_sha"]
                host.verify_existing = Mock(return_value={"verified": True, "git_sha": old})
                repo.candidate = Mock(return_value={"status": "current", "candidate_sha": sha})
                acquire = host.acquire
                attempts = []

                def contend(candidate):
                    attempts.append(candidate["deployment_id"])
                    if len(attempts) == 1:
                        if advanced:
                            repo.fail_call = repo.calls + 1
                        raise DeploymentError("frontend_deployment_busy")
                    acquire(candidate)

                host.acquire = contend
                with patch.object(ci, "inputs_changed", return_value=True), \
                     patch.object(ci, "prepare_bundle", return_value=root), patch.object(ci, "migration_evidence"), \
                     patch.object(ci.time, "sleep"):
                    result = ci.deploy(repo, host, sha, 17, 2, root / "deployment")
                self.assertEqual(result["status"], "superseded" if advanced else "accepted")
                self.assertEqual(attempts, [result["deployment_id"]] * (1 if advanced else 2))
                self.assertEqual(host.actions.count("install"), 0 if advanced else 1)
                self.assertIsNone(host.owner)

    def test_advanced_main_is_superseded_only_after_confirmed_pre_cutover_abort(self):
        for lost in (False, True):
            with self.subTest(lost=lost), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                plan, host, repo = plan_fixture(root)
                repo.fail_call = repo.calls + 2  # Last gate, after upload.
                if lost:
                    host.abort_unmutated = Mock(side_effect=DeploymentError("transport_failed"))
                state = ci.Controller(root / "state", repo, host).apply(plan)
                result = ci.controller_result(plan, state)
                self.assertEqual(host.actions, ["backup", "upload"])
                self.assertIsNone(result["accepted_sha"])
                self.assertEqual(state["status"], "manual_required" if lost else "blocked")
                if lost:
                    self.assertEqual(result["status"], "manual_required")
                    self.assertEqual(host.owner, plan["deployment_id"])
                else:
                    self.assertEqual(result["status"], "superseded")
                    self.assertEqual(result["reason"], "main_advanced")
                    self.assertIsNone(host.owner)

    def test_ci_resumes_only_an_unmutated_upload_after_a_busy_observation(self):
        for remote_mutated in (False, True):
            with self.subTest(remote_mutated=remote_mutated), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                plan, host, gate = plan_fixture(root)
                ci.atomic_json(root / "plan.json", plan)
                action = host.action

                def fail_pull(step, plan):
                    if step == "upload":
                        raise DeploymentError("artifact_pull_failed")
                    action(step, plan)

                controller = ci.Controller(root / "state", gate, host)
                with patch.object(host, "action", side_effect=fail_pull), \
                     patch.object(host, "observe", side_effect=DeploymentError("remote_operation_busy")):
                    first = controller.apply(plan)
                self.assertEqual(ci.controller_result(plan, first)["retry_action"], "resume")
                self.assertEqual(host.owner, plan["deployment_id"])
                host.mutated = remote_mutated
                with patch.object(ci, "SshHost", return_value=host), patch.object(ci, "Github", return_value=gate), \
                     patch("signal.signal"), contextlib.redirect_stdout(io.StringIO()):
                    ci.main(["resume", "--sha", plan["source"]["git_sha"], "--run-id", str(plan["ci"]["run_id"]),
                             "--attempt", str(plan["ci"]["verification_attempt"]), "--directory", str(root)])
                result = json.loads((root / "result.json").read_text())
                self.assertEqual(result["deployment_id"], plan["deployment_id"])
                self.assertFalse(host.recovered)
                if remote_mutated:
                    self.assertEqual(result["status"], "manual_required")
                    self.assertIsNone(result["retry_action"])
                    self.assertEqual(host.owner, plan["deployment_id"])
                else:
                    self.assertEqual(result["status"], "blocked")
                    self.assertEqual(result["retry_action"], "ssh_upload")
                    self.assertIsNone(host.owner)
                    self.assertFalse((root / "state/active").exists())

    def test_archive_rejects_paths_links_and_duplicate_files(self):
        for kind in ("traversal", "link", "duplicate"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                archive = root / "artifact.zip"
                with zipfile.ZipFile(archive, "w") as bundle:
                    if kind == "traversal":
                        bundle.writestr("../tsz-rust", b"outside")
                    elif kind == "link":
                        entry = zipfile.ZipInfo("tsz-rust")
                        entry.external_attr = (stat.S_IFLNK | 0o777) << 16
                        bundle.writestr(entry, b"/etc/passwd")
                    else:
                        bundle.writestr("tsz-rust", b"one")
                        bundle.writestr("tsz-rust", b"two")
                with self.assertRaises(DeploymentError):
                    ci.extract_artifact(archive, root / "bundle", {"tsz-rust"})
                self.assertFalse((root / "tsz-rust").exists())

    def test_receipt_mismatch_is_rejected_before_executing_downloaded_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'source'; source.mkdir()
            plan, _, _ = plan_fixture(source)
            receipt = json.loads((source / 'release-smoke-receipt.json').read_text())
            receipt['artifact_sha256'] = '0' * 64
            metadata = json.loads((source / 'artifact.json').read_text())
            repo = Mock()
            repo.artifacts.return_value = [{'id': 102, 'name': 'release-smoke-' + plan['source']['git_sha'] + '-attempt-2', 'expired': False}]
            repo.api.return_value = metadata
            def download(record, destination, expected):
                destination.mkdir(parents=True)
                if expected == {'release-smoke-receipt.json'}:
                    (destination / 'release-smoke-receipt.json').write_text(json.dumps(receipt))
                else:
                    for name in ['tsz-rust', 'tsz-rust.manifest.json']:
                        (destination / name).write_bytes((source / name).read_bytes())
                    (destination / 'tsz-rust.sha256').write_text(plan['artifact_sha256'])
            repo.download.side_effect = download
            candidate = {'candidate_sha': plan['source']['git_sha'], 'ci_run_id': plan['ci']['run_id'],
                         'attempt': 2, 'git_tree': plan['source']['git_tree']}
            with patch.object(ci.subprocess, 'run') as execute, self.assertRaisesRegex(DeploymentError, 'release_verification_mismatch'):
                ci.prepare_bundle(repo, candidate, root / 'download')
            execute.assert_not_called()

    def test_expired_baseline_uses_verified_deployed_artifact_for_forward_upgrade(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plan, host, repo = plan_fixture(root)
            baseline = copy.deepcopy(plan['baseline'])
            baseline['deployment_manifest']['ci']['artifact_id'] = 202
            info = json.loads((root / 'deploy-info.json').read_text())
            info['migrations'].append({'version': 2, 'direction': 'up', 'checksum': 'd' * 96, 'transactional': True})
            (root / 'deploy-info.json').write_text(json.dumps(info))
            repo.api = Mock(return_value={'id': 202, 'expired': True})
            host.download_baseline = Mock()
            with patch.object(ci, 'prepare_runtime_images') as images, patch.object(ci, 'rehearse') as upgrade:
                ci.migration_evidence(repo, host, root, baseline)
            images.assert_called_once()
            host.download_baseline.assert_called_once_with(baseline, root.parent / 'baseline-artifact')
            self.assertEqual(upgrade.call_args.args[0].recovery_mode, 'forward_only')
            self.assertTrue(upgrade.call_args.args[0].baseline_deployed)

    def test_only_identified_parallel_deployments_wait(self):
        host = Mock()
        host.baseline.side_effect = DeploymentError("transport_failed")
        with patch.object(ci.time, "sleep") as sleep, self.assertRaises(DeploymentError):
            ci.wait_for_baseline(host)
        sleep.assert_not_called()

    def test_superseded_queued_job_leaves_previous_owner_alone(self):
        host, repo = Mock(), Mock()
        host.baseline.side_effect = [DeploymentError("deployment_in_progress"), AssertionError("still waiting")]
        host.inspect.return_value = {"owner": "previous", "safe_abort": True}
        host.abort_stale.side_effect = AssertionError("obsolete job tried to abort previous owner")
        repo.candidate.side_effect = [{"status": "current"}, {"status": "superseded", "reason": "main_advanced"}]
        with tempfile.TemporaryDirectory() as directory:
            result = ci.deploy(repo, host, "a" * 40, 17, 2, directory)
        self.assertEqual(result["status"], "superseded")
        host.abort_stale.assert_not_called()

    def test_wait_for_baseline_aborts_a_stale_unmutated_transaction_once(self):
        host = Mock()
        baseline = {"deployment_manifest": {"source": {"git_sha": "a" * 40}}}
        host.baseline.side_effect = [DeploymentError("deployment_in_progress"), baseline]
        host.verify_existing.return_value = {"verified": True, "git_sha": "a" * 40}
        host.inspect.return_value = {"owner": "old", "safe_abort": True}
        host.abort_stale.return_value = {"aborted": True, "owner": "old"}
        with patch.object(ci, "validate_deployment"), patch.object(ci.time, "monotonic", side_effect=[0, 1, 1, 1]):
            result = ci.wait_for_baseline(host, seconds=0)
        self.assertEqual(result, baseline)
        host.abort_stale.assert_called_once_with()

    def test_wait_for_baseline_aborts_safe_stale_transaction_immediately(self):
        host = Mock()
        baseline = {"deployment_manifest": {"source": {"git_sha": "a" * 40}}}
        host.baseline.side_effect = [DeploymentError("deployment_in_progress"), baseline]
        host.verify_existing.return_value = {"verified": True, "git_sha": "a" * 40}
        host.inspect.return_value = {"owner": "old", "safe_abort": True}
        host.abort_stale.return_value = {"aborted": True, "owner": "old"}
        with patch.object(ci, "validate_deployment"), patch.object(ci.time, "monotonic", return_value=0):
            result = ci.wait_for_baseline(host, seconds=15 * 60)
        self.assertEqual(result, baseline)
        host.abort_stale.assert_called_once_with()

    def test_wait_allows_upload_to_finish_after_queue_start_before_safe_abort(self):
        host = Mock()
        baseline = {"deployment_manifest": {"source": {"git_sha": "a" * 40}}}
        busy = DeploymentError("deployment_in_progress")
        host.baseline.side_effect = [busy, busy, busy, baseline]
        host.verify_existing.return_value = {"verified": True, "git_sha": "a" * 40}
        previous = {"active": True, "owner": "old", "mutation_started": False,
                    "candidate_pid": None, "candidate_pid_invalid": False, "safe_abort": False}
        uploaded = dict(previous, completed=["backup", "upload"], pending=None, operation_busy=False)
        host.inspect.side_effect = [
            dict(previous, completed=["backup"], pending="upload", operation_busy=True, age_seconds=500),
            dict(uploaded, age_seconds=840),
            dict(uploaded, age_seconds=905, safe_abort=True),
        ]
        clock = [0]
        def abort():
            if clock[0] < 1860:
                raise DeploymentError("stale_recovery_not_safe")
            return {"aborted": True, "owner": "old"}
        host.abort_stale.side_effect = abort
        with patch.object(ci, "validate_deployment"), patch.object(ci.time, "monotonic", lambda: clock[0]), \
             patch.object(ci.time, "sleep", side_effect=lambda _: clock.__setitem__(0, 1800 if not clock[0] else 1865)):
            self.assertEqual(ci.wait_for_baseline(host), baseline)
        host.abort_stale.assert_called_once_with()

    def test_queue_timeout_never_tries_to_abort_an_unsafe_transaction(self):
        for snapshot in ({"active": False}, {"active": True, "mutation_started": True},
                         {"active": True, "owner": "busy", "mutation_started": False,
                          "pending": "upload", "operation_busy": True}):
            host = Mock()
            host.baseline.side_effect = DeploymentError("deployment_in_progress")
            host.inspect.return_value = dict(snapshot, safe_abort=False)
            host.abort_stale.side_effect = DeploymentError("stale_recovery_not_safe")
            with self.subTest(snapshot=snapshot), patch.object(ci.time, "monotonic", side_effect=[0, 9999]), \
                 self.assertRaisesRegex(DeploymentError, "^deployment_queue_timeout$"):
                ci.wait_for_baseline(host)
            host.abort_stale.assert_not_called()

    def test_wait_for_baseline_retries_when_stale_abort_is_still_busy(self):
        host = Mock()
        baseline = {"deployment_manifest": {"source": {"git_sha": "a" * 40}}}
        host.baseline.side_effect = [
            DeploymentError("deployment_in_progress"),
            DeploymentError("deployment_in_progress"),
            baseline,
        ]
        host.verify_existing.return_value = {"verified": True, "git_sha": "a" * 40}
        host.inspect.return_value = {"owner": "old", "safe_abort": True}
        host.abort_stale.side_effect = [DeploymentError("remote_operation_busy"), {"aborted": True}]
        with (
            patch.object(ci, "validate_deployment"),
            patch.object(ci.time, "monotonic", side_effect=[0, 1, 1, 1, 2, 2, 2, 3]),
            patch.object(ci.time, "sleep") as sleep,
        ):
            result = ci.wait_for_baseline(host, seconds=0)
        self.assertEqual(result, baseline)
        self.assertEqual(host.abort_stale.call_count, 2)
        self.assertIn(10, [call.args[0] for call in sleep.call_args_list])

    def test_summary_failure_does_not_replace_real_publication_outcome(self):
        with tempfile.TemporaryDirectory() as directory:
            for status in ('accepted', 'recovered'):
                with self.subTest(status=status), patch.dict(os.environ, {'GITHUB_STEP_SUMMARY': directory}), \
                     contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    result = ci.write_result(directory, {'status': status}, ci.time.monotonic())
                    self.assertEqual(result['status'], status)
                    self.assertEqual(json.loads((Path(directory) / 'result.json').read_text())['status'], status)


class WorkflowTests(unittest.TestCase):
    root = Path(__file__).resolve().parents[1]

    def test_public_workflow_only_routes_successful_main_ci_to_one_deployer(self):
        workflow = (self.root / ".github/workflows/deploy-tshb-test.yml").read_text()
        self.assertIn("workflow_run:", workflow)
        self.assertIn("branches: [main]", workflow)
        dispatch, deploy = workflow.split("\n  deploy:\n", 1)
        for job, operator in ((dispatch, "!="), (deploy, "==")):
            condition = job.split("if: >-\n", 1)[1].split("runs-on:", 1)[0]
            for clause in (
                f"vars.TSHB_TEST_VPC_DEPLOY_REPO {operator} ''",
                "github.repository_id == '1330509180'",
                "github.event.workflow_run.head_repository.id == github.event.repository.id",
                "github.event.workflow_run.head_branch == 'main'",
                "(github.event.workflow_run.event == 'push' || github.event.workflow_run.event == 'workflow_dispatch')",
                "github.event.workflow_run.conclusion == 'success'",
            ):
                self.assertIn(clause, condition)
        self.assertIn("run: bash ops/dispatch_vpc_deploy.sh", dispatch)
        self.assertNotIn("TSHB_TEST_SSH_KEY", dispatch)
        self.assertIn("run: bash ops/run_deploy_ci.sh", deploy)
        self.assertIn('--pull-from-github', deploy)

    def test_private_workflow_requires_main_and_a_verified_candidate_before_ssh(self):
        workflow = (self.root / "docs/features/backend-auto-deploy/deploy-tshb-test-vpc.yml").read_text()
        self.assertIn("if: github.event.repository.private == true && github.ref == 'refs/heads/main'", workflow)
        self.assertIn("runs-on: [self-hosted, linux, x64, tshb-test-vpc]", workflow)
        self.assertIn(f"repository: {ci.REPOSITORY}", workflow)
        self.assertIn("ref: refs/heads/main", workflow)
        self.assertIn("persist-credentials: false", workflow)
        for run in ("bash ops/check_vpc_deploy_ssh.sh", "bash ops/run_deploy_ci.sh"):
            step = next(step for step in workflow.split("      - name: ") if f"run: {run}" in step)
            self.assertIn("if: steps.candidate.outputs.current == 'true'", step)
        self.assertIn("include-hidden-files: true", workflow)
        self.assertNotIn("cargo build", workflow)


class WorkflowScriptTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.calls = self.directory / "calls.jsonl"
        self.env = {**os.environ, "PATH": f"{self.directory}:{os.environ['PATH']}",
                    "FAKE_CALLS": str(self.calls), "GH_TOKEN": "fake-token", "DEPLOY_REPO": "owner/deploy",
                    "DEPLOY_SHA": "a" * 40, "DEPLOY_CI_RUN": "17", "DEPLOY_CI_ATTEMPT": "2"}

    def fake(self, name, body):
        script = self.directory / name
        script.write_text(f"#!{sys.executable}\nimport json, os, sys\n"
                          "with open(os.environ['FAKE_CALLS'], 'a') as log:\n"
                          "    log.write(json.dumps(sys.argv[1:]) + '\\n')\n" + body)
        script.chmod(0o700)

    def run_script(self, script, *arguments, **env):
        result = subprocess.run(["bash", str(WorkflowTests.root / "ops" / script), *arguments],
                                cwd=self.directory, env={**self.env, **env}, capture_output=True, text=True)
        calls = [json.loads(line) for line in self.calls.read_text().splitlines()] if self.calls.exists() else []
        self.calls.unlink(missing_ok=True)
        return result, calls

    def fake_github(self):
        self.fake("gh", "if sys.argv[2] == 'repos/owner/deploy':\n"
                       "    print(os.environ.get('FAKE_REPOSITORY_MATCH', 'true'))\n"
                       "else:\n"
                       "    print(os.environ.get('FAKE_WORKFLOW_RUN', '123456'))\n"
                       "    sys.exit(int(os.environ.get('FAKE_DISPATCH_STATUS', '0')))\n")

    def test_dispatch_validates_inputs_without_calling_github(self):
        self.fake_github()
        for field, value in (("GH_TOKEN", ""), ("DEPLOY_REPO", "https://example.com/deploy"),
                             ("DEPLOY_SHA", "bad"), ("DEPLOY_CI_RUN", "-1"), ("DEPLOY_CI_ATTEMPT", "0")):
            with self.subTest(field=field):
                result, calls = self.run_script("dispatch_vpc_deploy.sh", **{field: value})
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])

    def test_dispatch_rejects_a_public_repository_or_non_main_default_branch(self):
        self.fake_github()
        result, calls = self.run_script("dispatch_vpc_deploy.sh", FAKE_REPOSITORY_MATCH="false")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [["api", "repos/owner/deploy", "--jq", '.private == true and .default_branch == "main"']])

    def test_dispatch_only_sends_candidate_identity_and_reports_private_run(self):
        self.fake_github()
        result, calls = self.run_script("dispatch_vpc_deploy.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("123456", result.stdout)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[1][:4], ["api", "--method", "POST",
                         "repos/owner/deploy/actions/workflows/deploy-tshb-test-vpc.yml/dispatches"])
        self.assertEqual(calls[1][8:], ["-f", "ref=main", "-f", f"inputs[sha]={self.env['DEPLOY_SHA']}",
                                        "-f", "inputs[run_id]=17", "-f", "inputs[attempt]=2"])

    def test_dispatch_error_or_missing_receipt_is_not_retried(self):
        self.fake_github()
        for env in ({"FAKE_DISPATCH_STATUS": "19"}, {"FAKE_WORKFLOW_RUN": ""}):
            with self.subTest(env=env):
                result, calls = self.run_script("dispatch_vpc_deploy.sh", **env)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertEqual(len(calls), 2)

    def test_vpc_requires_direct_private_ssh_before_connecting(self):
        interpreter = self.directory / "python3"
        interpreter.symlink_to(sys.executable)
        self.fake("ssh", "if sys.argv[1] == '-G':\n    print(os.environ['FAKE_SSH_CONFIGURATION'])\n")
        for config in ("hostname 8.8.8.8", "hostname invalid", "hostname 10.0.0.1\nproxyjump gateway",
                       "hostname 10.0.0.1\nproxycommand ssh gateway", "hostname 10.0.0.1\ncontrolpath /tmp/socket"):
            with self.subTest(config=config):
                result, calls = self.run_script("check_vpc_deploy_ssh.sh", FAKE_SSH_CONFIGURATION=config)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [["-G", "tshb-test"]])
        result, calls = self.run_script("check_vpc_deploy_ssh.sh", FAKE_SSH_CONFIGURATION="hostname 10.0.0.1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[1], ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o",
                                    "ConnectTimeout=10", "tshb-test", "true"])

    def test_runner_retries_only_known_transport_failures(self):
        self.fake("sleep", "")
        self.fake("python3", """from pathlib import Path
if sys.argv[1] == '-c':
    os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
sys.path.insert(0, os.environ['OPS'])
from deploy_ci import controller_result
directory = Path(sys.argv[sys.argv.index('--directory') + 1])
if directory.name == 'attempt-1':
    state = json.loads(os.environ['FAKE_RESULT'])
    plan = {'deployment_id': 'fixture', 'source': {'git_sha': os.environ['DEPLOY_SHA']}}
    if 'status' in state:
        state = controller_result(plan, state)
    (directory / 'result.json').write_text(json.dumps(state))
    sys.exit(12)
sys.exit(int(os.environ.get('SECOND_EXIT', '0')))
""")
        pull = ["--pull-from-github"]
        blocked_pull = {"status": "blocked", "failed_stage": "artifact_pull_failed"}
        cases = [
            (blocked_pull, pull, [pull, ["--public-ssh-fallback"]], 0),
            (blocked_pull, pull, [pull, ["--public-ssh-fallback"]], 23),
            ({"status": "blocked", "failed_stage": "artifact_upload_failed"}, [], [[], []], 0),
            ({"status": "manual_required", "recovery_error": "remote_operation_busy"}, [], [[]], 0),
            ({"status": "manual_required", "failed_stage": "artifact_pull_failed",
              "recovery_error": "remote_operation_busy"}, pull, [pull], 0),
            ({"failed_stage": "artifact_pull_failed"}, pull, [pull], 0),
            ({"status": "recovered", "failed_stage": "artifact_pull_failed"}, pull, [pull], 0),
            ({"status": "blocked", "failed_stage": "artifact_pull_digest_mismatch"}, pull, [pull], 0),
            ({"status": "failed", "failed_stage": "postflight_failed"}, [], [[]], 0),
        ]
        for index, (evidence, arguments, transports, second_exit) in enumerate(cases):
            with self.subTest(evidence=evidence, arguments=arguments, second_exit=second_exit):
                root = self.directory / f"evidence-{index}"
                result, calls = self.run_script("run_deploy_ci.sh", str(root), *arguments,
                                                OPS=str(WorkflowTests.root / "ops"),
                                                FAKE_RESULT=json.dumps(evidence), SECOND_EXIT=str(second_exit))
                deploy_calls = [call for call in calls if call[:3] == ["-u", "ops/deploy_ci.py", "deploy"]]
                self.assertEqual(deploy_calls, [
                    ["-u", "ops/deploy_ci.py", "deploy", "--sha", self.env["DEPLOY_SHA"],
                     "--run-id", "17", "--attempt", "2", "--directory", str(root / f"attempt-{n}"), *flags]
                    for n, flags in enumerate(transports, 1)
                ])
                if len(transports) == 1:
                    self.assertEqual(result.returncode, 12, result.stderr)
                elif second_exit:
                    self.assertNotEqual(result.returncode, 0, result.stderr)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)


    def test_runner_resumes_the_staging_transaction_before_switching_to_ssh(self):
        self.fake("sleep", "")
        self.fake("python3", """from pathlib import Path
if sys.argv[1] == '-c':
    os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
sys.path.insert(0, os.environ['OPS'])
from deploy_ci import controller_result
directory = Path(sys.argv[sys.argv.index('--directory') + 1])
if directory.name == 'attempt-1':
    plan = {'deployment_id':'fixture','source':{'git_sha':os.environ['DEPLOY_SHA']},
            'overlap_from':os.environ['OVERLAP']}
    status = os.environ['RESUME_STATUS'] if sys.argv[3] == 'resume' else 'manual_required'
    state = {'status':status, 'failed_stage':'artifact_pull_failed', 'mutation_started':False, 'pending':'upload',
             'recovery_error':'remote_operation_busy' if status == 'manual_required' else None}
    (directory / 'result.json').write_text(json.dumps(controller_result(plan, state)))
    sys.exit(12)
""")
        for overlap in ("", "b" * 40):
            for outcome in ("blocked", "manual_required"):
                with self.subTest(overlap=overlap, outcome=outcome):
                    root = self.directory / f"{overlap}-{outcome}"
                    result, calls = self.run_script("run_deploy_ci.sh", str(root), "--pull-from-github",
                                                    OPS=str(WorkflowTests.root / "ops"),
                                                    OVERLAP=overlap, RESUME_STATUS=outcome)
                    commands = [call for call in calls if call[:2] == ["-u", "ops/deploy_ci.py"]]
                    for call in commands:
                        if call[2] == "resume":
                            self.assertEqual(call[call.index("--directory") + 1], str(root / "attempt-1"))
                    if outcome == "blocked":
                        self.assertEqual([call[2] for call in commands], ["deploy", "resume", "deploy"])
                        self.assertIn("--public-ssh-fallback", commands[-1])
                        self.assertEqual(result.returncode, 0, result.stderr)
                    else:
                        self.assertEqual([call[2] for call in commands], ["deploy", "resume", "resume", "resume"])
                        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
