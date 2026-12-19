import copy
import hashlib
import json
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).parent))

from deploy_test import DeploymentError
import deployment_transport as transport
from test_deploy_test import plan_fixture


class GateTests(unittest.TestCase):
    def test_only_known_parallel_deployment_errors_are_reported_as_waitable(self):
        for stage, expected in [('deployment_in_progress', 'deployment_in_progress'), ('other', 'transport_failed')]:
            response = transport.subprocess.CompletedProcess([], 1, json.dumps({'status': 'failed', 'stage': stage}), 'private detail')
            with self.subTest(stage=stage), patch.object(transport.subprocess, 'run', return_value=response), \
                 self.assertRaisesRegex(DeploymentError, expected):
                transport.command(['metadata'], failure_stages=('deployment_in_progress',))

    def fixture(self, root):
        plan, _, _ = plan_fixture(root)
        sha = plan['source']['git_sha']
        metadata = json.loads(Path(plan['artifact_metadata_path']).read_text())
        runs = {'workflow_runs': [{'workflow_id': 8, 'name': 'CI', 'id': plan['ci']['run_id'],
                 'run_attempt': 2, 'status': 'completed', 'conclusion': 'success',
                 'head_sha': sha, 'head_branch': 'main', 'event': 'push', 'created_at': '2026-10-25T00:00:00Z',
                 'repository': {'full_name': transport.REPOSITORY}, 'head_repository': {'full_name': transport.REPOSITORY}}]}
        artifacts = {'artifacts': [{'id': 102, 'name': 'release-smoke-' + sha + '-attempt-2', 'expired': False}]}
        def api(path):
            if path == 'branches/main':return {'commit': {'sha': sha}}
            if path == 'actions/workflows':return {'workflows': [{'id': 8, 'path': '.github/workflows/ci.yml', 'name': 'CI'}]}
            if path.startswith('actions/runs?'):return copy.deepcopy(runs)
            if path == 'actions/artifacts/101':return copy.deepcopy(metadata)
            if path.endswith('/artifacts?per_page=100'):return copy.deepcopy(artifacts)
            raise AssertionError('unexpected API: ' + path)
        def command(args, **kwargs):
            if args[0] == 'git':
                tail = args[3:]
                if tail == ['branch', '--show-current']:return 'main\n'
                if tail == ['rev-parse', 'HEAD']:return sha + '\n'
                if tail == ['rev-parse', 'HEAD^{tree}']:return plan['source']['git_tree'] + '\n'
                if tail == ['status', '--porcelain']:return ''
                if tail[:1] == ['ls-tree']:return 'migrations/1_base.up.sql\nmigrations/1_base.down.sql\n'
            if args[:3] == ['gh', 'run', 'download']:
                destination = Path(args[args.index('--dir')+1])
                (destination/'release-smoke-receipt.json').write_bytes(Path(plan['verification_receipt_path']).read_bytes())
                return ''
            raise AssertionError('unexpected command: ' + str(args))
        return plan, api, command, runs, metadata, artifacts

    def test_ci_gate_revalidates_exact_run_artifact_receipt_and_migrations(self):
        with tempfile.TemporaryDirectory() as directory:
            plan, api, command, _, _, _ = self.fixture(Path(directory))
            import migration_compatibility
            with patch.object(transport.GithubGate, 'api', side_effect=api), patch.object(transport, 'command', side_effect=command), patch.object(transport.subprocess, 'check_output', return_value=b'migration'), patch.object(transport, 'migration_interval', return_value=plan['migration']):
                transport.GithubGate().check(plan)

    def test_wrong_event_failed_or_rerun_ci_never_reaches_server(self):
        for changed in ({'conclusion': 'failure'}, {'event':'pull_request'}, {'run_attempt':3}, {'head_branch':'feature'}):
            with self.subTest(changed=changed), tempfile.TemporaryDirectory() as directory:
                plan, api, command, runs, _, _ = self.fixture(Path(directory))
                runs['workflow_runs'][0].update(changed)
                with patch.object(transport.GithubGate, 'api', side_effect=api), patch.object(transport, 'command', side_effect=command), self.assertRaisesRegex(DeploymentError,'exact_ci_changed'):
                    transport.GithubGate().check(plan)

    def test_expired_artifact_or_missing_latest_receipt_is_rejected(self):
        for field in ('expired','receipt'):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as directory:
                plan, api, command, _, metadata, artifacts = self.fixture(Path(directory))
                if field=='expired':metadata['expired']=True
                else:artifacts['artifacts']=[]
                with patch.object(transport.GithubGate,'api',side_effect=api), patch.object(transport,'command',side_effect=command), self.assertRaises(Exception):
                    transport.GithubGate().check(plan)

    def test_transport_keeps_payload_out_of_argv_and_satisfies_module_imports(self):
        with patch.object(transport, 'command', return_value='{"ok":true,"result":{"ready":true}}') as command:
            self.assertEqual(transport.SshHost().request('preflight', {'source':'synthetic'}), {'ready':True})
        argv = command.call_args.args[0]
        self.assertEqual(argv[-2], 'tshb-test')
        self.assertNotIn('synthetic',' '.join(argv))
        payload=json.loads(command.call_args.kwargs['data'])
        self.assertEqual(set(payload['modules']),set(transport.MODULES))
        bootstrap=shlex.split(argv[-1])[-1]
        compile(bootstrap,'bootstrap','exec')
        self.assertNotIn('source /opt',bootstrap)

    def test_cutover_uses_one_non_pty_ssh_request_with_host_deadline(self):
        with patch.object(transport, 'command', return_value='{"ok":true,"result":{"pending":null}}') as command:
            self.assertEqual(transport.SshHost().cutover({'source': 'synthetic'}, seconds=123), {'pending': None})
        command.assert_called_once()
        argv = command.call_args.args[0]
        self.assertEqual(argv[:2], ['ssh', '-T'])
        self.assertEqual(shlex.split(argv[-1])[:5], [
            '/usr/bin/timeout', '--preserve-status', '--signal=TERM', '--kill-after=5s', '123s'
        ])
        self.assertEqual(command.call_args.kwargs['timeout'], 153)
        self.assertEqual(json.loads(command.call_args.kwargs['data'])['action'], 'cutover')
        for seconds in (0, transport.FORWARD_TIMEOUT_SECONDS + 1, '123s'):
            with self.subTest(seconds=seconds), self.assertRaisesRegex(DeploymentError, 'invalid_cutover_budget'):
                transport.SshHost().cutover({}, seconds=seconds)

    def test_recovery_waits_for_remote_deadline_independently_of_ssh(self):
        with patch.object(transport, 'command', return_value='{"ok":true,"result":{"recovered":true}}') as command:
            transport.SshHost().recover({'source': 'synthetic'})
        argv = command.call_args.args[0]
        budget = transport.FORWARD_TIMEOUT_SECONDS
        self.assertEqual(shlex.split(argv[-1])[:5], [
            '/usr/bin/timeout', '--preserve-status', '--signal=TERM', '--kill-after=5s', f'{budget}s'
        ])
        self.assertEqual(command.call_args.kwargs['timeout'], budget + transport.CUTOVER_RESPONSE_GRACE_SECONDS)

    def test_upload_retries_remote_operation_busy(self):
        host = transport.SshHost()
        host._upload_once = Mock(
            side_effect=[DeploymentError("remote_operation_busy"), None]
        )
        with (
            patch.object(transport.time, "monotonic", side_effect=[0, 1, 2, 3]),
            patch.object(transport.time, "sleep") as sleep,
        ):
            host._upload({"artifact_path": "/tmp/unused"})
        self.assertEqual(host._upload_once.call_count, 2)
        sleep.assert_called_once_with(10)

    def test_github_pull_sends_only_download_metadata_over_ssh_stdin(self):
        url = "https://productionresultssa9.blob.core.windows.net/example?sig=fixture"
        plan = {"artifact_path": "/not-read-by-ssh"}
        issue_url = Mock(return_value={"url": url})
        host = transport.SshHost(artifact_pull=issue_url)
        with patch.object(transport, "command", return_value='{"ok":true,"result":{"done":"upload"}}') as command:
            host.action("upload", plan)
        issue_url.assert_called_once_with(plan)
        argv = command.call_args.args[0]
        self.assertNotIn(url, " ".join(argv))
        self.assertIn("--preserve-status", argv[-1])
        self.assertIn(f"{transport.REMOTE_PULL_TIMEOUT_SECONDS}s python3", argv[-1])
        payload = json.loads(command.call_args.kwargs["data"])
        self.assertEqual(payload["action"], "pull_artifact")
        self.assertEqual(payload["download"], {"url": url})
        self.assertEqual(payload["plan"], plan)

    def test_pull_carries_only_the_owner_confirmed_aborted_by_this_runner(self):
        host = transport.SshHost(artifact_pull=lambda plan: {"url": "https://example.invalid"})
        replies = ['{"ok":true,"result":{"aborted":true,"owner":"old"}}', '{"ok":true}']
        with patch.object(transport, "command", side_effect=replies) as command:
            host.abort_stale()
            host.action("upload", {})
        self.assertEqual(json.loads(command.call_args.kwargs["data"])["download"]["aborted_owner"], "old")

    def test_pull_timeout_reply_reaches_the_controller_as_retryable_failure(self):
        host = transport.SshHost(artifact_pull=Mock(return_value={"url": "https://example.invalid"}))
        response = subprocess.CompletedProcess([], 0, '{"ok":false,"stage":"artifact_pull_failed"}', "")
        with patch.object(transport.subprocess, "run", return_value=response):
            with self.assertRaisesRegex(DeploymentError, "^artifact_pull_failed$"):
                host.action("upload", {})

    def test_upload_does_not_repeat_a_timed_out_attempt_inside_the_controller(self):
        host = transport.SshHost()
        host._upload_once = Mock(side_effect=DeploymentError("artifact_upload_failed"))
        with self.assertRaisesRegex(DeploymentError, "artifact_upload_failed"):
            host._upload({"artifact_path": "/tmp/unused"})
        self.assertEqual(host._upload_once.call_count, 1)

    def test_upload_bounds_remote_receiver_and_allows_it_to_release_the_lock(self):
        for public_fallback, seconds in [(False, 30 * 60), (True, 60 * 60)]:
            with self.subTest(public_fallback=public_fallback), tempfile.TemporaryDirectory() as directory:
                process = Mock(returncode=0)
                process.communicate.return_value = (b'{"ok": true}', b"")
                host = transport.SshHost(public_ssh_fallback=public_fallback)
                artifact = Path(directory) / "artifact"
                artifact.write_bytes(b"artifact")
                with patch.object(transport.subprocess, "Popen", return_value=process) as popen:
                    host._upload_once({"artifact_path": str(artifact)})
                remote_command = popen.call_args.args[0][-1]
                self.assertIn("/usr/bin/timeout", remote_command)
                self.assertIn("--kill-after=5s", remote_command)
                self.assertIn(f"{seconds}s python3", remote_command)
                payload = process.communicate.call_args.kwargs["input"]
                self.assertIn(b'"compression": "gzip"', payload.splitlines()[0])
                self.assertEqual(process.communicate.call_args.kwargs["timeout"],
                                 seconds + transport.LOCAL_UPLOAD_GRACE_SECONDS)


if __name__ == '__main__':
    unittest.main()
