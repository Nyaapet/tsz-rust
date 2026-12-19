import contextlib
import copy
import gzip
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import signal
import sys
import tempfile
import time
import unittest
import uuid
from unittest.mock import Mock, patch
import zipfile

sys.path.insert(0, str(Path(__file__).parent))

import deployment_host as host
from deploy_test import identity_hash
from test_deploy_test import plan_fixture


class HostOperationTests(unittest.TestCase):
    @contextlib.contextmanager
    def environment(self, root):
        with patch.object(host.slots, "SYSTEMD", root / "systemd"), patch.multiple(
            host, ROOT=root / "server", LOCK=root / "server/deploy.lock",
                              CROSS_DEPLOY_LOCK=root / "server/cross.lock",
                              BINARY=root / "server/target/release/tsz-rust", MANIFEST=root / "api.json",
            TRANSACTIONS=root / "server/transactions",
        ):
            yield

    def prepare(self, root):
        plan, _, _ = plan_fixture(root)
        host.BINARY.parent.mkdir(parents=True)
        host.BINARY.write_bytes(b"previous-binary")
        (host.ROOT / '.env').write_text('DATABASE_URL=postgresql://synthetic/baseline\nREDIS_URL=redis://synthetic/0\n')
        host.MANIFEST.write_text(json.dumps(plan["baseline"]["deployment_manifest"]))
        return plan

    def acquire(self, plan):
        with patch.object(host, "baseline_matches"), patch.object(host, 'check_running_configuration', return_value=host.configuration_identity(host.configuration())):
            host.dispatch("acquire", plan, None)

    def test_preflight_accepts_either_login_reward_setting_without_changing_it(self):
        for enabled in ('true', 'false'):
            with self.subTest(enabled=enabled), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.environment(root):
                    plan = self.prepare(root)
                    environment = host.ROOT / '.env'
                    environment.write_text(environment.read_text() + f'LOGIN_REWARD_ENABLED={enabled}\n')
                    original = environment.read_bytes()
                    with patch.object(host, 'baseline_matches') as baseline, \
                         patch.object(host.business, 'check_auth_schema') as schema, \
                         patch.object(host.business, 'random_credentials'), patch.object(host.auth, 'preflight') as tls:
                        result = host.preflight(plan)
                        self.assertTrue(result['ready'])
                        self.assertEqual(result['scheduled_backup']['status'], 'warning')
                        baseline.assert_called_once_with(plan)
                        schema.assert_called_once()
                        tls.assert_called_once()
                    self.assertEqual(environment.read_bytes(), original)

    def test_login_reward_drift_still_blocks_candidate_and_formal_start(self):
        for original, changed in (('true', 'false'), ('false', 'true')):
            with self.subTest(original=original), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.environment(root):
                    plan = self.prepare(root)
                    environment = host.ROOT / '.env'
                    environment.write_text(environment.read_text() + f'LOGIN_REWARD_ENABLED={original}\n')
                    self.acquire(plan)
                    environment.write_text(environment.read_text().replace(f'LOGIN_REWARD_ENABLED={original}', f'LOGIN_REWARD_ENABLED={changed}'))
                    with self.assertRaisesRegex(host.HostError, 'deployment_configuration_changed'):
                        host.process_environment(plan)
                    settings = f'EnvironmentFiles={environment} (ignore_errors=no)\nEnvironment=\nWorkingDirectory={host.ROOT}\n'.encode()
                    with patch.object(host, 'run', return_value=settings) as command:
                        with self.assertRaisesRegex(host.HostError, 'deployment_configuration_changed'):
                            host.start_formal(plan)
                        self.assertEqual(command.call_count, 1)

    def test_readiness_retries_http_protocol_errors_and_keeps_timeout(self):
        for mode in ('candidate', 'formal'):
            for error_type in (http.client.BadStatusLine, http.client.IncompleteRead):
                for ready_after_error in (True, False):
                    with self.subTest(mode=mode, error=error_type.__name__, ready=ready_after_error), tempfile.TemporaryDirectory() as directory:
                        root = Path(directory)
                        with self.environment(root):
                            plan = self.prepare(root)
                            self.acquire(plan)
                            response = Mock(status=200)
                            response.read.return_value = b'{"status":"ready"}'
                            client = Mock()
                            client.getresponse.return_value = response
                            error = error_type(b'partial')
                            if error_type is http.client.IncompleteRead:
                                response.read.side_effect = [error, b'{"status":"ready"}'] if ready_after_error else error
                            else:
                                client.getresponse.side_effect = [error, response] if ready_after_error else error
                            process = Mock(pid=123, poll=Mock(return_value=None))
                            with patch.object(host, 'run', return_value=b'0'), \
                                 patch.object(host.socket, 'socket'), \
                                 patch.object(host.subprocess, 'Popen', return_value=process), \
                                 patch.object(host.auth, 'check_formal') as formal, \
                                 patch.object(http.client, 'HTTPConnection', return_value=client), \
                                 patch.object(host.time, 'sleep') as sleep:
                                if ready_after_error:
                                    if mode == 'candidate':
                                        host.start_candidate(plan)
                                    else:
                                        host.wait_formal(host.BINARY)
                                else:
                                    with self.assertRaisesRegex(host.HostError, f'{mode}_readiness_timeout'):
                                        if mode == 'candidate':
                                            host.start_candidate(plan)
                                        else:
                                            host.wait_formal(host.BINARY)
                                attempts = 2 if ready_after_error else 120
                                self.assertEqual(client.request.call_count, attempts)
                                self.assertEqual(client.close.call_count, attempts)
                                self.assertEqual(sleep.call_count, 1 if ready_after_error else 120)
                                self.assertEqual(process.poll.call_count, attempts if mode == 'candidate' else 0)
                                self.assertEqual(formal.call_count, attempts if mode == 'formal' else 0)

    def test_owner_operation_lock_and_full_plan_hash_are_required(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                value = host.state(plan)
                self.assertEqual(value["plan_sha256"], identity_hash(plan))
                self.assertEqual(json.loads((host.transaction(plan) / "plan.json").read_text()), plan)
                changed = dict(plan, artifact_sha256="0" * 64)
                with self.assertRaisesRegex(host.HostError, "remote_state_mismatch"):
                    host.state(changed)
                with host.operation(plan), self.assertRaisesRegex(host.HostError, "remote_operation_busy"):
                    host.observe(plan)
                (host.LOCK / "owner").write_text("another-owner")
                with self.assertRaisesRegex(host.HostError, "owner_mismatch"):
                    host.dispatch("cutover", plan, None)

    def test_cutover_worker_ignores_hangup_before_dispatch(self):
        def dispatch(name, plan, credentials):
            self.assertEqual(name, "cutover")
            self.assertEqual(signal.getsignal(signal.SIGHUP), signal.SIG_IGN)
            return {}

        original = {sig: signal.getsignal(sig) for sig in (signal.SIGHUP, signal.SIGTERM)}
        try:
            with patch.object(host, "dispatch", side_effect=dispatch), patch.object(host.sys, "stdout", io.StringIO()):
                host.entry({"action": "cutover", "plan": {}})
        finally:
            for sig, handler in original.items():
                signal.signal(sig, handler)

    def test_inspect_reports_and_aborts_old_unmutated_transaction(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                os.utime(host.state_path(plan), (time.time() - host.STALE_TRANSACTION_SECONDS - 1,) * 2)
                observed = host.dispatch("inspect", None, None)
                self.assertTrue(observed["safe_abort"])
                result = host.dispatch("abort_stale", None, None)
                self.assertEqual(result["owner"], plan["deployment_id"])
                self.assertFalse(host.LOCK.exists())
                self.assertEqual(host.state(plan)["status"], "blocked")

    def test_stale_abort_refuses_recent_or_mutated_transaction(self):
        for mutated, old in ((False, False), (True, True)):
            with self.subTest(mutated=mutated, old=old), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.environment(root):
                    plan = self.prepare(root)
                    self.acquire(plan)
                    value = host.state(plan)
                    value["mutation_started"] = mutated
                    host.atomic(host.state_path(plan), value)
                    if old:
                        os.utime(host.state_path(plan), (time.time() - host.STALE_TRANSACTION_SECONDS - 1,) * 2)
                    with self.assertRaisesRegex(host.HostError, "stale_recovery_not_safe"):
                        host.dispatch("abort_stale", None, None)

    def test_stale_abort_fails_closed_on_corrupt_candidate_pid_marker(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                (host.LOCK / "candidate_pid").write_text("not-a-pid")
                os.utime(host.state_path(plan), (time.time() - host.STALE_TRANSACTION_SECONDS - 1,) * 2)
                observed = host.dispatch("inspect", None, None)
                self.assertTrue(observed["candidate_pid_invalid"])
                self.assertFalse(observed["safe_abort"])
                with self.assertRaisesRegex(host.HostError, "remote_candidate_pid_invalid"):
                    host.dispatch("abort_stale", None, None)
                self.assertTrue(host.LOCK.exists())

    def test_upload_is_owned_digest_checked_and_interrupt_leaves_no_live_change(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                original = host.BINARY.read_bytes()
                host.dispatch("backup", plan, None)
                with patch.object(host.sys, "stdout", io.StringIO()), self.assertRaises(SystemExit):
                    host.receive(plan, io.BytesIO(b"partial wrong artifact"))
                self.assertEqual(host.BINARY.read_bytes(), original)
                self.assertEqual(host.state(plan)["pending"], "upload")
                with patch.object(host, "baseline_matches"):
                    host.dispatch("abort", plan, None)
                self.assertFalse(host.LOCK.exists())
                self.assertTrue((host.transaction(plan) / "incoming").is_file())

    def test_upload_retry_is_idempotent_after_remote_ack(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.dispatch("backup", plan, None)
                with patch.object(host.sys, "stdout", io.StringIO()):
                    host.receive(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                    host.receive(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                self.assertEqual(host.state(plan)["completed"], ["backup", "upload"])
                self.assertEqual(host.sha(host.transaction(plan) / "incoming"), plan["artifact_sha256"])

    def test_compressed_upload_is_decompressed_before_digest_verification(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.dispatch("backup", plan, None)
                payload = Path(plan["artifact_path"]).read_bytes()
                with patch.object(host.sys, "stdout", io.StringIO()):
                    host.receive(plan, io.BytesIO(gzip.compress(payload, mtime=0)), "gzip")
                self.assertEqual(host.sha(host.transaction(plan) / "incoming"), plan["artifact_sha256"])

    def test_retry_reuses_only_verified_upload_from_the_aborted_owner(self):
        for change in ("none", "corrupt", "different_ci"):
            with self.subTest(change=change), tempfile.TemporaryDirectory() as directory, self.environment(Path(directory)):
                old = self.prepare(Path(directory))
                self.acquire(old)
                host.dispatch("backup", old, None)
                binary = Path(old["artifact_path"]).read_bytes()
                with contextlib.redirect_stdout(io.StringIO()):
                    host.receive(old, io.BytesIO(binary))
                os.utime(host.state_path(old), (time.time() - 901,) * 2)
                aborted = host.abort_stale_deployment()
                plan = dict(old, deployment_id=str(uuid.uuid4()))
                if change == "different_ci":
                    plan["ci"] = dict(old["ci"], artifact_id=987)
                if change == "corrupt":
                    (host.transaction(old) / "incoming").write_bytes(b"x" * len(binary))
                self.acquire(plan)
                host.dispatch("backup", plan, None)
                download = {"url": "https://productionresultssa9.blob.core.windows.net/a?sig=fixture",
                            "archive_bytes": 100, "binary_bytes": len(binary), "archive_sha256": "a" * 64,
                            "aborted_owner": aborted["owner"]}
                with patch.object(host, "download_archive", side_effect=host.HostError("network_called")):
                    if change == "none":
                        host.pull_artifact(plan, download)
                        self.assertEqual((host.transaction(plan) / "incoming").read_bytes(), binary)
                        self.assertEqual(host.state(plan)["completed"], ["backup", "upload"])
                    else:
                        with self.assertRaisesRegex(host.HostError, "network_called"):
                            host.pull_artifact(plan, download)
                        self.assertEqual(host.state(plan)["completed"], ["backup"])

    def test_github_pull_verifies_archive_and_binary_before_marking_upload_complete(self):
        for failure in (None, "url", "network", "disk", "size", "archive_digest", "binary_digest", "completion_reply"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.environment(root):
                    plan = self.prepare(root)
                    self.acquire(plan)
                    host.dispatch("backup", plan, None)
                    binary = Path(plan["artifact_path"]).read_bytes()
                    if failure == "binary_digest":
                        binary = b"x" * len(binary)
                    archive = io.BytesIO()
                    with zipfile.ZipFile(archive, "w") as bundle:
                        bundle.writestr("tsz-rust", binary)
                        bundle.writestr("tsz-rust.manifest.json", "{}")
                        bundle.writestr("tsz-rust.sha256", "")
                    data = archive.getvalue()
                    url = "https://productionresultssa9.blob.core.windows.net/container/artifact.zip?sig=fixture"
                    download = {"url": url, "archive_bytes": len(data), "binary_bytes": len(binary),
                                "archive_sha256": hashlib.sha256(data).hexdigest()}
                    opener = Mock()
                    response = io.BytesIO(data)
                    response.status = 200
                    opener.open.return_value = response
                    if failure == "url":
                        download["url"] = "https://productionresultssa9.blob.core.windows.net.example.com/archive?sig=fixture"
                    elif failure == "network":
                        opener.open.side_effect = OSError("sensitive signed URL")
                    elif failure == "size":
                        download["archive_bytes"] -= 1
                    elif failure == "archive_digest":
                        download["archive_sha256"] = "0" * 64
                    incoming = host.transaction(plan) / "incoming"
                    original = host.BINARY.read_bytes()
                    with patch.object(host.urllib.request, "build_opener", return_value=opener):
                        if failure == "completion_reply":
                            complete_upload = host.complete_upload

                            def lose_reply(plan, value):
                                complete_upload(plan, value)
                                raise host.HostError("artifact_pull_failed")

                            with patch.object(host, "complete_upload", side_effect=lose_reply):
                                with self.assertRaisesRegex(host.HostError, "^artifact_pull_failed$"):
                                    host.pull_artifact(plan, download)
                            self.assertEqual(incoming.read_bytes(), binary)
                            self.assertEqual(host.pull_artifact(plan, download), {"done": "upload"})
                            opener.open.assert_called_once()
                        elif failure == "disk":
                            with patch.object(host.os, "pwrite", side_effect=OSError("no space left")):
                                with self.assertRaisesRegex(host.HostError, "^artifact_archive_write_failed$"):
                                    host.pull_artifact(plan, download)
                            self.assertFalse(incoming.exists())
                            self.assertEqual(host.state(plan)["completed"], ["backup"])
                        elif failure:
                            with self.assertRaisesRegex(host.HostError, "artifact_pull_|uploaded_digest_mismatch") as error:
                                host.pull_artifact(plan, download)
                            self.assertNotIn("sensitive signed URL", str(error.exception))
                            self.assertFalse(incoming.exists())
                            self.assertEqual(host.state(plan)["completed"], ["backup"])
                        else:
                            self.assertEqual(host.pull_artifact(plan, download), {"done": "upload"})
                            self.assertEqual(host.pull_artifact(plan, download), {"done": "upload"})
                            opener.open.assert_called_once_with(url, timeout=20)
                            self.assertEqual(incoming.read_bytes(), binary)
                            self.assertEqual(host.state(plan)["completed"], ["backup", "upload"])
                            incoming.write_bytes(b"changed after completion")
                            with self.assertRaisesRegex(host.HostError, "^uploaded_digest_mismatch$"):
                                host.pull_artifact(plan, download)
                    if failure == "url":
                        opener.open.assert_not_called()
                    self.assertEqual(host.BINARY.read_bytes(), original)

    def test_parallel_pull_requires_four_exact_ranges_and_the_assembled_digest(self):
        from threading import Barrier

        data = bytes(range(251)) * 18001
        download = {"url": "https://example.invalid/artifact", "archive_bytes": len(data),
                    "archive_sha256": hashlib.sha256(data).hexdigest()}
        for failure, expected in [(None, None), ("header", "artifact_pull_range_mismatch"),
                                  ("short", "artifact_pull_size_mismatch"), ("ignored", "artifact_pull_failed"),
                                  ("corrupt", "artifact_pull_digest_mismatch")]:
            with self.subTest(failure=failure), tempfile.TemporaryFile() as archive:
                simultaneous = Barrier(4, timeout=5)
                intervals = []

                def open_range(request, timeout):
                    self.assertEqual(timeout, 20)
                    start, end = map(int, request.get_header("Range").removeprefix("bytes=").split("-"))
                    intervals.append((start, end + 1))
                    simultaneous.wait()
                    part = data[start:end + 1]
                    if start == 0 and failure == "short":
                        part = part[:-1]
                    if start == 0 and failure == "corrupt":
                        part = b"X" + part[1:]
                    response = io.BytesIO(part)
                    response.status = 200 if start == 0 and failure == "ignored" else 206
                    response.getheader = lambda _: ("bytes 0-0/1" if start == 0 and failure == "header"
                                                     else f"bytes {start}-{end}/{len(data)}")
                    return response

                with patch.object(host.urllib.request, "build_opener") as opener:
                    opener.return_value.open.side_effect = open_range
                    if expected:
                        with self.assertRaisesRegex(host.HostError, "^" + expected + "$"):
                            host.download_archive(archive, download)
                    else:
                        host.download_archive(archive, download)
                        archive.seek(0)
                        self.assertEqual(archive.read(), data)
                self.assertEqual(sorted(intervals),
                                 [(len(data) * i // 4, len(data) * (i + 1) // 4) for i in range(4)])

    def test_ranged_pull_preserves_integrity_failure_alongside_network_failure(self):
        from threading import Barrier, Event

        size = 4 * 1024 * 1024
        download = {"url": "https://example.invalid/artifact", "archive_bytes": size,
                    "archive_sha256": "0" * 64}
        simultaneous = Barrier(4, timeout=5)
        cancelled = Event()

        def open_range(request, timeout):
            start, end = map(int, request.get_header("Range").removeprefix("bytes=").split("-"))
            simultaneous.wait()
            if start == 0:
                raise OSError("network interrupted")
            self.assertTrue(cancelled.wait(5))
            response = io.BytesIO()
            response.status = 206
            response.getheader = lambda _: "bytes 0-0/1" if start == size // 4 else f"bytes {start}-{end}/{size}"
            return response

        shutdown = host.ThreadPoolExecutor.shutdown
        def deadline_during_shutdown(executor, **kwargs):
            shutdown(executor, **kwargs)
            raise host.HostError("artifact_pull_failed")

        for deadline in (False, True):
            with self.subTest(deadline=deadline), contextlib.ExitStack() as stack:
                cancelled.clear()
                archive = stack.enter_context(tempfile.TemporaryFile())
                opener = stack.enter_context(patch.object(host.urllib.request, "build_opener"))
                stack.enter_context(patch.object(host, "Event", return_value=cancelled))
                if deadline:
                    stack.enter_context(patch.object(host.ThreadPoolExecutor, "shutdown", deadline_during_shutdown))
                opener.return_value.open.side_effect = open_range
                with self.assertRaisesRegex(host.HostError, "^artifact_pull_range_mismatch$"):
                    host.download_archive(archive, download)

    def test_config_probe_verifies_upload_and_rejects_timeout_or_concurrent_edit(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.write_incoming(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                incoming = host.transaction(plan) / "incoming"

                def edit(*args, **kwargs):
                    with (host.ROOT / ".env").open("a") as env:
                        env.write("LEARNING_TRANSLATION_REVIEW_PROVIDER=opencode_go_decision\n")
                    return Mock(returncode=0, stdout=b"ok\n")

                with patch.object(host.subprocess, "run", side_effect=edit):
                    with self.assertRaisesRegex(host.HostError, "^deployment_configuration_changed$"):
                        host.begin_mutation(plan)
                with patch.object(host.subprocess, "run", side_effect=host.subprocess.TimeoutExpired("probe", 15)):
                    with self.assertRaisesRegex(host.HostError, "^candidate_config_check_timeout$"):
                        host.begin_mutation(plan)
                incoming.write_bytes(b"untrusted")
                with patch.object(host.subprocess, "run") as invoke:
                    with self.assertRaisesRegex(host.HostError, "^uploaded_digest_mismatch$"):
                        host.begin_mutation(plan)
                    invoke.assert_not_called()
                self.assertFalse(host.state(plan)["mutation_started"])

    def test_checked_config_cannot_drift_before_candidate_or_formal_start(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.write_incoming(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                host.begin_mutation(plan)
                with (host.ROOT / ".env").open("a") as env:
                    env.write("LEARNING_TRANSLATION_REVIEW_PROVIDER=opencode_go_decision\n")
                with self.assertRaisesRegex(host.HostError, "^deployment_configuration_changed$"):
                    host.process_environment(plan)
                with patch.object(host, "start_formal") as start, patch.object(host, "wait_formal"), \
                        patch.object(host, "stop_candidate"):
                    with self.assertRaisesRegex(host.HostError, "^deployment_configuration_changed$"):
                        host.action("formal_start", plan, None, None)
                    start.assert_not_called()

    def test_systemd_cannot_inject_unchecked_service_settings(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                self.prepare(root)
                settings = (f"EnvironmentFiles={host.ROOT}/.env (ignore_errors=no)\n"
                            f"WorkingDirectory={host.ROOT}\n")
                for extra in ("Environment=LEARNING_TRANSLATION_REVIEW_PROVIDER=opencode_go_decision",
                              "Environment=AZURE_SPEECH_ENABLED=",
                              "Environment=AVATAR_PUBLIC_BASE_URL=https://example.invalid",
                              "UnsetEnvironment=DEEPSEEK_API_KEY", "PassEnvironment=LEARNING_TRANSLATION_REVIEW_MODEL"):
                    with self.subTest(extra=extra), patch.object(host, "run", return_value=(settings+extra).encode()):
                        with self.assertRaisesRegex(host.HostError, "^service_configuration_override$"):
                            host.check_service_configuration()

    def test_managed_slot_file_must_match_the_template_before_cutover(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                self.prepare(root)
                slot = host.slots.LEGACY
                host.slots.provision(Mock(), slot)
                override = host.slots.override_file(slot)
                settings = (f"EnvironmentFiles={host.ROOT}/.env (ignore_errors=no)\n"
                            f"EnvironmentFiles={override} (ignore_errors=no)\n"
                            f"WorkingDirectory={host.ROOT}\n")
                with patch.object(host, "run", return_value=settings.encode()):
                    host.check_service_configuration(slot=slot)
                    with override.open("a") as extra:
                        extra.write("LEARNING_TRANSLATION_REVIEW_PROVIDER=opencode_go_decision\n")
                    with self.assertRaisesRegex(host.HostError, "^unsupported_slot_configuration$"):
                        host.check_service_configuration(slot=slot)

    def test_environment_file_must_have_the_same_meaning_for_systemd(self):
        with tempfile.TemporaryDirectory() as directory, self.environment(Path(directory)):
            self.prepare(Path(directory))
            env = host.ROOT / ".env"
            env.write_text("KEY='literal # hash'\n# comment\n")
            self.assertEqual(host.configuration(), {"KEY": "literal # hash"})
            for line in ("LEARNING_TRANSLATION_REVIEW_PROVIDER=deepseek # note", "export KEY=secret",
                         'KEY=some"thing"', 'KEY="unterminated'):
                with self.subTest(line=line):
                    env.write_text(line+"\n")
                    with self.assertRaises(host.HostError):
                        host.configuration()

    def test_formal_start_rechecks_snapshot_after_candidate_shutdown(self):
        with tempfile.TemporaryDirectory() as directory, self.environment(Path(directory)):
            plan = self.prepare(Path(directory))
            self.acquire(plan)
            host.write_incoming(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
            host.begin_mutation(plan)
            def change_during_shutdown(_plan):
                with (host.ROOT / ".env").open("a") as env:
                    env.write("LEARNING_TRANSLATION_REVIEW_PROVIDER=opencode_go_decision\n")
            settings = f"EnvironmentFiles={host.ROOT}/.env (ignore_errors=no)\nWorkingDirectory={host.ROOT}\n"
            with patch.object(host, "stop_candidate", side_effect=change_during_shutdown), \
                    patch.object(host, "run", return_value=settings.encode()) as command, patch.object(host, "wait_formal"):
                with self.assertRaisesRegex(host.HostError, "^deployment_configuration_changed$"):
                    host.action("formal_start", plan, None, None)
                self.assertEqual(command.call_count, 1)
                self.assertEqual(command.call_args.args[0][:2], ["systemctl", "show"])

    def test_backup_and_atomic_install_bind_original_and_ci_digest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.dispatch("backup", plan, None)
                with patch.object(host.sys, "stdout", io.StringIO()):
                    host.receive(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                with patch.object(host, "baseline_matches"), patch.object(host, "run", return_value=b"0"), \
                     patch.object(host, "start_candidate", side_effect=host.HostError("candidate_start_failed")):
                    with self.assertRaisesRegex(host.HostError, "candidate_start_failed"):
                        host.dispatch("cutover", plan, None)
                self.assertEqual(host.sha(host.BINARY), plan["artifact_sha256"])
                self.assertFalse(host.MANIFEST.exists())
                self.assertEqual((host.transaction(plan) / "backup/tsz-rust").read_bytes(), b"previous-binary")

    def test_failed_migration_recovery_never_restores_old_binary_or_unlocks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.dispatch("backup", plan, None)
                plan["recovery_policy"] = None
                # Match persisted plan after controlled fixture change.
                value = json.loads(host.state_path(plan).read_text())
                value.update(plan_sha256=identity_hash(plan), mutation_started=True)
                host.atomic(host.state_path(plan), value)
                advanced = plan["baseline"]["postgresql"]["migration_ledger"] + [{"version": plan["migration"]["baseline_version"] + 1, "checksum": "a" * 96, "success": True}]
                plan["migration"]["candidate_version"] = advanced[-1]["version"]
                plan["migration"]["versions"] = [advanced[-1]["version"]]
                plan["migration"]["migrations"] = [{"up": {"version": advanced[-1]["version"], "checksum": "a" * 96}}]
                value["plan_sha256"] = identity_hash(plan)
                host.atomic(host.state_path(plan), value)
                current = host.BINARY.read_bytes()
                with patch.object(host, "stop_candidate"), patch.object(host, "run", return_value=b"0"), patch.object(host, "cleanup_business"), patch.object(host, "ledger", return_value=advanced), patch.object(host.manifests, "restore_deployment") as restore:
                    with self.assertRaisesRegex(host.HostError, "manual_migration_recovery_required"):
                        host.dispatch("recover", plan, None)
                    restore.assert_not_called()
                self.assertEqual(host.BINARY.read_bytes(), current)
                self.assertTrue(host.LOCK.exists())

    def test_accept_requires_completed_fixture_cleanup_and_process_verification(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                value = host.state(plan)
                value["completed"] = ["backup", "upload", "stop", "install", "candidate_start", "candidate_verify", "formal_start", "formal_verify", "business_verify"]
                host.atomic(host.state_path(plan), value)
                with patch.object(host.auth, "check_formal") as process, patch.object(host.manifests, "create_manifest") as create:
                    with self.assertRaisesRegex(host.HostError, "business_cleanup_not_complete"):
                        host.dispatch("accept", plan, None)
                    process.assert_not_called()
                    create.assert_not_called()

    def test_mutation_subprocess_inherits_operation_lock_and_order_cannot_be_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                with self.assertRaisesRegex(host.HostError, 'forward_step_out_of_order'):
                    host.dispatch('accept', plan, None)
                import subprocess
                with host.operation(plan), patch.object(host.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, b'')) as run:
                    host.run(['synthetic-command'])
                    self.assertEqual(len(run.call_args.kwargs['pass_fds']), 1)
                self.assertEqual(host.OPERATION_FDS, [])

    def test_forward_only_failure_after_migration_never_runs_down_or_restores_old_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                plan['recovery_policy'] = {'kind': 'forward_only'}
                added = {'version': 2, 'checksum': 'd' * 96, 'success': True}
                plan['migration'].update(candidate_version=2, versions=[2], migrations=[{'up': added}])
                self.acquire(plan)
                with patch.object(host, 'stop_candidate'), patch.object(host, 'cleanup_business'), \
                     patch.object(host, 'run', return_value=b'0') as command, \
                     patch.object(host, 'ledger', return_value=plan['baseline']['postgresql']['migration_ledger'] + [added]), \
                     patch.object(host.manifests, 'restore_deployment') as restore:
                    with self.assertRaisesRegex(host.HostError, 'forward_only_schema_changed'):
                        host.recover(plan, None)
                restore.assert_not_called()
                self.assertFalse(any('deploy-undo-migrations' in args.args[0] for args in command.call_args_list))
                self.assertTrue(host.LOCK.exists())

    def test_skip_verifies_readiness_and_https_without_creating_transaction_or_rewriting_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root), patch.object(host, 'FRONTEND_TRANSACTION', root / 'frontend-transaction'):
                plan = self.prepare(root)
                host.CROSS_DEPLOY_LOCK.touch()
                before = host.MANIFEST.read_bytes()
                with patch.object(host, 'baseline_matches'), patch.object(host.auth, 'check_formal'), \
                     patch.object(host, 'run', side_effect=[b'{"status":"ok"}', b'{"status":"ready"}', b'401']):
                    result = host.dispatch('verify_existing', plan, None)
                self.assertTrue(result['verified'])
                self.assertEqual(result['server_writes'], 0)
                self.assertEqual(host.MANIFEST.read_bytes(), before)
                self.assertFalse(host.LOCK.exists())
                self.assertFalse(host.TRANSACTIONS.exists())

    def test_deployed_artifact_metadata_requires_accepted_unchanged_archived_plan(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root), patch.object(host, 'FRONTEND_TRANSACTION', root / 'frontend-transaction'):
                plan = self.prepare(root)
                self.acquire(plan)
                value = host.state(plan)
                value['accepted'] = True
                host.atomic(host.state_path(plan), value)
                request = {'deployment_id': plan['deployment_id'], 'baseline': {
                    'deployment_manifest': {'source': plan['source'], 'artifact': {'sha256': plan['artifact_sha256'], 'path': host.manifests.EXPECTED_ARTIFACT_PATH},
                                            'ci': {'run_id': plan['ci']['run_id'], 'artifact_id': plan['ci']['artifact_id']}},
                    'service': {'file_sha256': plan['artifact_sha256']}}}
                host.LOCK.rename(host.transaction(plan) / 'released-lock')
                with patch.object(host, 'baseline_matches'), patch.object(host.auth, 'check_formal'):
                    result = host.dispatch('baseline_artifact_manifest', request, None)
                    self.assertEqual(result['manifest'], plan['artifact_manifest'])
                    archived = host.transaction(plan) / 'plan.json'
                    changed = json.loads(archived.read_text())
                    changed['artifact_manifest']['artifact']['sha256'] = '0' * 64
                    host.atomic(archived, changed)
                    with self.assertRaisesRegex(host.HostError, 'remote_state_mismatch'):
                        host.dispatch('baseline_artifact_manifest', request, None)

    def test_failed_retry_archive_does_not_hide_accepted_artifact_in_either_order(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root), patch.object(host, 'FRONTEND_TRANSACTION', root / 'frontend-transaction'):
                failed = self.prepare(root)
                self.acquire(failed)
                host.LOCK.rename(host.transaction(failed) / 'released-lock')
                request = {'deployment_id': failed['deployment_id'], 'baseline': {
                    'deployment_manifest': {'source': failed['source'], 'artifact': {'sha256': failed['artifact_sha256'], 'path': host.manifests.EXPECTED_ARTIFACT_PATH},
                                            'ci': {'run_id': failed['ci']['run_id'], 'artifact_id': failed['ci']['artifact_id']}},
                    'service': {'file_sha256': failed['artifact_sha256']}}}
                with patch.object(host, 'baseline_matches'), patch.object(host.auth, 'check_formal'):
                    with self.assertRaisesRegex(host.HostError, 'deployed_artifact_manifest_missing'):
                        host.dispatch('baseline_artifact_manifest', request, None)
                accepted = copy.deepcopy(failed)
                accepted['deployment_id'] = str(uuid.uuid4())
                self.acquire(accepted)
                value = host.state(accepted)
                value['accepted'] = True
                host.atomic(host.state_path(accepted), value)
                host.LOCK.rename(host.transaction(accepted) / 'released-lock')
                paths = [host.transaction(item) / 'plan.json' for item in (failed, accepted)]
                for order in (paths, list(reversed(paths))):
                    with self.subTest(order=order), patch.object(Path, 'glob', return_value=iter(order)), \
                         patch.object(host, 'baseline_matches'), patch.object(host.auth, 'check_formal'):
                        result = host.dispatch('baseline_artifact_manifest', request, None)
                        self.assertEqual(result['manifest'], accepted['artifact_manifest'])

    def test_recovery_acceptance_checks_full_manifest_and_owned_smoke_receipts(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                value = host.state(plan)
                value['completed'] = ['backup','upload','stop','install','candidate_start','candidate_verify','formal_start','formal_verify','business_verify']
                value['business'] = {'cleanup_complete': True}
                value['auth_fixtures'] = {mode: {'cleanup_complete': True} for mode in ('candidate','formal')}
                evidence = {key: plan['ci'][key] for key in ('run_attempt','artifact_id','verification_attempt','verification_receipt_sha256')}
                evidence['artifact_sha256'] = plan['artifact_sha256']
                host.BINARY.write_bytes(Path(plan['artifact_path']).read_bytes())
                manifest = host.manifests.create_manifest(component='api', repository='LonelyFellas/tsz-rust',
                    git_sha=plan['source']['git_sha'],git_tree=plan['source']['git_tree'],ci_run_id=plan['ci']['run_id'],
                    ci_run_url=plan['ci']['run_url'],artifact=host.BINARY,artifact_path=str(host.manifests.EXPECTED_ARTIFACT_PATH),
                    output=host.MANIFEST,release_evidence=evidence)
                with patch.object(host, 'ledger', return_value=plan['baseline']['postgresql']['migration_ledger']):
                    self.assertTrue(host.accepted_identity(plan,manifest,value))
                    steps = value['completed']
                    for invalid in (steps[:-1], [steps[1], steps[0], *steps[2:]]):
                        with self.subTest(completed=invalid):
                            self.assertFalse(host.accepted_identity(plan, manifest, dict(value, completed=invalid)))
                    manifest['ci']['verification_receipt_sha256'] = '0'*64
                    self.assertFalse(host.accepted_identity(plan,manifest,value))
                    value['pending'] = 'accept'
                    host.atomic(host.state_path(plan), value)
                    with patch.object(host, 'formal_identity'):
                        self.assertEqual(host.dispatch('finish_unlock', plan, None), {'unlocked': True})
                    final = host.state(plan)
                    self.assertTrue(final['accepted'])
                    self.assertIsNone(final['pending'])
                    self.assertEqual(final['completed'], [*steps, 'accept'])
                    self.assertFalse(host.LOCK.exists())

    def test_running_and_file_configuration_must_match_before_mutation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                self.prepare(root)
                cfg = host.configuration()
                running = '\0'.join(key + '=' + value for key, value in cfg.items()).encode()
                with patch.object(host, 'check_service_configuration', return_value=cfg), patch.object(host, 'run', return_value=b'42'), patch.object(Path, 'read_bytes', return_value=running):
                    self.assertEqual(host.check_running_configuration(), host.configuration_identity(cfg))
                for key, value in [('DATABASE_URL', 'postgresql://other/baseline'), ('REDIS_URL', 'redis://other/0'), ('LOGIN_REWARD_ENABLED', 'true')]:
                    changed = {**cfg, key: value}
                    running = '\0'.join(name + '=' + item for name, item in changed.items()).encode()
                    with self.subTest(key=key), patch.object(host, 'check_service_configuration', return_value=cfg), patch.object(host, 'run', return_value=b'42'), patch.object(Path, 'read_bytes', return_value=running):
                        with self.assertRaisesRegex(host.HostError, 'running_configuration_mismatch'):
                            host.check_running_configuration()

    def test_candidate_configuration_drift_is_rejected_before_starting_process(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                (host.ROOT / '.env').write_text('DATABASE_URL=postgresql://other/database\nREDIS_URL=redis://synthetic/0\n')
                with patch.object(host, 'run', return_value=b'0'), patch.object(host.socket, 'socket'), patch.object(host.subprocess, 'Popen') as start:
                    with self.assertRaisesRegex(host.HostError, 'deployment_configuration_changed'):
                        host.start_candidate(plan)
                    start.assert_not_called()
                with self.assertRaisesRegex(host.HostError, 'deployment_configuration_changed'):
                    host.process_environment(plan)

    def test_controlled_stop_waits_for_inflight_worker_before_using_binary_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                host.write_incoming(plan, io.BytesIO(Path(plan["artifact_path"]).read_bytes()))
                commands = []

                def run(command, *, timeout=30):
                    commands.append(command)
                    if command[:2] == ["systemctl", "stop"]:
                        self.assertGreater(timeout, 120)
                        self.assertTrue(host.state(plan)["mutation_started"])
                        return b""
                    if command[:2] == ["systemctl", "show"]:
                        return b"0"
                    self.assertEqual(command, ["systemctl", "daemon-reload"])
                    return b""

                with patch.object(host, "baseline_matches"), patch.object(host, "run", side_effect=run):
                    host.action("stop", plan, None, None)
                self.assertEqual(commands[1], ["systemctl", "stop", host.slots.LEGACY.unit])
                self.assertEqual(commands[2], ["systemctl", "show", host.slots.LEGACY.unit, "-p", "MainPID", "--value"])
                config = root / "systemd/tsz-rust.service.d/90-deployment-drain.conf"
                self.assertEqual(config.read_text(), "[Service]\nTimeoutStopSec=infinity\n")

    def test_formal_start_checks_configuration_source_and_drift_before_systemctl_start(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                settings = f'EnvironmentFiles={host.ROOT}/.env (ignore_errors=no)\nEnvironment=\nWorkingDirectory={host.ROOT}\n'.encode()
                with patch.object(host, 'run', side_effect=[settings, b'']) as command:
                    host.start_formal(plan)
                    self.assertEqual(command.call_args.args[0], ['systemctl', 'start', 'tsz-rust.service'])
                for changed, stage in [(settings.replace(str(host.ROOT / '.env').encode(), b'/other/.env'), 'unsupported_service_configuration'),
                                       (settings.replace(b'Environment=\n', b'Environment=DATABASE_URL=postgresql://other/database\n'), 'service_configuration_override')]:
                    with self.subTest(stage=stage), patch.object(host, 'run', return_value=changed) as command:
                        with self.assertRaisesRegex(host.HostError, stage):
                            host.start_formal(plan)
                        self.assertEqual(command.call_count, 1)
                (host.ROOT / '.env').write_text('DATABASE_URL=postgresql://other/database\nREDIS_URL=redis://synthetic/0\n')
                with patch.object(host, 'run', return_value=settings) as command:
                    with self.assertRaisesRegex(host.HostError, 'deployment_configuration_changed'):
                        host.start_formal(plan)
                    self.assertEqual(command.call_count, 1)

    def test_backup_files_and_directory_are_synced_before_completion(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                plan = self.prepare(root)
                self.acquire(plan)
                seen = []
                real_fsync = host.os.fsync
                def sync(descriptor):
                    seen.append(host.os.fstat(descriptor).st_ino)
                    real_fsync(descriptor)
                with patch.object(host.os, 'fsync', side_effect=sync):
                    host.dispatch('backup', plan, None)
                folder = host.transaction(plan) / 'backup'
                for path in (folder / 'tsz-rust', folder / 'api.json', folder, folder.parent):
                    self.assertIn(path.stat().st_ino, seen)
                self.assertTrue(host.state(plan)['backup_ready'])

    def test_configuration_is_parsed_never_executed_and_unknown_expansion_blocks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.environment(root):
                host.ROOT.mkdir()
                (host.ROOT / ".env").write_text("COOKIE_SECURE=true\nDATABASE_URL='synthetic value'\n")
                self.assertEqual(host.configuration()["DATABASE_URL"], "synthetic value")
                (host.ROOT / ".env").write_text("COOKIE_SECURE=true\nJWT_SECRET=$(touch should-not-exist)\n")
                with self.assertRaises(host.HostError):host.configuration()
                self.assertFalse((root / "should-not-exist").exists())


if __name__ == "__main__":
    unittest.main()
