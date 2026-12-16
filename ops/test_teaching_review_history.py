#!/usr/bin/env python3
"""Exercise real legacy approval and current receipt routes in an isolated database."""

import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import time


REPOSITORY = Path(__file__).resolve().parents[1]
LEGACY_COMMIT = "4e3fdb89d84ecb72140dea84cf9f27f8edec8e83"
LEGACY_MIGRATION = "20261207090000"
DATABASE_NAME = "tsz_teaching_review_history"


def find_executable(name):
    executable = shutil.which(name)
    if executable is None:
        raise RuntimeError(f"missing executable: {name}")
    return executable


def reserve_ports():
    with socket.socket() as postgres, socket.socket() as redis:
        postgres.bind(("127.0.0.1", 0))
        redis.bind(("127.0.0.1", 0))
        return postgres.getsockname()[1], redis.getsockname()[1]


def interrupt(signum, _frame):
    raise SystemExit(128 + signum)


def run(command, *, env=None, cwd=REPOSITORY, stdout=None):
    print("+", " ".join(str(part) for part in command), flush=True)
    process = subprocess.Popen(command, cwd=cwd, env=env, stdout=stdout, start_new_session=True)
    try:
        status = process.wait()
    except BaseException:
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
        raise
    if status:
        raise subprocess.CalledProcessError(status, command)


def main():
    signal.signal(signal.SIGTERM, interrupt)
    signal.signal(signal.SIGHUP, interrupt)
    initdb = find_executable("initdb")
    pg_ctl = find_executable("pg_ctl")
    psql = find_executable("psql")
    createdb = find_executable("createdb")
    redis_server = find_executable("redis-server")
    redis_cli = find_executable("redis-cli")
    postgres_version = subprocess.check_output([pg_ctl, "--version"], text=True)
    if " 16." not in postgres_version:
        raise RuntimeError("this rehearsal requires PostgreSQL 16")

    temporary = tempfile.TemporaryDirectory(prefix="tsz-teaching-review-history-")
    root = Path(temporary.name)
    postgres_port, redis_port = reserve_ports()
    redis_process = None
    cleanup_errors = []
    try:
        with (root / "initdb.log").open("w") as log:
            run([initdb, "-D", root / "pg", "-U", "postgres", "-A", "trust", "--no-locale", "-E", "UTF8"], stdout=log)
        run([pg_ctl, "-D", root / "pg", "-l", root / "postgres.log", "-w", "start", "-o",
             f"-p {postgres_port} -h 127.0.0.1 -k {shlex.quote(str(root))}"], stdout=subprocess.DEVNULL)
        with (root / "redis.log").open("w") as log:
            redis_process = subprocess.Popen([redis_server, "--bind", "127.0.0.1", "--port", str(redis_port),
                                               "--save", "", "--appendonly", "no", "--dir", str(root)], stdout=log, stderr=log)
        probe_env = os.environ.copy()
        probe_env.pop("REDISCLI_AUTH", None)
        for _ in range(50):
            result = subprocess.run([redis_cli, "-h", "127.0.0.1", "-p", str(redis_port), "--raw", "INFO", "server"],
                                    capture_output=True, text=True, env=probe_env)
            if result.returncode == 0:
                fields = dict(line.split(":", 1) for line in result.stdout.splitlines() if ":" in line)
                if redis_process.poll() is not None or fields.get("process_id") != str(redis_process.pid):
                    raise RuntimeError("Redis port is not owned by this rehearsal")
                break
            if redis_process.poll() is not None:
                raise RuntimeError("isolated Redis stopped unexpectedly")
            time.sleep(0.1)
        else:
            raise RuntimeError("isolated Redis did not start")
        key_count = subprocess.check_output([redis_cli, "-h", "127.0.0.1", "-p", str(redis_port), "DBSIZE"],
                                            text=True, env=probe_env).strip()
        if key_count != "0":
            raise RuntimeError("isolated Redis was not empty")
        directory = subprocess.check_output([psql, "-X", "-h", "127.0.0.1", "-p", str(postgres_port), "-U", "postgres",
                                             "-d", "postgres", "-Atqc", "SHOW data_directory"], text=True).strip()
        if Path(directory).resolve() != (root / "pg").resolve():
            raise RuntimeError("PostgreSQL data directory does not belong to this rehearsal")
        run([createdb, "-h", "127.0.0.1", "-p", str(postgres_port), "-U", "postgres", DATABASE_NAME])

        environment = os.environ.copy()
        environment.update({
            "DATABASE_URL": f"postgres://postgres@127.0.0.1:{postgres_port}/{DATABASE_NAME}",
            "REDIS_URL": f"redis://127.0.0.1:{redis_port}/0",
            "TEST_REDIS_URL": f"redis://127.0.0.1:{redis_port}/0",
            "SQLX_OFFLINE": "true",
            "TSZ_TEACHING_REVIEW_TEST_ROOT": str(root),
            "TSZ_TEACHING_REVIEW_PG_PORT": str(postgres_port),
            "TSZ_TEACHING_REVIEW_REDIS_PORT": str(redis_port),
        })
        legacy = root / "legacy"
        legacy.mkdir()
        archive = root / "legacy.tar"
        run(["git", "archive", "--format=tar", f"--output={archive}", LEGACY_COMMIT])
        run(["tar", "-xf", archive, "-C", legacy])
        legacy_migrations = list((legacy / "migrations").glob("*.sql"))
        if not legacy_migrations or max(int(path.name.split("_", 1)[0]) for path in legacy_migrations) != int(LEGACY_MIGRATION):
            raise RuntimeError("legacy migration boundary does not match the archived commit")
        for migration in legacy_migrations:
            current = REPOSITORY / "migrations" / migration.name
            if not current.is_file() or current.read_bytes() != migration.read_bytes():
                raise RuntimeError(f"historical migration differs: {migration.name}")
        print("legacy migrations match the pinned source", flush=True)
        old_test = legacy / "tests/lexicon_next/publications.rs"
        seed = (REPOSITORY / "tests/lexicon_next/teaching_review_legacy_seed.rs.in").read_text(encoding="utf-8")
        with old_test.open("a", encoding="utf-8") as output:
            output.write("\n" + seed)
        run(["cargo", "sqlx", "migrate", "run", "--no-dotenv", "--target-version", LEGACY_MIGRATION], env=environment)
        run(["cargo", "test", "--locked", "--test", "lexicon_next", "publications::seed_teaching_review_historical_approval",
             "--", "--exact", "--nocapture"], env=environment, cwd=legacy)
        run(["cargo", "sqlx", "migrate", "run", "--no-dotenv"], env=environment)
        run(["cargo", "test", "--locked", "--test", "lexicon_next",
             "publications::teaching_review_preserves_existing_positive_review_generation", "--", "--ignored", "--exact", "--nocapture"], env=environment)
    finally:
        for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(signum, signal.SIG_IGN)
        if redis_process is not None:
            try:
                if redis_process.poll() is None:
                    redis_process.terminate()
                    redis_process.wait(timeout=15)
                if redis_process.poll() is None:
                    raise RuntimeError("isolated Redis is still running")
            except Exception as error:
                cleanup_errors.append(str(error))
        if (root / "pg").is_dir():
            try:
                status = subprocess.run([pg_ctl, "-D", root / "pg", "status"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                if status.returncode == 0:
                    subprocess.run([pg_ctl, "-D", root / "pg", "-m", "fast", "-w", "stop"], check=True, stdout=subprocess.DEVNULL)
                status = subprocess.run([pg_ctl, "-D", root / "pg", "status"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                if status.returncode == 0:
                    raise RuntimeError("isolated PostgreSQL is still running")
            except Exception as error:
                cleanup_errors.append(str(error))
        if cleanup_errors:
            temporary._finalizer.detach()
            print(f"cleanup incomplete; retained {root}: {cleanup_errors}", flush=True)
            raise RuntimeError("isolated rehearsal cleanup failed")
        temporary.cleanup()
        if root.exists():
            raise RuntimeError(f"isolated rehearsal directory remains: {root}")
        print("cleanup verified: isolated PostgreSQL, Redis, archive and fixtures removed", flush=True)


if __name__ == "__main__":
    main()
