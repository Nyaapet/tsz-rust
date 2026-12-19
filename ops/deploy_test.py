#!/usr/bin/env python3
"""tshb-test release transaction shared by automated and explicitly requested releases."""

import argparse
import contextlib
import copy
import datetime
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sys
import tempfile
import time
import threading
import uuid

from artifact_test_runtime import VerificationError, digest
from deployment_host import AFTER_CUTOVER, BEFORE_CUTOVER, CUTOVER_STEPS, OVERLAP_STEPS, STEPS
from deployment_manifest import ManifestError, validate_manifest
from release_artifact_manifest import verify_manifest
from release_artifact_smoke import verify_artifact_record


class DeploymentError(Exception):
    pass


FORWARD_TIMEOUT_SECONDS = 15 * 60
PUBLIC_TRANSFER_TIMEOUT_SECONDS = 60 * 60
FORWARD_ACTIONS = (*BEFORE_CUTOVER, "cutover", *AFTER_CUTOVER)
TERMINAL = {"accepted", "recovered", "blocked"}
TOOL_FILES = ("deploy_test.py", "deployment_transport.py", "deployment_host.py", "deployment_business_smoke.py",
              "deployment_manifest.py", "deployment_auth_smoke.py", "deployment_slots.py", "deployed_baseline.py",
              "release_artifact_manifest.py", "release_artifact_smoke.py", "migration_compatibility.py",
              "artifact_test_runtime.py", "ci_fingerprint.py", "postgresql_backup_job.py")


def tools_identity():
    return {name: digest(Path(__file__).parent / name) for name in TOOL_FILES}


def atomic_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    name = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent,
                                         prefix="." + path.name, delete=False) as target:
            name = Path(target.name)
            os.chmod(name, 0o600)
            json.dump(value, target, indent=2, sort_keys=True)
            target.write("\n")
            target.flush()
            os.fsync(target.fileno())
        os.replace(name, path)
        name = None
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if name is not None:
            name.unlink(missing_ok=True)


def identity_hash(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def check_plan(plan):
    if plan.get("schema_version") != 1 or plan.get("environment") != "tshb-test":
        raise DeploymentError("invalid_plan_environment")
    try:
        if str(uuid.UUID(plan["deployment_id"])) != plan["deployment_id"]:
            raise ValueError()
    except (ValueError, KeyError, TypeError):
        raise DeploymentError("invalid_deployment_id") from None
    if plan.get("tools") != tools_identity():
        raise DeploymentError("deployment_tools_changed")
    manifest = verify_manifest(Path(plan["manifest_path"]), Path(plan["artifact_path"]),
                               expected_git_sha=plan["source"]["git_sha"],
                               expected_git_tree=plan["source"]["git_tree"],
                               expected_run_id=plan["ci"]["run_id"],
                               expected_run_attempt=plan["ci"]["run_attempt"])
    if "artifact_manifest" in plan and plan["artifact_manifest"] != manifest:
        raise DeploymentError("artifact_manifest_copy_mismatch")
    if plan["source"] != manifest["source"] or any(plan["ci"].get(key) != value for key, value in manifest["ci"].items()):
        raise DeploymentError("plan_differs_from_artifact_identity")
    metadata = json.loads(Path(plan["artifact_metadata_path"]).read_text())
    verify_artifact_record(metadata, manifest, plan["ci"]["artifact_id"])
    validate_manifest(plan["baseline"]["deployment_manifest"])
    baseline = plan["baseline"]
    if baseline["deployment_manifest"]["source"]["git_sha"] == plan["source"]["git_sha"]:
        raise DeploymentError("already_deployed_verify_existing")
    old_digest = baseline["deployment_manifest"]["artifact"]["sha256"]
    if (baseline["service"]["file_sha256"] != old_digest or baseline["service"]["process_sha256"] != old_digest
            or baseline.get("pid_stable") is not True or baseline.get("deployment_lock_present") is not False):
        raise DeploymentError("baseline_not_stable")
    receipt_bytes = Path(plan["verification_receipt_path"]).read_bytes()
    receipt = json.loads(receipt_bytes)
    if (receipt.get("status") != "passed" or receipt.get("cleanup", {}).get("complete") is not True
            or receipt.get("source") != manifest["source"] or receipt.get("ci") != manifest["ci"]
            or receipt.get("artifact_id") != plan["ci"]["artifact_id"]
            or receipt.get("artifact_sha256") != manifest["artifact"]["sha256"]
            or receipt.get("verification_attempt") != plan["ci"]["verification_attempt"]
            or hashlib.sha256(receipt_bytes).hexdigest() != plan["ci"]["verification_receipt_sha256"]):
        raise DeploymentError("release_verification_mismatch")
    required = {"startup", "health", "readiness", "embedded_migrations", "auth", "persistence",
                "redis_unavailable_rejected", "migration_failure_rejected"}
    if any(receipt.get("checks", {}).get(key) != "passed" for key in required):
        raise DeploymentError("incomplete_release_verification")
    if plan["ci"]["verification_attempt"] != plan["ci"]["latest_attempt"]:
        raise DeploymentError("verification_is_not_latest_attempt")
    if plan["artifact_sha256"] != manifest["artifact"]["sha256"]:
        raise DeploymentError("candidate_digest_mismatch")
    ledger = baseline["postgresql"]["migration_ledger"]
    if baseline["postgresql"].get("transaction_read_only") != "on":
        raise DeploymentError("baseline_capture_not_read_only")
    if not ledger or any(row.get("success") is not True for row in ledger):
        raise DeploymentError("invalid_baseline_ledger")
    # Nonempty migration intervals require a separately approved real-data recovery policy.
    # Stage B synthetic success alone must never set rollback_schema_safe.
    if plan["migration"]["baseline_version"] != max(row["version"] for row in ledger):
        raise DeploymentError("baseline_version_mismatch")
    if plan["migration"]["candidate_version"] < plan["migration"]["baseline_version"]:
        raise DeploymentError("candidate_schema_older_than_baseline")
    if plan.get("overlap_from") is not None and (
        plan["overlap_from"] != baseline["deployment_manifest"]["source"]["git_sha"]
        or plan["migration"]["versions"]
        or plan["migration"]["candidate_version"] != plan["migration"]["baseline_version"]
    ):
        raise DeploymentError("overlap_requires_exact_compatible_baseline_and_no_migrations")
    if "overlap_evidence" in plan:
        proof = plan["overlap_evidence"]
        if (not plan.get("overlap_from") or proof.get("baseline_sha") != plan["overlap_from"]
                or proof.get("baseline_sha256") != old_digest
                or proof.get("candidate_sha") != plan["source"]["git_sha"]
                or proof.get("candidate_sha256") != plan["artifact_sha256"]):
            raise DeploymentError("overlap_artifact_identity_mismatch")
        checks = proof.get("checks", {})
        if (checks.get("failures") != 0 or checks.get("admin_refresh_rotations", 0) < 1
                or checks.get("in_flight_lexicon_writes") != 1
                or checks.get("persisted_entries") != 2 or checks.get("persisted_revisions") != 2
                or any(checks.get(name) is not True for name in
                       ("old_reads_candidate_write", "worker_handoff", "rollback", "routing_reconciled"))):
            raise DeploymentError("overlap_rehearsal_incomplete")
    if plan["migration"]["candidate_version"] != plan["migration"]["baseline_version"]:
        evidence = json.loads(Path(plan["migration_receipt_path"]).read_text())
        policy = plan.get("recovery_policy") or {}
        verified_down = (evidence.get("status") == "passed"
                         and evidence.get("synthetic_recovery_verified") is True
                         and evidence.get("checks", {}).get("old_binary_after_recovery") == "passed"
                         and evidence.get("checks", {}).get("bounded_down") == "passed")
        manual_refusal = (evidence.get("status") == "blocked"
                          and evidence.get("failed_stage") == "recovery_refused_requires_manual_plan"
                          and evidence.get("checks", {}).get("recovery_refusal_atomic") == "passed")
        forward_only = (policy == {"kind": "forward_only"}
                        and evidence.get("status") == "passed"
                        and evidence.get("recovery_mode") == "forward_only"
                        and evidence.get("synthetic_recovery_verified") is False
                        and evidence.get("rollback_schema_safe") is False
                        and evidence.get("checks", {}).get("bounded_down") == "not_attempted_forward_only"
                        and evidence.get("checks", {}).get("old_binary_after_recovery") == "not_attempted_forward_only")
        if (evidence.get("cleanup", {}).get("complete") is not True
                or evidence.get("candidate_source") != manifest["source"] or evidence.get("candidate_ci") != manifest["ci"]
                or evidence.get("candidate_artifact_id") != plan["ci"]["artifact_id"]
                or evidence.get("candidate_artifact_sha256") != plan["artifact_sha256"]
                or evidence.get("baseline_ledger") != ledger or evidence.get("interval") != plan["migration"]
                or evidence.get("baseline_source", {}).get("git_sha") != baseline["deployment_manifest"]["source"]["git_sha"]
                or evidence.get("baseline_source", {}).get("git_tree") != baseline["deployment_manifest"]["source"]["git_tree"]
                or evidence.get("baseline_artifact_sha256") != old_digest
                or evidence.get("checks", {}).get("upgrade_and_persistence") != "passed"
                or not (verified_down or (policy.get("kind") == "manual" and manual_refusal) or forward_only)):
            raise DeploymentError("migration_rehearsal_mismatch")
        if not forward_only and (policy.get("kind") not in {"verified_down", "manual"}
                or policy.get("baseline_sha") != baseline["deployment_manifest"]["source"]["git_sha"]
                or policy.get("candidate_sha") != manifest["source"]["git_sha"]
                or policy.get("baseline_version") != plan["migration"]["baseline_version"]
                or policy.get("candidate_version") != plan["migration"]["candidate_version"]
                or not re.fullmatch(r"[0-9a-f]{64}", policy.get("approval_evidence_sha256", ""))):
            raise DeploymentError("migration_recovery_policy_required")
    return manifest


def build_plan(bundle, gate, host, *, recovery_policy=None, overlap_from=None, overlap_evidence=None):
    """Bundle contains downloaded files only. Gate and host perform fresh read-only queries."""
    folder = Path(bundle).resolve()
    manifest_path = folder / "tsz-rust.manifest.json"
    manifest = json.loads(manifest_path.read_text())
    metadata = json.loads((folder / "artifact.json").read_text())
    receipt_path = folder / "release-smoke-receipt.json"
    receipt_bytes = receipt_path.read_bytes()
    receipt = json.loads(receipt_bytes)
    timings = []
    with measured_phase("baseline", timings):
        baseline = host.baseline()
    info = json.loads((folder / "deploy-info.json").read_text())
    from migration_compatibility import migration_interval
    mode = "forward_only" if recovery_policy == {"kind": "forward_only"} else "verified_down"
    interval = migration_interval(info, baseline["postgresql"]["migration_ledger"], recovery_mode=mode)
    plan = {
        "schema_version": 1, "environment": "tshb-test", "deployment_id": str(uuid.uuid4()),
        "tools": tools_identity(),
        "source": manifest["source"], "artifact_sha256": manifest["artifact"]["sha256"],
        "artifact_manifest": copy.deepcopy(manifest),
        "artifact_path": str(folder / "tsz-rust"), "manifest_path": str(manifest_path),
        "artifact_metadata_path": str(folder / "artifact.json"),
        "verification_receipt_path": str(receipt_path),
        "ci": {**manifest["ci"], "artifact_id": metadata["id"],
               "verification_attempt": receipt["verification_attempt"],
               "latest_attempt": receipt["verification_attempt"],
               "verification_receipt_sha256": hashlib.sha256(receipt_bytes).hexdigest()},
        "baseline": baseline, "migration": interval,
        "migration_receipt_path": str(folder / "migration-receipt.json"),
        "recovery_policy": recovery_policy,
    }
    if overlap_from is not None:
        plan["overlap_from"] = overlap_from
    if overlap_evidence is not None:
        plan["overlap_evidence"] = overlap_evidence
    check_plan(plan)
    with measured_phase("github_gate", timings):
        gate.check(plan)
    with measured_phase("preflight", timings):
        preflight = host.preflight(plan) or {}
    plan["scheduled_backup"] = preflight.get("scheduled_backup", {"status": "unknown"})
    print(json.dumps({"scheduled_backup": plan["scheduled_backup"]}), file=sys.stderr, flush=True)
    plan["preparation_timings"] = timings
    return plan


@contextlib.contextmanager
def measured_phase(name, timings, *, heartbeat_seconds=30):
    started = time.monotonic()
    finished = threading.Event()

    def emit(status):
        print(json.dumps({"phase": name, "status": status,
                          "elapsed_seconds": round(time.monotonic() - started, 3)}),
              file=sys.stderr, flush=True)

    def heartbeat():
        while not finished.wait(heartbeat_seconds):
            emit("running")

    emit("started")
    worker = threading.Thread(target=heartbeat, daemon=True)
    worker.start()
    status = "failed"
    try:
        yield
        status = "passed"
    finally:
        finished.set()
        worker.join()
        timings.append({"phase": name, "status": status,
                        "elapsed_seconds": round(time.monotonic() - started, 3)})
        emit(status)


class Controller:
    def __init__(self, directory, gate, host, *, frontend_wait_seconds=0):
        self.directory = Path(directory).resolve()
        self.gate = gate
        self.host = host
        self.frontend_wait_seconds = frontend_wait_seconds

    def path(self, deployment_id):
        if str(uuid.UUID(deployment_id)) != deployment_id:
            raise DeploymentError("invalid_deployment_id")
        return self.directory / deployment_id / "state.json"

    def save(self, state, event):
        state["events"].append({"at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                                "event": event, "phase": state["phase"]})
        atomic_json(self.path(state["deployment_id"]), state)

    @contextlib.contextmanager
    def writer(self, deployment_id):
        self.path(deployment_id).parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        with (self.path(deployment_id).parent / "writer.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise DeploymentError("local_writer_busy") from None
            yield

    def active(self, deployment_id, acquire):
        path = self.directory / "active"
        if acquire:
            try:
                path.mkdir(mode=0o700)
            except FileExistsError:
                raise DeploymentError("local_deployment_busy") from None
            atomic_json(path / "owner.json", {"owner": deployment_id})
        else:
            released = self.path(deployment_id).parent / "released-active"
            if not path.exists() and released.exists():
                if json.loads((released / "owner.json").read_text()) == {"owner": deployment_id}:
                    return
            if json.loads((path / "owner.json").read_text()) != {"owner": deployment_id}:
                raise DeploymentError("local_owner_mismatch")
            path.rename(released)

    def apply(self, plan, *, public_transfer=False):
        check_plan(plan)
        deployment_id = plan["deployment_id"]
        with self.writer(deployment_id):
            if self.path(deployment_id).exists():
                raise DeploymentError("deployment_exists_use_resume")
            state = {"schema_version": 1, "deployment_id": deployment_id, "plan": plan,
                     "plan_sha256": identity_hash(plan), "phase": "preflight", "status": "running",
                     "pending": None, "completed": [], "mutation_started": False, "events": []}
            self.save(state, "created")
            self.active(deployment_id, True)
            return self.forward(state, public_transfer=public_transfer)

    def validate_state(self, state):
        if identity_hash(state["plan"]) != state["plan_sha256"] or state["deployment_id"] != state["plan"]["deployment_id"]:
            raise DeploymentError("state_plan_mismatch")
        if state["plan"].get("tools") != tools_identity():
            raise DeploymentError("recovery_tools_changed")
        if state["phase"] not in {*STEPS, *OVERLAP_STEPS, "preflight", "locked", "recovering", "recovered", "accepted", "manual_required", "blocked"}:
            raise DeploymentError("unknown_state_phase")

    def forward(self, state, *, public_transfer=False):
        plan = state["plan"]
        timings = state.setdefault("timings", [])
        deadline = time.monotonic() + FORWARD_TIMEOUT_SECONDS
        try:
            with measured_phase("github_gate", timings):
                self.gate.check(plan)
            with measured_phase("preflight", timings):
                preflight = self.host.preflight(plan) or {}
                state["scheduled_backup"] = preflight.get("scheduled_backup", {"status": "unknown"})
                print(json.dumps({"scheduled_backup": state["scheduled_backup"]}), file=sys.stderr, flush=True)
            state["pending"] = "acquire"
            self.save(state, "intent")
            # Only this explicit refusal is known to precede remote creation.
            # A lost response must still go through observe/recover.
            until = min(deadline, time.monotonic() + self.frontend_wait_seconds) if self.frontend_wait_seconds else None
            while True:
                try:
                    self.host.acquire(plan)
                    break
                except DeploymentError as error:
                    if str(error) != "frontend_deployment_busy" or until is None or time.monotonic() >= until:
                        raise
                    print(json.dumps({"status": "waiting", "reason": str(error)}), file=sys.stderr, flush=True)
                    time.sleep(min(10, max(0, until - time.monotonic())))
                    self.gate.check(plan)
                    if time.monotonic() >= until:
                        raise
            state.update(phase="locked", pending=None)
            self.save(state, "locked")
            forward_actions = (*BEFORE_CUTOVER, "cutover", "unlock") if plan.get("overlap_from") else FORWARD_ACTIONS
            for step in forward_actions:
                if time.monotonic() >= deadline:
                    raise DeploymentError("deployment_deadline_exceeded")
                if step == "cutover":
                    # Recheck moving main/CI before handing control to the host.
                    # The host checks the baseline under its operation lock before stopping.
                    with measured_phase("before_stop_gate", timings):
                        self.gate.check(plan)
                    seconds = math.ceil(deadline - time.monotonic())
                    if seconds <= 0:
                        raise DeploymentError("deployment_deadline_exceeded")
                    state["mutation_started"] = True
                state["pending"] = step
                self.save(state, "intent")
                with measured_phase(step, timings):
                    if step == "cutover":
                        self.cutover(state, seconds=seconds)
                    else:
                        started = time.monotonic()
                        self.host.action(step, plan)
                        if public_transfer and step == "upload":
                            # Transferring a checked artifact precedes any service change.
                            # Credit only this interval; preserve time already spent on other steps.
                            deadline += min(time.monotonic() - started, PUBLIC_TRANSFER_TIMEOUT_SECONDS)
                        state["completed"].append(step)
                state.update(phase=state["completed"][-1], pending=None)
                self.save(state, "done")
            state.update(phase="accepted", status="accepted")
            self.save(state, "accepted")
            self.active(state["deployment_id"], False)
        except (DeploymentError, ManifestError, VerificationError, OSError, ValueError, KeyError) as error:
            state["failed_stage"] = str(error) if isinstance(error, (DeploymentError, VerificationError)) else type(error).__name__
            # A transport error may mean a remote command is still running. Inspect/recover
            # acquires the host-side operation lock, never runs beside that command.
            self.save(state, "failure")
            return self.recover(state)
        return state

    def cutover(self, state, *, seconds):
        plan = state["plan"]
        cutover_steps = OVERLAP_STEPS if plan.get("overlap_from") else CUTOVER_STEPS
        progress = self.host.cutover(plan, seconds=seconds)
        completed = list(BEFORE_CUTOVER + cutover_steps)
        if progress.get("completed") != completed or progress["pending"] is not None:
            raise DeploymentError("remote_cutover_incomplete")
        state["remote_progress"] = progress
        state["completed"] = completed

    def resume_overlap(self, state, observed):
        cutover = observed.get("cutover") or {}
        failure = cutover.get("failure", {})
        retiring = cutover.get("retirement_started")
        retryable = failure.get("stage") in {
            "deployment_deadline_exceeded", "api_drain_timeout", "api_worker_drain_timeout",
        }
        if cutover.get("rollback_started") or (failure and not retiring and not retryable):
            self.host.recover(state["plan"])
            state.update(status="recovered", phase="recovered", pending=None)
            return
        self.cutover(state, seconds=FORWARD_TIMEOUT_SECONDS)
        self.host.finish_unlock(state["plan"])
        state.update(status="accepted", phase="accepted", pending=None)

    def recover(self, state, *, abort_only=False):
        plan = state["plan"]
        try:
            observed = self.host.observe(plan)
            if observed.get("owner") not in (None, state["deployment_id"]):
                raise DeploymentError("remote_owner_mismatch")
            if abort_only and (observed.get("mutation_started") is not False
                               or observed.get("accepted") or observed.get("recovered")):
                raise DeploymentError("upload_recovery_not_pre_cutover")
            if "completed" in observed:
                state["remote_progress"] = {key: observed[key] for key in ("pending", "completed", "cutover", "live_slots", "live_slots_error")
                                            if key in observed}
            if observed.get("recovered"):
                if not observed.get("recovery_matches"):
                    raise DeploymentError("recovered_deployment_identity_mismatch")
                self.host.finish_unlock(plan)
                state.update(status="recovered", phase="recovered", pending=None)
            elif observed.get("accepted"):
                if not observed.get("acceptance_matches"):
                    raise DeploymentError("accepted_deployment_identity_mismatch")
                self.host.finish_unlock(plan)
                state.update(status="accepted", phase="accepted", pending=None)
            elif observed.get("mutation_started") is False:
                self.host.abort_unmutated(plan)
                # A cutover intent may have failed the candidate check before stop.
                state.update(status="blocked", phase="blocked", pending=None, mutation_started=False)
            else:
                state.update(phase="recovering", status="recovering")
                self.save(state, "recovery_intent")
                if plan.get("overlap_from"):
                    self.resume_overlap(state, observed)
                else:
                    self.host.recover(plan)
                    state.update(status="recovered", phase="recovered", pending=None)
            self.save(state, state["status"])
            self.active(state["deployment_id"], False)
        except (DeploymentError, OSError, ValueError, KeyError) as error:
            state.update(status="manual_required", phase="manual_required")
            state["recovery_error"] = str(error) if isinstance(error, (DeploymentError, VerificationError)) else type(error).__name__
            self.save(state, "manual_required")
        return state

    def resume(self, deployment_id, *, abort_only=False):
        with self.writer(deployment_id):
            state = json.loads(self.path(deployment_id).read_text())
            self.validate_state(state)
            if state["status"] in TERMINAL:
                if (self.directory / "active").exists():
                    observed = self.host.observe(state["plan"])
                    if state["status"] == "accepted" and not observed.get("acceptance_matches"):
                        raise DeploymentError("accepted_deployment_identity_mismatch")
                    if state["status"] == "recovered" and not observed.get("recovery_matches"):
                        raise DeploymentError("recovered_deployment_identity_mismatch")
                    self.active(deployment_id, False)
                return state
            if not (self.directory / "active").exists() and state["pending"] is None and not state["completed"]:
                state.update(status="blocked", phase="blocked")
                self.save(state, "initialization_aborted")
                return state
            owner = json.loads((self.directory / "active" / "owner.json").read_text())
            if owner != {"owner": deployment_id}:
                raise DeploymentError("local_owner_mismatch")
            # Recovery is deliberately monotonic: never re-run an uncertain forward step.
            return self.recover(state, abort_only=abort_only)

    def status(self, deployment_id):
        state = json.loads(self.path(deployment_id).read_text())
        self.validate_state(state)
        return state


def main():
    import signal
    def interrupted(signum, frame):
        raise DeploymentError("interrupted")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("--bundle", type=Path, required=True)
    plan.add_argument("--output", type=Path, required=True)
    plan.add_argument("--recovery-policy", type=Path)
    plan.add_argument("--overlap-from", metavar="VERIFIED_BASELINE_SHA")
    apply = commands.add_parser("apply")
    apply.add_argument("--plan", type=Path, required=True)
    for name in ("status", "resume"):
        command = commands.add_parser(name)
        command.add_argument("--deployment-id", required=True)
    parser.add_argument("--state-dir", type=Path, default=Path.home() / ".config/tsz-rust/controller")
    args = parser.parse_args()
    try:
        from deployment_transport import GithubGate, SshHost
        controller = Controller(args.state_dir, GithubGate(), SshHost())
        if args.command == "plan":
            if args.output.exists():
                raise DeploymentError("plan_already_exists")
            result = build_plan(args.bundle, controller.gate, controller.host,
                                recovery_policy=json.loads(args.recovery_policy.read_text()) if args.recovery_policy else None,
                                overlap_from=args.overlap_from)
            atomic_json(args.output, result)
            print(json.dumps({"status": "planned", "deployment_id": result["deployment_id"], "remote_written": False}))
        elif args.command == "status":
            result = controller.status(args.deployment_id)
            print(json.dumps({key: result[key] for key in ("deployment_id", "phase", "status", "pending")}))
        else:
            # Smoke creates and cleans task-owned synthetic users, never shared credentials.
            result = controller.apply(json.loads(args.plan.read_text())) if args.command == "apply" else controller.resume(args.deployment_id)
            print(json.dumps({key: result[key] for key in ("deployment_id", "phase", "status", "pending")}))
            return 0 if result["status"] == "accepted" else 1
    except (DeploymentError, ManifestError, VerificationError, OSError, ValueError, KeyError) as error:
        print(json.dumps({"status": "blocked", "stage": str(error) if isinstance(error, (DeploymentError, VerificationError)) else type(error).__name__}))
        return 1
    return 0


if __name__ == "__main__":
    # The adapter imports DeploymentError from deploy_test. Keep the direct CLI and
    # imported controller on the same module so transport failures enter recovery.
    sys.modules["deploy_test"] = sys.modules[__name__]
    sys.exit(main())
