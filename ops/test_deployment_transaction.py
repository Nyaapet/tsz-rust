"""Connect the controller to real host state/files/locks with only service IO replaced."""

import contextlib
from concurrent.futures import ThreadPoolExecutor
import fcntl
import io
import json
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).parent))

from deploy_test import Controller, DeploymentError
import deployment_host as host
from test_deploy_test import plan_fixture
from test_release_artifact_smoke import INFO, LEDGER


class LocalHostAdapter:
    def __init__(self, fail=None, crash_after=None):
        self.fail = fail
        self.crash_after = crash_after
        self.calls = []

    def call(self, action, plan):
        try:
            return host.dispatch(action, plan, None)
        except host.HostError as error:
            raise DeploymentError(str(error)) from error

    def preflight(self, plan):self.call('preflight', plan)
    def acquire(self, plan):self.call('acquire', plan)
    def observe(self, plan):return self.call('observe', plan)
    def finish_unlock(self, plan):self.call('finish_unlock', plan)
    def abort_unmutated(self, plan):self.call('abort', plan)
    def recover(self, plan):self.call('recover', plan)

    def cutover(self, plan, *, seconds):
        return self.action('cutover', plan)

    def action(self, action, plan):
        self.calls.append(action)
        result = None
        if action == self.fail:
            raise DeploymentError(action + '_transport_failed')
        if action == 'upload':
            with contextlib.redirect_stdout(io.StringIO()):
                host.receive(plan, io.BytesIO(Path(plan['artifact_path']).read_bytes()))
        else:
            result = self.call(action, plan)
        if action == self.crash_after:
            raise SystemExit('runner_disconnected')
        return result


class DeploymentTransactionTests(unittest.TestCase):
    @contextlib.contextmanager
    def transaction(self, root, *, fail=None, crash_after=None, overlap=False):
        plan, _, gate = plan_fixture(root)
        if overlap:
            plan["overlap_from"] = plan["baseline"]["deployment_manifest"]["source"]["git_sha"]
        service = {'running': True}
        server = root/'server'
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.multiple(host, ROOT=server, LOCK=server/'deploy.lock', CROSS_DEPLOY_LOCK=server/'cross.lock',
                BINARY=server/'target/release/tsz-rust', MANIFEST=server/'api.json',
                TRANSACTIONS=server/'transactions'))
            stack.enter_context(patch.object(host.slots, 'SYSTEMD', server/'systemd'))
            host.BINARY.parent.mkdir(parents=True)
            host.BINARY.write_bytes(b'previous-binary')
            (host.ROOT / '.env').write_text('DATABASE_URL=postgresql://synthetic/baseline\nREDIS_URL=redis://synthetic/0\n')
            stack.enter_context(patch.object(host, 'check_running_configuration', return_value=host.configuration_identity(host.configuration())))
            host.MANIFEST.write_text(json.dumps(plan['baseline']['deployment_manifest']))
            def baseline(candidate):
                host.require(host.sha(host.BINARY)==candidate['baseline']['service']['file_sha256'], 'baseline_binary_changed')
                host.require(json.loads(host.MANIFEST.read_text())==candidate['baseline']['deployment_manifest'], 'baseline_manifest_changed')
                host.require(service['running'], 'baseline_service_stopped')
            def preflight(candidate):
                host.require(not host.LOCK.exists(), 'remote_deployment_busy')
                baseline(candidate)
            def run(args, **kwargs):
                if args == ['systemctl', 'daemon-reload']:
                    return b''
                if args[:2]==['systemctl','stop']:
                    service['running']=False
                    return b''
                if args[:2]==['systemctl','start']:
                    service['running']=True
                    return b''
                if args[:2]==['systemctl','show']:
                    if 'EnvironmentFiles' in args:
                        return f'EnvironmentFiles={host.ROOT}/.env (ignore_errors=no)\nEnvironment=\nWorkingDirectory={host.ROOT}\n'.encode()
                    return b'42' if service['running'] else b'0'
                if args[-1:] == ['deploy-info']:
                    return json.dumps(INFO).encode()
                raise AssertionError('Unexpected service command: '+str(args))
            def candidate_start(candidate):
                host.require(not service['running'], 'formal_service_not_stopped')
                host.require(host.sha(host.BINARY)==candidate['artifact_sha256'], 'candidate_digest_mismatch')
                value=host.state(candidate)
                value['candidate_pid']=99
                host.atomic(host.state_path(candidate),value)
            def candidate_stop(candidate):
                value=host.state(candidate)
                value['candidate_pid']=None
                host.atomic(host.state_path(candidate),value)
            def auth_smoke(candidate, mode, credentials=None):
                value=host.state(candidate)
                value.setdefault('auth_fixtures',{})[mode]={'cleanup_complete':True}
                host.atomic(host.state_path(candidate),value)
            def business_smoke(candidate):
                value=host.state(candidate)
                value['business']={'cleanup_complete':True}
                host.atomic(host.state_path(candidate),value)
            def formal(expected):
                host.require(service['running'] and host.sha(host.BINARY)==expected,'formal_identity_mismatch')
                return 42
            for name, replacement in [('baseline_matches',baseline),('preflight',preflight),
                                      ('run',run),('start_candidate',candidate_start),
                                      ('stop_candidate',candidate_stop),('auth_smoke',auth_smoke),
                                      ('business_smoke',business_smoke)]:
                stack.enter_context(patch.object(host,name,side_effect=replacement))
            stack.enter_context(patch.object(host.auth,'check_formal',side_effect=formal))
            response = Mock(status=200)
            response.read.return_value = b'{"status":"ready"}'
            client = Mock()
            client.getresponse.return_value = response
            stack.enter_context(patch.object(host.http.client, 'HTTPConnection', return_value=client))
            stack.enter_context(patch.object(host,'ledger',return_value=LEDGER))
            adapter=LocalHostAdapter(fail=fail,crash_after=crash_after)
            yield plan, Controller(root/'state',gate,adapter), adapter, service

    def test_overlap_resume_uses_same_journal_after_route_switch_reply_is_lost(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory), overlap=True) as (
            plan, controller, adapter, _
        ):
            switched = []

            def action(name, candidate, credentials):
                if name == "slot_prepare":
                    value = host.state(candidate)
                    value["mutation_started"] = True
                    host.atomic(host.state_path(candidate), value)
                if name == "route_switch" and not switched:
                    switched.append(candidate["deployment_id"])
                    raise SystemExit("simulated transport loss after nginx loaded the new route")

            with patch.object(host, "overlap_action", side_effect=action), \
                    patch.object(host, "observe_unlocked_acceptance", return_value=True), \
                    patch.object(host.slots, "route", return_value={"web": 18384, "admin": 18384}), \
                    patch.object(host.slots, "configured_slot", return_value=host.slots.SECONDARY), \
                    patch.object(host.slots, "pid", return_value=42):
                with self.assertRaises(SystemExit):
                    controller.apply(plan)
                before = host.state(plan)
                self.assertEqual(before["pending"], "route_switch")
                self.assertEqual(before["completed"], ["backup", "upload", "slot_prepare", "slot_candidate_verify"])
                result = controller.resume(plan["deployment_id"])
            self.assertEqual(result["status"], "accepted")
            self.assertEqual(result["deployment_id"], switched[0])
            after = host.state(plan)
            self.assertEqual(after["completed"], [*host.BEFORE_CUTOVER, *host.OVERLAP_STEPS])
            self.assertEqual([item["status"] for item in after["cutover"]["timings"] if item["phase"] == "route_switch"],
                             ["interrupted", "passed"])
            self.assertEqual(adapter.calls.count("cutover"), 2)
            self.assertFalse(host.LOCK.exists())

    def test_candidate_config_blocks_before_mutation_and_releases_both_locks(self):
        for overlap in (False, True):
            for provider, stage in (("opencode_go_decision", "candidate_config_translation_review_invalid"),
                                    ("bad_output", "candidate_config_check_failed"),
                                    ("silent", "candidate_config_check_failed")):
                with self.subTest(overlap=overlap, provider=provider), tempfile.TemporaryDirectory() as directory, \
                        self.transaction(Path(directory), overlap=overlap) as (plan, controller, _, service):
                    original = host.MANIFEST.read_bytes()
                    with (host.ROOT / ".env").open("a") as env:
                        env.write(f"LEARNING_TRANSLATION_REVIEW_PROVIDER={provider}\nDEEPSEEK_API_KEY=private-fixture\n")
                    with patch.object(host, "stop_controlled_slot") as stop, \
                            patch.object(host.slots, "route", return_value={"web": 8383, "admin": 8383}), \
                            patch.object(host.slots, "configured_slot", return_value=host.slots.LEGACY), \
                            patch.object(host.slots, "pid", return_value=42), \
                            patch.object(host.slots, "ensure_owner", side_effect=host.HostError("too_late")) as prepare:
                        result = controller.apply(plan)
                    self.assertEqual(result["failed_stage"], stage)
                    self.assertEqual(result["status"], "blocked")
                    self.assertFalse(result["mutation_started"])
                    self.assertFalse(host.state(plan)["mutation_started"])
                    self.assertNotIn("private-fixture", json.dumps(result))
                    self.assertEqual(host.state(plan)["completed"], ["backup", "upload"])
                    self.assertTrue(service["running"])
                    stop.assert_not_called()
                    prepare.assert_not_called()
                    self.assertFalse(host.LOCK.exists())
                    self.assertFalse((controller.directory / "active").exists())
                    self.assertEqual(host.BINARY.read_bytes(), b"previous-binary")
                    self.assertEqual(host.MANIFEST.read_bytes(), original)

    def test_controller_and_host_complete_actual_file_transaction(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory)) as (plan,controller,adapter,service):
            result=controller.apply(plan)
            self.assertEqual(result['status'],'accepted')
            self.assertEqual(host.sha(host.BINARY),plan['artifact_sha256'])
            manifest=host.manifests.verify_manifest(host.MANIFEST,host.BINARY)
            self.assertEqual(manifest['schema_version'],2)
            self.assertEqual(manifest['ci']['artifact_id'],plan['ci']['artifact_id'])
            self.assertTrue(service['running'])
            self.assertFalse(host.LOCK.exists())
            self.assertTrue((host.transaction(plan)/'released-lock/owner').is_file())
            self.assertFalse((controller.directory/'active').exists())
            self.assertEqual(adapter.calls, ['backup', 'upload', 'cutover', *host.AFTER_CUTOVER])
            journal = result['remote_progress']['cutover']
            self.assertEqual(journal, host.state(plan)['cutover'])
            self.assertEqual([row['phase'] for row in journal['timings']], list(host.CUTOVER_STEPS))
            for row in journal['timings']:
                self.assertEqual(row['status'], 'passed')
                self.assertEqual(row['elapsed_seconds'],
                                 (row['finished']['monotonic_ns'] - row['started']['monotonic_ns']) / 1e9)
            self.assertLessEqual(journal['milestones']['formal_stopped']['monotonic_ns'],
                                 journal['milestones']['formal_listening']['monotonic_ns'])
            self.assertLessEqual(journal['milestones']['formal_listening']['monotonic_ns'],
                                 journal['milestones']['formal_ready']['monotonic_ns'])

    def test_frontend_lock_blocks_backend_before_remote_transaction_and_releases_local_state(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory)) as (plan,controller,adapter,service):
            with host.CROSS_DEPLOY_LOCK.open('a') as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                result = controller.apply(plan)
            self.assertEqual(result['status'], 'blocked')
            self.assertEqual(result['failed_stage'], 'frontend_deployment_busy')
            self.assertFalse(host.LOCK.exists())
            self.assertFalse(host.transaction(plan).exists())
            self.assertFalse((controller.directory/'active').exists())
            self.assertEqual(host.BINARY.read_bytes(), b'previous-binary')

    def test_formal_verification_failure_restores_exact_v1_backup_and_unlocks(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory),fail='formal_verify') as (plan,controller,adapter,service):
            result=controller.apply(plan)
            self.assertEqual(result['status'],'recovered')
            self.assertEqual(host.BINARY.read_bytes(),b'previous-binary')
            self.assertEqual(json.loads(host.MANIFEST.read_text()),plan['baseline']['deployment_manifest'])
            self.assertTrue(service['running'])
            self.assertFalse(host.LOCK.exists())
            self.assertFalse((controller.directory/'active').exists())

    def test_slow_round_trip_stays_outside_the_host_downtime_window(self):
        for round_trip in (0, 0.2):
            with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory)) as (plan, controller, adapter, _):
                original = adapter.cutover
                host_window = {}

                def delayed(candidate, *, seconds):
                    time.sleep(round_trip / 2)
                    host_window['start'] = time.monotonic_ns()
                    result = original(candidate, seconds=seconds)
                    host_window['end'] = time.monotonic_ns()
                    time.sleep(round_trip / 2)
                    return result

                with patch.object(adapter, 'cutover', side_effect=delayed):
                    result = controller.apply(plan)
                self.assertEqual(result['status'], 'accepted')
                self.assertEqual(adapter.calls, ['backup', 'upload', 'cutover', *host.AFTER_CUTOVER])
                marks = result['remote_progress']['cutover']['milestones']
                runner = next(row['elapsed_seconds'] for row in result['timings'] if row['phase'] == 'cutover')
                stopped_at = marks['formal_stopped']['monotonic_ns']
                listening_at = marks['formal_listening']['monotonic_ns']
                ready_at = marks['formal_ready']['monotonic_ns']
                print(json.dumps({'round_trip_seconds': round_trip, 'runner_cutover_seconds': runner,
                                  'host_stop_to_listen_seconds': round((listening_at - stopped_at) / 1e9, 6),
                                  'host_stop_to_ready_seconds': round((ready_at - stopped_at) / 1e9, 6)}))
                # The local adapter and host share a monotonic clock. Use this run's
                # host interval so variations in actual filesystem work cancel out.
                self.assertLessEqual(host_window['start'], stopped_at)
                self.assertLessEqual(stopped_at, listening_at)
                self.assertLessEqual(listening_at, ready_at)
                self.assertLessEqual(ready_at, host_window['end'])
                host_seconds = (host_window['end'] - host_window['start']) / 1e9
                # The runner receipt rounds elapsed time to milliseconds.
                self.assertGreaterEqual(runner + 0.001, host_seconds + round_trip)

    def test_disconnect_during_cutover_keeps_owner_lock_until_host_finishes(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory)) as (plan, controller, adapter, service):
            stopped, release = threading.Event(), threading.Event()
            start_candidate = host.start_candidate.side_effect
            completed_at_pause = ['backup', 'upload', 'stop', 'install']

            def pause(candidate):
                stopped.set()
                if not release.wait(timeout=5):
                    raise host.HostError('isolated_pause_timeout')
                start_candidate(candidate)

            with patch.object(host.start_candidate, 'side_effect', pause), ThreadPoolExecutor(max_workers=1) as pool:
                futures = []

                def disconnect(candidate, *, seconds):
                    futures.append(pool.submit(adapter.action, 'cutover', candidate))
                    self.assertTrue(stopped.wait(timeout=5))
                    raise DeploymentError('transport_failed')

                try:
                    with patch.object(adapter, 'cutover', side_effect=disconnect):
                        result = controller.apply(plan)
                    self.assertEqual(result['status'], 'manual_required')
                    self.assertEqual(result['recovery_error'], 'remote_operation_busy')
                    self.assertFalse(service['running'])
                    observed = host.inspect_deployment()
                    self.assertEqual(observed['owner'], plan['deployment_id'])
                    self.assertTrue(observed['operation_busy'])
                    self.assertEqual(observed['completed'], completed_at_pause)
                    self.assertEqual(observed['pending'], 'candidate_start')
                    self.assertEqual(observed['cutover']['timings'][-1]['status'], 'running')
                    for action in ('cutover', 'recover'):
                        with self.assertRaisesRegex(host.HostError, 'remote_operation_busy'):
                            host.dispatch(action, plan, None)
                finally:
                    release.set()
                self.assertEqual(futures[0].result(timeout=5)['completed'], ['backup', 'upload', *host.CUTOVER_STEPS])
            self.assertTrue(service['running'])
            self.assertEqual(host.sha(host.BINARY), plan['artifact_sha256'])
            self.assertFalse(host.MANIFEST.exists())
            self.assert_recovers_without_replay(plan, controller, adapter, service)

    def test_lost_cutover_response_recognizes_completed_steps_and_restores_baseline(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory), crash_after='cutover') as (plan, controller, adapter, service):
            with self.assertRaisesRegex(SystemExit, 'runner_disconnected'):
                controller.apply(plan)
            self.assertEqual(controller.status(plan['deployment_id'])['pending'], 'cutover')
            observed = adapter.observe(plan)
            self.assertEqual(observed['completed'], ['backup', 'upload', *host.CUTOVER_STEPS])
            self.assertIn('formal_ready', observed['cutover']['milestones'])
            self.assertFalse(observed['accepted'])
            self.assertEqual(host.sha(host.BINARY), plan['artifact_sha256'])
            self.assertTrue(service['running'])
            self.assert_recovers_without_replay(plan, controller, adapter, service)

    def assert_recovers_without_replay(self, plan, controller, adapter, service):
        calls = list(adapter.calls)
        result = controller.resume(plan['deployment_id'])
        self.assertEqual(result['status'], 'recovered')
        self.assertEqual(result['remote_progress']['completed'], ['backup', 'upload', *host.CUTOVER_STEPS])
        self.assertEqual(adapter.calls, calls)
        self.assertEqual(host.sha(host.BINARY), plan['baseline']['service']['file_sha256'])
        self.assertEqual(json.loads(host.MANIFEST.read_text()), plan['baseline']['deployment_manifest'])
        self.assertTrue(service['running'])
        self.assertFalse(host.LOCK.exists())
        self.assertFalse((controller.directory/'active').exists())

    def test_unexpected_candidate_ledger_records_failed_stage_and_requires_manual_recovery(self):
        with tempfile.TemporaryDirectory() as directory, self.transaction(Path(directory)) as (plan, controller, adapter, service):
            added = {'version': 2, 'checksum': 'd' * 96, 'success': True}

            start_candidate = host.start_candidate.side_effect

            def advance_ledger(candidate):
                # The candidate advanced its ledger before verification failed. The
                # unplanned version must leave the lock and failed step visible.
                start_candidate(candidate)
                host.ledger.return_value = [*LEDGER, added]

            with patch.object(host.start_candidate, 'side_effect', advance_ledger):
                result = controller.apply(plan)
            self.assertEqual(result['status'], 'manual_required')
            self.assertEqual(result['failed_stage'], 'candidate_migration_ledger_mismatch')
            self.assertEqual(result['recovery_error'], 'unexpected_recovery_migration')
            observed = host.inspect_deployment()
            self.assertEqual(observed['completed'], ['backup', 'upload', 'stop', 'install', 'candidate_start'])
            self.assertEqual(observed['pending'], 'candidate_verify')
            self.assertEqual(observed['cutover']['failed_phase'], 'candidate_verify')
            self.assertEqual(observed['cutover']['failed_stage'], 'candidate_migration_ledger_mismatch')
            self.assertEqual(observed['cutover']['timings'][-1]['status'], 'failed')
            self.assertFalse(service['running'])
            self.assertFalse(host.MANIFEST.exists())


if __name__=='__main__':
    unittest.main()
