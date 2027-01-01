import os
import pathlib
import re
import subprocess
import tempfile
import unittest


class CiWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        repository_root = pathlib.Path(__file__).resolve().parent.parent
        cls.workflow = (repository_root / ".github/workflows/ci.yml").read_text(
            encoding="utf-8"
        )

    def test_backup_restore_safety_checks_run_in_quality(self) -> None:
        self.assertIn(
            "python3 -m unittest discover -s ops -p 'test_backup_restore_drill.py'",
            self._job("tooling"),
        )

    def test_git_hook_regressions_run_in_quality(self) -> None:
        self.assertIn(
            "python3 -m unittest ops/test_rule_doc_hook.py ops/test_pre_push_hook.py",
            self._job("tooling"),
        )

    def test_ci07_integration_matrix_is_parallel_and_complete(self) -> None:
        integration = self._job("integration")

        self.assertIn("fail-fast: false", integration)
        self.assertIn("module: [lexicon-pagination, lexicon-learning, lexicon-handler, lexicon-handler-b, lexicon-other, admin, identity, platform]", integration)
        self.assertIn(
            "python3 ops/ci_identity_profile.py run ${{ matrix.module }}", integration
        )

    def test_documentation_keeps_required_matrix_check_names(self):
        integration = self._job("integration")
        header = integration.split("    steps:", 1)[0]
        condition = re.search(r"(?m)^    if: (.*)$", header).group(1)
        self.assertNotIn("docs_only", condition)
        self.assertIn("name: Integration (${{ matrix.module }})", header)
        self.assertIn("needs.change-scope.outputs.docs_only != 'true' && 'postgres:16-alpine' || ''", header)
        for step in integration.split("      - name:")[1:]:
            self.assertIn("needs.change-scope.outputs.docs_only", step.split("        uses:", 1)[0].split("        run:", 1)[0])

    def test_ci08_only_test_jobs_start_database_services(self) -> None:
        quality = self._job("quality-checks")
        unit_doc = self._job("unit-doc")
        integration = self._job("integration")

        self.assertNotIn("services:", quality)
        for job in (unit_doc, integration):
            with self.subTest(job=job.splitlines()[0]):
                self.assertIn("postgres:", job)
                self.assertIn("redis:", job)
                self.assertIn("DATABASE_URL:", job)
                self.assertIn("REDIS_URL:", job)

    def test_ci16_integration_exposes_explicit_test_redis_url(self) -> None:
        integration = self._job("integration")

        self.assertRegex(
            integration,
            r"(?m)^      TEST_REDIS_URL: redis://localhost:6379/0$",
        )

    def test_ci09_summary_depends_on_every_required_job(self) -> None:
        summary = self._job("ci-summary")

        self.assertIn("name: Format, lint and test", summary)
        self.assertIn("needs: [quality, unit-doc, integration, lexicon-summary, dependency-audit, change-scope, pr-test-reuse]", summary)
        self.assertIn("if: ${{ always() && github.event_name != 'schedule' }}", summary)
        self.assertIn("needs['dependency-audit'].result", summary)
        self.assertIn('test "$AUDIT_RESULT" = "success"', summary)
        self.assertIn('test "$REUSE_RESULT" = "success"', summary)
        self.assertIn("needs.quality.result", summary)
        self.assertIn("needs['unit-doc'].result", summary)
        self.assertIn("needs.integration.result", summary)
        inventory = self._job("lexicon-summary")
        self.assertIn("name: Integration (lexicon)", inventory)
        self.assertIn("needs: [integration, change-scope, pr-test-reuse]", inventory)
        self.assertIn("ci_test_shards.py verify integration-inventories", inventory)
        self.assertIn("pattern: integration-inventory-*", inventory)
        self.assertIn("needs['lexicon-summary'].result", summary)
        self.assertIn("if-no-files-found: error", self._job("integration"))
        self.assertIn("if: (matrix.module == 'identity') && needs.change-scope.outputs.docs_only != 'true'", self._job("integration"))
        self.assertIn("name: identity-phase-measurements", self._job("integration"))
        self.assertIn("if: (matrix.module == 'lexicon-handler') && needs.change-scope.outputs.docs_only != 'true'", self._job("integration"))
        self.assertIn("name: lexicon-handler-phase-measurements", self._job("integration"))

    def test_pr_feedback_needs_real_quality_and_unit_results_before_integration_finishes(self):
        feedback = self._job("pr-feedback")
        self.assertIn("github.event_name == 'pull_request'", feedback)
        self.assertIn("needs.change-scope.outputs.docs_only != 'true'", feedback)
        self.assertIn("needs: [change-scope, quality, unit-doc]", feedback)
        self.assertNotIn("tested ${{ github.sha }}", feedback)
        script = feedback.split("        run: |\n", 1)[1]
        for quality, units in (("success", "success"), ("failure", "success"),
                               ("success", "skipped"), ("success", "failure")):
            env = {**os.environ, "QUALITY_RESULT": quality, "UNIT_DOC_RESULT": units}
            result = subprocess.run(["bash", "-e", "-c", script], env=env)
            self.assertEqual(result.returncode == 0, quality == units == "success")

    def test_main_can_skip_runtime_jobs_only_with_a_verified_pr_run(self):
        reuse = self._job("pr-test-reuse")
        self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/main'", reuse)
        for job in ("unit-doc", "integration", "lexicon-summary", "dependency-audit", "quality-checks", "tooling"):
            self.assertIn("needs.pr-test-reuse.outputs.reuse != 'true'", self._job(job))
        self.assertIn("github.event_name == 'schedule'", self._job("dependency-audit"))
        for job in ("quality-checks", "tooling"):
            self.assertIn("github.event_name != 'schedule'", self._job(job))

        summary = self._job("ci-summary")
        script = summary.split("        run: |\n", 1)[1].split("\n\n", 1)[0]
        for reuse, results, expected in (
            ("true", "skipped", True),
            ("false", "skipped", False),
            ("", "skipped", False),
            ("false", "success", True),
            ("true", "failure", False),
        ):
            env = {
                **os.environ,
                "AUDIT_RESULT": "success",
                "QUALITY_RESULT": "success",
                "SCOPE_RESULT": "success",
                "DOCS_ONLY": "false",
                "REUSE_PR_TESTS": reuse,
                "REUSE_RESULT": "success" if reuse == "true" else "skipped",
                "UNIT_DOC_RESULT": results,
                "INTEGRATION_RESULT": results,
                "INVENTORY_RESULT": results,
            }
            with self.subTest(reuse=reuse, results=results):
                result = subprocess.run(["bash", "-e", "-c", script], env=env)
                self.assertEqual(result.returncode == 0, expected)
        failed_proof = {
            **os.environ,
            "AUDIT_RESULT": "skipped",
            "QUALITY_RESULT": "success",
            "SCOPE_RESULT": "success",
            "DOCS_ONLY": "false",
            "REUSE_PR_TESTS": "true",
            "REUSE_RESULT": "failure",
            "UNIT_DOC_RESULT": "skipped",
            "INTEGRATION_RESULT": "skipped",
            "INVENTORY_RESULT": "skipped",
        }
        self.assertNotEqual(subprocess.run(["bash", "-e", "-c", script], env=failed_proof).returncode, 0)

    def test_dependency_audit_blocks_ci_and_runs_alone_on_schedule(self) -> None:
        audit = self._job("dependency-audit")
        self.assertIn("cargo install cargo-audit --version 0.22.2 --locked", audit)
        self.assertIn("cargo audit --deny warnings", audit)
        self.assertIn("if:", audit)
        self.assertIn("needs: [pr-test-reuse]", audit)
        self.assertNotIn("continue-on-error:", audit)
        self.assertNotIn("services:", audit)
        self.assertIn('cron: "23 3 * * 1"', self.workflow)
        self.assertIn("github.event_name == 'schedule' && 'scheduled-audit'", self.workflow)
        quality = self._job("quality")
        self.assertIn("needs: [dependency-audit, quality-checks, tooling, pr-test-reuse]", quality)
        self.assertIn("always()", quality)
        self.assertIn("needs['dependency-audit'].result", quality)
        self.assertIn("needs['quality-checks'].result", quality)
        self.assertIn("needs.pr-test-reuse.outputs.reuse", quality)
        self.assertNotIn("dependency-audit", self._job("quality-checks"))
        script = quality.split("        run: |\n", 1)[1]
        for audit, checks, tooling in (("success", "success", "success"), ("failure", "success", "success"),
                                       ("success", "failure", "success"), ("success", "success", "failure"),
                                       ("cancelled", "success", "success"), ("success", "skipped", "success")):
            env = {**os.environ, "AUDIT_RESULT": audit, "CHECKS_RESULT": checks, "TOOLING_RESULT": tooling}
            result = subprocess.run(["bash", "-e", "-c", script], env=env)
            self.assertEqual(result.returncode == 0, audit == checks == tooling == "success")
        for reuse_result, expected in (("success", True), ("failure", False), ("skipped", False)):
            env = {
                **os.environ,
                "AUDIT_RESULT": "skipped",
                "CHECKS_RESULT": "skipped",
                "TOOLING_RESULT": "skipped",
                "REUSE_PR_TESTS": "true",
                "REUSE_RESULT": reuse_result,
            }
            with self.subTest(reuse_result=reuse_result):
                result = subprocess.run(["bash", "-e", "-c", script], env=env)
                self.assertEqual(result.returncode == 0, expected)
        self.assertIn("needs: [pr-test-reuse]", self._job("tooling"))
        self.assertNotIn("Run Clippy", self._job("tooling"))
        for name in ("quality", "quality-checks", "tooling", "unit-doc", "integration", "lexicon-summary", "ci-summary"):
            self.assertIn("github.event_name != 'schedule'", self._job(name))

    def test_ci10_release_artifact_is_exact_main_and_auditable(self) -> None:
        release = self._job("release-artifact")

        self.assertIn("github.repository_id == '1330509180'", release)
        self.assertIn("github.ref == 'refs/heads/main'", release)
        self.assertNotIn("github.event_name == 'pull_request'", release)
        self.assertIn("tsz-rust.manifest.json", release)
        self.assertIn("${{ github.sha }}", release)
        self.assertIn("${{ github.run_attempt }}", release)
        self.assertIn("release_artifact_manifest.py create", release)
        self.assertIn("release_artifact_manifest.py verify", release)

    def test_release_smoke_downloads_exact_attempt_and_never_deploys(self) -> None:
        smoke = self._job("release-smoke")
        self.assertIn("needs: [release-artifact]", smoke)
        self.assertIn("actions: read", smoke)
        self.assertIn("contents: read", smoke)
        self.assertIn("github.ref == 'refs/heads/main'", smoke)
        self.assertIn("github.event_name == 'push' || github.event_name == 'workflow_dispatch'", smoke)
        self.assertIn("artifact-ids: ${{ needs.release-artifact.outputs.artifact_id }}", smoke)
        self.assertIn("--artifact-id '${{ needs.release-artifact.outputs.artifact_id }}'", smoke)
        self.assertIn('--expected-sha "$GITHUB_SHA"', smoke)
        self.assertIn("--run-attempt '${{ needs.release-artifact.outputs.producer_attempt }}'", smoke)
        self.assertIn('--verification-attempt "$GITHUB_RUN_ATTEMPT"', smoke)
        self.assertIn('actions/artifacts/$ARTIFACT_ID', smoke)
        self.assertNotIn('attempt-${GITHUB_RUN_ATTEMPT}', smoke)
        release = self._job("release-artifact")
        self.assertIn("artifact_id: ${{ steps.upload.outputs.artifact-id }}", release)
        self.assertIn("producer_attempt: ${{ steps.source.outputs.producer_attempt }}", release)
        self.assertIn("git_tree: ${{ steps.source.outputs.git_tree }}", release)
        self.assertIn('echo "producer_attempt=$GITHUB_RUN_ATTEMPT"', release)
        self.assertIn("id: upload", release)
        self.assertIn("release_artifact_smoke.py", smoke)
        self.assertIn("docker pull postgres:18-alpine", smoke)
        self.assertIn("docker pull redis:6.0-alpine", smoke)
        self.assertIn("docker pull --platform linux/amd64 ubuntu:22.04", smoke)
        self.assertIn("if: ${{ always() }}", smoke)
        self.assertIn("if-no-files-found: error", smoke)
        self.assertNotIn("continue-on-error", smoke)
        self.assertNotIn("ssh ", smoke)
        self.assertNotIn("secrets.", smoke)
        self.assertNotIn("workflow_run:", self.workflow)
        quality = self._job("tooling")
        self.assertIn("test_release_artifact_smoke.py", quality)
        self.assertIn("test_migration_compatibility.py", quality)
        self.assertIn("test_deployed_baseline.py", quality)

    def test_test_dependencies_are_warmed_even_when_main_reuses_pr_tests(self):
        seed = self._job("test-dependencies")
        self.assertIn("github.event_name == 'push'", seed)
        self.assertIn("github.repository_id == '1330509180'", seed)
        self.assertIn("github.ref == 'refs/heads/main'", seed)
        self.assertNotIn("needs:", seed)
        self.assertIn("cargo test --locked --all-features --lib --no-run", seed)
        miss_steps = [step for step in seed.split("      - name: ") if "steps.cargo-cache.outputs.cache-hit != 'true'" in step]
        self.assertEqual(len(miss_steps), 2)
        self.assertIn("python3 ops/ci_cargo_fetch.py", miss_steps[0])
        self.assertIn("cargo test --locked", miss_steps[1])
        self.assertEqual(miss_steps[1].splitlines()[0], "Compile test dependencies")
        self.assertIn("needs: [ci-summary, release-smoke, test-dependencies]", self._job("ci-timing-summary"))
        self.assertNotIn("test-dependencies", self._job("ci-summary"))
        for job in (seed, self._job("unit-doc"), self._job("integration")):
            self.assertIn("--profile test --features all --sqlx-offline true", job)
            self.assertIn("shared-key: ${{ steps.ci-fingerprint.outputs.cache_key }}", job)
            self.assertIn("prefix-key: v2-test-dependencies", job)
            self.assertIn("cache-workspace-crates: false", job)
            self.assertIn("cache-all-crates: false", job)
            self.assertIn("cache-targets: true", job)
        for name in ("unit-doc", "integration"):
            self.assertIn("save-if: false", self._job(name))

    def test_ci11_caches_are_explicit_restore_only_outside_trusted_main(self) -> None:
        jobs = [
            self._job("quality-checks"),
            self._job("unit-doc"),
            self._job("integration"),
            self._job("release-artifact"),
        ]

        for job in jobs:
            with self.subTest(job=job.splitlines()[0]):
                self.assertIn("id: cargo-cache", job)
                self.assertLess(job.index("id: ci-fingerprint"), job.index("id: cargo-cache"))
                self.assertIn("continue-on-error: true", job)
                self.assertIn("cache-bin: false", job)
                if job == self._job("release-artifact"):
                    self.assertIn("cache-targets: false", job)
                else:
                    self.assertIn("cache-targets: true", job)
                    self.assertIn("cache-workspace-crates: false", job)
                    self.assertIn("cache-all-crates: false", job)
                self.assertIn("cache-on-failure: false", job)
                self.assertIn("steps.ci-fingerprint.outputs.cache_key", job)
                if job in (self._job("integration"), self._job("unit-doc")):
                    self.assertIn("save-if: false", job)
                else:
                    self.assertIn("github.event_name == 'push'", job)
                    self.assertIn("github.ref == 'refs/heads/main'", job)
                    self.assertIn("github.repository_id == '1330509180'", job)
                self.assertIn("ops/ci_cargo_fetch.py", job)

    def test_ci13_phase_zero_metrics_cover_every_cargo_gate(self) -> None:
        quality = self._job("quality-checks")
        unit_doc = self._job("unit-doc")
        integration = self._job("integration")
        release = self._job("release-artifact")

        self.assertIn("--name clippy", quality)
        self.assertIn("--name lib-bins", unit_doc)
        self.assertIn("--name doc-tests", unit_doc)
        self.assertIn("--name integration-${{ matrix.module }}", integration)
        self.assertIn("--name integration-compile-${{ matrix.module }}", integration)
        self.assertLess(
            integration.index("ci_identity_profile.py build"),
            integration.index("ci_identity_profile.py run"),
        )
        self.assertIn("--name release-build", release)
        for job in (quality, unit_doc, integration, release):
            self.assertIn("--name cargo-fetch", job)
            self.assertIn("--name cargo-cache-hit", job)

    def test_ci14_workflow_does_not_promote_test_results_or_secrets(self) -> None:
        self.assertNotIn("pull_request_target:", self.workflow)
        self.assertNotIn("workflow_run:", self.workflow)
        self.assertNotRegex(self.workflow, r"(?i)cache.*(test[-_ ]?pass|test[-_ ]?result)")
        self.assertNotRegex(self.workflow, r"(?i)(database_url|redis_url).*cache")

    def test_release_builder_checks_jammy_abi_and_tools_before_checkout(self) -> None:
        release = self._job("release-artifact")
        self.assertIn("    runs-on: ubuntu-22.04", release)
        self.assertNotIn("    container:", release)
        self.assertNotIn("apt-get", release)
        self.assertIn('test "$(git rev-parse HEAD)" = "$GITHUB_SHA"', release)
        check = re.search(
            r"(?ms)^      - name: Verify release build environment\n"
            r"        run: \|\n(.*?)^      - name: Check out repository",
            release,
        )
        self.assertIsNotNone(check)
        script = "\n".join(line[10:] for line in check.group(1).splitlines())

        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            os_release = root / "os-release"
            certificates = root / "ca-certificates.crt"
            certificates.write_text("fixture")
            script = script.replace("/etc/os-release", str(os_release))
            script = script.replace("/etc/ssl/certs/ca-certificates.crt", str(certificates))
            for tool in ("cc", "c++", "make", "cmake", "pkg-config", "git", "curl", "python3", "objdump"):
                (root / tool).symlink_to("/usr/bin/true")
            for tool, output in (("uname", "MACHINE"), ("getconf", "LIBC")):
                program = root / tool
                program.write_text(f'#!/bin/sh\necho "${output}"\n')
                program.chmod(0o755)

            def verify(version="22.04", machine="x86_64", libc="glibc 2.35"):
                os_release.write_text(f"ID=ubuntu\nVERSION_ID={version}\n")
                return subprocess.run(
                    ["/bin/sh", "-c", script],
                    env={"PATH": directory, "MACHINE": machine, "LIBC": libc},
                    capture_output=True,
                ).returncode

            self.assertEqual(verify(), 0)
            self.assertNotEqual(verify(version="24.04"), 0)
            self.assertNotEqual(verify(machine="aarch64"), 0)
            self.assertNotEqual(verify(libc="glibc 2.39"), 0)
            (root / "cmake").unlink()
            self.assertNotEqual(verify(), 0)

    def test_ci12_quality_and_unit_doc_keep_every_original_gate(self) -> None:
        quality = self._job("tooling")
        unit_doc = self._job("unit-doc")

        self.assertIn("cargo fmt --all -- --check", quality)
        self.assertIn("python3 -m unittest ops/test_deployment_manifest.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_test_modules.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_test_shards.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_identity_profile.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_workflow.py", quality)
        self.assertIn(
            "python3 -I ops/speech-voice-catalog/test_update_metadata.py", quality
        )
        self.assertIn("python3 -m unittest ops/test_ci_fingerprint.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_metrics.py", quality)
        self.assertIn("python3 -m unittest ops/test_ci_cargo_fetch.py", quality)
        self.assertIn("python3 -m unittest ops/test_release_artifact_manifest.py", quality)
        self.assertIn("python3 -m unittest ops/test_deployment_preflight.py", quality)
        for target in ("test_deploy_test.py", "test_deployment_host.py", "test_deployment_transport.py", "test_deployment_business_smoke.py", "test_deployment_transaction.py"):
            self.assertIn(target, quality)
        self.assertIn("python3 -m unittest ops/test_deploy_skill.py", quality)
        self.assertIn(
            "cargo clippy --locked --all-targets --all-features -- -D warnings",
            self._job("quality-checks"),
        )
        self.assertIn(
            "cargo test --locked --all-features --lib --bins", unit_doc
        )
        self.assertIn("cargo test --locked --all-features --doc", unit_doc)

    def _job(self, name: str) -> str:
        match = re.search(
            rf"(?ms)^  {re.escape(name)}:\n.*?(?=^  [a-zA-Z0-9_-]+:\n|\Z)",
            self.workflow,
        )
        self.assertIsNotNone(match, f"job not found: {name}")
        return match.group(0)


if __name__ == "__main__":
    unittest.main()
