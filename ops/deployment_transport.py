"""Fixed GitHub/tshb-test adapters. Controllers pass JSON, never shell-expanded values."""

import hashlib
import gzip
import json
from pathlib import Path
import subprocess
import sys
import time

from deploy_test import DeploymentError, FORWARD_TIMEOUT_SECONDS, PUBLIC_TRANSFER_TIMEOUT_SECONDS
from migration_compatibility import migration_interval
from deployed_baseline import remote_program
from deployment_slots import slot_for_manifest


ROOT = Path(__file__).resolve().parent
REPOSITORY = "Nyaapet/tsz-rust"
MODULES = ("deployment_manifest", "deployment_auth_smoke", "deployment_business_smoke", "postgresql_backup_job", "deployment_slots", "deployment_host")
REMOTE_UPLOAD_TIMEOUT_SECONDS = 30 * 60
REMOTE_UPLOAD_KILL_GRACE_SECONDS = 5
LOCAL_UPLOAD_GRACE_SECONDS = 30
REMOTE_PULL_TIMEOUT_SECONDS = 20 * 60
# Allow in-flight HTTP reads to see cancellation and the worker to report its failure.
REMOTE_PULL_KILL_GRACE_SECONDS = 45
CUTOVER_KILL_GRACE_SECONDS = 5
CUTOVER_RESPONSE_GRACE_SECONDS = 30


def command(arguments, *, data=None, timeout=60, failure_stages=()):
    try:
        result = subprocess.run(arguments, input=data, capture_output=True, text=True,
                                timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise DeploymentError("transport_unavailable") from error
    if result.returncode:
        try:
            stage = json.loads(result.stdout).get("stage")
        except (ValueError, AttributeError):
            stage = None
        if stage in failure_stages:
            raise DeploymentError(stage)
        raise DeploymentError("transport_failed")
    return result.stdout


class GithubGate:
    def api(self, path):
        return json.loads(command(["gh", "api", "repos/" + REPOSITORY + "/" + path]))

    def check(self, plan):
        sha = plan["source"]["git_sha"]
        branch = self.api("branches/main")
        if branch["commit"]["sha"] != sha:
            raise DeploymentError("main_advanced")
        cwd = ROOT.parent
        def git(*args):
            return command(["git", "-C", str(cwd), *args]).strip()
        if (git("branch", "--show-current") != "main" or git("rev-parse", "HEAD") != sha
                or git("rev-parse", "HEAD^{tree}") != plan["source"]["git_tree"]
                or git("status", "--porcelain")):
            raise DeploymentError("clean_exact_main_checkout_required")
        workflows = self.api("actions/workflows")
        ids = [row["id"] for row in workflows["workflows"] if row["path"] == ".github/workflows/ci.yml" and row["name"] == "CI"]
        runs = self.api("actions/runs?branch=main&head_sha=" + sha + "&per_page=100")["workflow_runs"]
        runs = [row for row in runs if row["workflow_id"] in ids and row["name"] == "CI"]
        if not runs:
            raise DeploymentError("exact_ci_missing")
        latest = max(runs, key=lambda row: (row["created_at"], row["id"]))
        if (latest["id"] != plan["ci"]["run_id"] or latest["run_attempt"] != plan["ci"]["latest_attempt"]
                or latest["status"] != "completed" or latest["conclusion"] != "success"
                or latest["head_sha"] != sha or latest["head_branch"] != "main"
                or latest["event"] not in {"push", "workflow_dispatch"}
                or latest["repository"]["full_name"] != REPOSITORY
                or latest["head_repository"]["full_name"] != REPOSITORY):
            raise DeploymentError("exact_ci_changed_or_failed")
        record = self.api("actions/artifacts/" + str(plan["ci"]["artifact_id"]))
        from release_artifact_smoke import verify_artifact_record
        from release_artifact_manifest import verify_manifest
        manifest = verify_manifest(Path(plan["manifest_path"]), Path(plan["artifact_path"]))
        verify_artifact_record(record, manifest, plan["ci"]["artifact_id"])
        local_record = json.loads(Path(plan["artifact_metadata_path"]).read_text())
        for key in ("id", "name", "digest", "expired", "workflow_run"):
            if record.get(key) != local_record.get(key):
                raise DeploymentError("artifact_metadata_changed")
        artifacts = self.api("actions/runs/" + str(latest["id"]) + "/artifacts?per_page=100")["artifacts"]
        receipt_name = "release-smoke-" + sha + "-attempt-" + str(plan["ci"]["latest_attempt"])
        receipts = [row for row in artifacts if row["name"] == receipt_name and not row["expired"]]
        if len(receipts) != 1:
            raise DeploymentError("latest_verification_receipt_missing")
        # Fetch only the named verification receipt into a new local directory, compare exact bytes.
        import tempfile
        with tempfile.TemporaryDirectory(prefix="tsz-ci-verification-") as directory:
            command(["gh", "run", "download", str(latest["id"]), "--repo", REPOSITORY,
                     "--name", receipt_name, "--dir", directory])
            files = list(Path(directory).rglob("release-smoke-receipt.json"))
            if len(files) != 1 or hashlib.sha256(files[0].read_bytes()).hexdigest() != plan["ci"]["verification_receipt_sha256"]:
                raise DeploymentError("verification_receipt_not_from_ci")
        rows = []
        for filename in git("ls-tree", "-r", "--name-only", sha, "--", "migrations").splitlines():
            direction = "up" if filename.endswith(".up.sql") else "down" if filename.endswith(".down.sql") else None
            if direction:
                raw = subprocess.check_output(["git", "-C", str(cwd), "show", sha + ":" + filename])
                rows.append({"version": int(Path(filename).name.split("_", 1)[0]), "direction": direction,
                             "checksum": hashlib.sha384(raw).hexdigest(),
                             "transactional": not raw.startswith(b"-- no-transaction")})
        mode = "forward_only" if plan.get("recovery_policy") == {"kind": "forward_only"} else "verified_down"
        expected = migration_interval({"schema_version": 1, "migrations": rows}, plan["baseline"]["postgresql"]["migration_ledger"], recovery_mode=mode)
        if expected != plan["migration"]:
            raise DeploymentError("migration_interval_differs_from_source")
        # Validate the protected runner's explicit recovery approval file, not a boolean in a plan.
        if expected["versions"] and mode != "forward_only":
            policy = plan["recovery_policy"]
            approval = Path.home() / ".config/tsz-rust/recovery-approvals" / (policy["approval_evidence_sha256"] + ".json")
            if not approval.is_file() or hashlib.sha256(approval.read_bytes()).hexdigest() != policy["approval_evidence_sha256"]:
                raise DeploymentError("approved_recovery_evidence_missing")
            content = json.loads(approval.read_text())
            for key in ("baseline_sha", "candidate_sha", "baseline_version", "candidate_version", "kind"):
                if content.get(key) != policy[key]:
                    raise DeploymentError("approved_recovery_evidence_mismatch")
            if (content.get("baseline_artifact_sha256") != plan["baseline"]["service"]["file_sha256"]
                    or content.get("candidate_artifact_sha256") != plan["artifact_sha256"]
                    or content.get("migration_receipt_sha256") != hashlib.sha256(Path(plan["migration_receipt_path"]).read_bytes()).hexdigest()
                    or content.get("migration_interval_sha256") != hashlib.sha256(json.dumps(expected, sort_keys=True, separators=(",", ":")).encode()).hexdigest()):
                raise DeploymentError("recovery_approval_not_bound_to_evidence")


class SshHost:
    credentials = None

    def __init__(self, *, artifact_pull=None, public_ssh_fallback=False):
        self.artifact_pull = artifact_pull
        self.aborted_owner = None
        self.upload_timeout = PUBLIC_TRANSFER_TIMEOUT_SECONDS if public_ssh_fallback else REMOTE_UPLOAD_TIMEOUT_SECONDS

    def _upload_once(self, plan):
        if self.artifact_pull is not None:
            download = self.artifact_pull(plan)
            if self.aborted_owner:
                download = {**download, "aborted_owner": self.aborted_owner}
            self.request("pull_artifact", plan, download=download)
            return
        artifact = Path(plan["artifact_path"])
        modules = {name: (ROOT / (name + ".py")).read_text() for name in MODULES}
        receiver = "import json,sys,types; p=json.loads(sys.stdin.buffer.readline()); " \
                   "[(sys.modules.setdefault(n,types.ModuleType(n))) for n in p['modules']]; " \
                   "[(exec(compile(s,n+'.py','exec'),sys.modules[n].__dict__)) for n,s in p['modules'].items()]; " \
                   "sys.modules['deployment_host'].receive(p['plan'],sys.stdin.buffer,p.get('compression'))"
        import shlex
        try:
            remote_command = (
                f"/usr/bin/timeout --signal=TERM --kill-after={REMOTE_UPLOAD_KILL_GRACE_SECONDS}s "
                f"{self.upload_timeout}s python3 -I -c {shlex.quote(receiver)}"
            )
            process = subprocess.Popen(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o",
                                        "StrictHostKeyChecking=yes", "tshb-test", remote_command],
                                       stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                compressed = gzip.compress(artifact.read_bytes(), compresslevel=6, mtime=0)
                payload = (
                    json.dumps({"plan": plan, "modules": modules, "compression": "gzip"})
                    + "\n"
                ).encode() + compressed
                stdout, _ = process.communicate(
                    input=payload,
                    timeout=self.upload_timeout + LOCAL_UPLOAD_GRACE_SECONDS,
                )
            except BaseException:
                process.kill()
                process.wait()
                raise
        except (OSError, subprocess.TimeoutExpired):
            raise DeploymentError("artifact_upload_failed") from None
        try:
            result = json.loads(stdout)
        except (TypeError, ValueError):
            result = {}
        if process.returncode or result.get("ok") is not True:
            raise DeploymentError(result.get("stage", "artifact_upload_failed"))

    def _upload(self, plan):
        deadline = time.monotonic() + 10 * 60
        while True:
            try:
                self._upload_once(plan)
                return
            except DeploymentError as error:
                if str(error) != "remote_operation_busy":
                    raise
                if time.monotonic() >= deadline:
                    raise
                print(json.dumps({"status": "waiting", "reason": str(error)}), file=sys.stderr, flush=True)
                time.sleep(min(10, max(0, deadline - time.monotonic())))

    def request(self, action, plan=None, *, download=None, cutover_seconds=None):
        payload = {"action": action, "plan": plan, "credentials": self.credentials,
                   "modules": {name: (ROOT / (name + ".py")).read_text() for name in MODULES}}
        bootstrap = "import json,sys,types; p=json.load(sys.stdin); " \
                    "[(sys.modules.setdefault(n,types.ModuleType(n))) for n in p['modules']]; " \
                    "[(exec(compile(s,n+'.py','exec'),sys.modules[n].__dict__)) for n,s in p['modules'].items()]; " \
                    "sys.modules['deployment_host'].entry(p)"
        # All arguments other than a fixed bootstrap travel via stdin, including credentials.
        import shlex
        remote_command = "python3 -I -c " + shlex.quote(bootstrap)
        timeout = 300
        if action in {"cutover", "recover"}:
            budget = cutover_seconds if action == "cutover" else FORWARD_TIMEOUT_SECONDS
            if type(budget) is not int or not 1 <= budget <= FORWARD_TIMEOUT_SECONDS:
                raise DeploymentError("invalid_cutover_budget")
            # The non-PTY worker ignores SIGHUP and only writes its reply after
            # persisting state. Keep a host deadline independent of the SSH client.
            remote_command = (
                f"/usr/bin/timeout --preserve-status --signal=TERM "
                f"--kill-after={CUTOVER_KILL_GRACE_SECONDS}s {budget}s {remote_command}"
            )
            timeout = budget + CUTOVER_RESPONSE_GRACE_SECONDS
        if download is not None:
            payload["download"] = download
            remote_command = (
                f"/usr/bin/timeout --preserve-status --signal=TERM --kill-after={REMOTE_PULL_KILL_GRACE_SECONDS}s "
                f"{REMOTE_PULL_TIMEOUT_SECONDS}s {remote_command}"
            )
            timeout = REMOTE_PULL_TIMEOUT_SECONDS + REMOTE_PULL_KILL_GRACE_SECONDS + LOCAL_UPLOAD_GRACE_SECONDS
        text = command(["ssh", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o",
                        "StrictHostKeyChecking=yes", "tshb-test", remote_command],
                       data=json.dumps(payload), timeout=timeout)
        result = json.loads(text)
        if not result.get("ok"):
            raise DeploymentError(result.get("stage", "remote_action_failed"))
        return result.get("result", {})

    def inspect(self):
        return self.request("inspect", None)

    def abort_stale(self):
        result = self.request("abort_stale", None)
        if result.get("aborted") is True:
            self.aborted_owner = result["owner"]
        return result

    def baseline(self):
        # Reuse the standalone read-only stage-B collector; it does not create remote files.
        source = remote_program()
        result = json.loads(command(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o",
                                     "StrictHostKeyChecking=yes", "tshb-test", "python3 -I - --remote"], data=source,
                                    failure_stages=("deployment_in_progress", "frontend_deployment_busy")))
        return result

    def preflight(self, plan):
        return self.request("preflight", plan)

    def verify_existing(self, baseline):
        import uuid
        return self.request("verify_existing", {"baseline": baseline, "deployment_id": str(uuid.uuid4())})

    def download_baseline(self, baseline, directory):
        import uuid
        from deploy_test import atomic_json
        from release_artifact_manifest import verify_manifest
        folder = Path(directory)
        value = self.request("baseline_artifact_manifest", {"baseline": baseline, "deployment_id": str(uuid.uuid4())})
        folder.mkdir(mode=0o700, parents=True, exist_ok=False)
        atomic_json(folder / "tsz-rust.manifest.json", value["manifest"])
        manifest = baseline["deployment_manifest"]
        binary = slot_for_manifest(manifest).binary
        with (folder / "tsz-rust").open("xb") as output:
            result = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o",
                                     "StrictHostKeyChecking=yes", "tshb-test", f"cat {binary}"],
                                    stdout=output, stderr=subprocess.PIPE, timeout=180, check=False)
        if result.returncode:
            raise DeploymentError("deployed_artifact_download_failed")
        verify_manifest(folder / "tsz-rust.manifest.json", folder / "tsz-rust",
                        expected_git_sha=manifest["source"]["git_sha"], expected_git_tree=manifest["source"]["git_tree"],
                        expected_run_id=manifest["ci"]["run_id"], expected_run_attempt=manifest["ci"]["run_attempt"])
        atomic_json(folder / "artifact.json", {"source": "deployed", "artifact_id": manifest["ci"]["artifact_id"]})

    def acquire(self, plan):
        self.request("acquire", plan)

    def cutover(self, plan, *, seconds):
        return self.request("cutover", plan, cutover_seconds=seconds)

    def action(self, step, plan):
        if step == "upload":
            # Stream trusted modules separately from the artifact bytes. Receiver imports
            # are satisfied in memory; downloaded files are never Python import sources.
            self._upload(plan)
        else:
            self.request(step, plan)

    def observe(self, plan):
        return self.request("observe", plan)

    def finish_unlock(self, plan):
        self.request("finish_unlock", plan)

    def abort_unmutated(self, plan):
        self.request("abort", plan)

    def recover(self, plan):
        self.request("recover", plan)
