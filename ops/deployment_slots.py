"""Fixed tshb-test API slots and observation of the live nginx generation."""

import contextlib
import fcntl
import http.client
import os
from pathlib import Path
import re
import tempfile
import time
from typing import NamedTuple


class Slot(NamedTuple):
    port: int
    unit: str
    binary: Path


LEGACY = Slot(8383, "tsz-rust.service", Path("/opt/tsz-rust/target/release/tsz-rust"))
SECONDARY = Slot(18384, "tsz-rust-slot.service", Path("/opt/tsz-rust/slots/18384/tsz-rust"))
SLOTS = {slot.port: slot for slot in (LEGACY, SECONDARY)}
INCLUDE = Path("/etc/nginx/tsz-api-upstream.inc")
OWNER = Path("/opt/tsz-rust/worker-slot")
SYSTEMD = Path("/etc/systemd/system")
WEB_PORT = Path("/opt/tsz-releases/web/port")
HOSTS = {
    "test.tianshengzhi.com": "auth/me",
    "admin-test.tianshengzhi.com": "admin/profile",
}


class SlotError(ValueError):
    pass


def require(condition, stage):
    if not condition:
        raise SlotError(stage)


def upstream(slot):
    return f"proxy_pass http://127.0.0.1:{slot.port};\n"


def configured_slot():
    if not INCLUDE.exists():
        return LEGACY
    value = INCLUDE.read_text()
    for slot in SLOTS.values():
        if value == upstream(slot):
            return slot
    raise SlotError("api_upstream_invalid")


def slot_for_manifest(manifest):
    for slot in SLOTS.values():
        if manifest["artifact"]["path"] == str(slot.binary):
            return slot
    raise SlotError("api_manifest_slot_invalid")


def atomic_text(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as destination:
            temporary = Path(destination.name)
            os.fchmod(destination.fileno(), 0o644)
            destination.write(value)
            destination.flush()
            os.fsync(destination.fileno())
        os.replace(temporary, path)
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def pid(run, unit):
    if unit == SECONDARY.unit and not (SYSTEMD / unit).exists():
        # The first plan predates installation of the secondary unit.
        require(not run(["ss", "-H", "-ltn", f"sport = :{SECONDARY.port}"]).strip(),
                "inactive_api_port_in_use")
        return 0
    return int(run(["systemctl", "show", unit, "-p", "MainPID", "--value"]).strip())


def environment(process_id):
    return dict(item.decode().split("=", 1) for item in Path(f"/proc/{process_id}/environ").read_bytes().split(b"\0")
                if b"=" in item)


def route(run, *, require_header=True, include_internal=True):
    results = {}
    targets = [(host, f"https://{host}/api/v1/{path}") for host, path in HOSTS.items()]
    if include_internal:
        targets.append(("web_loopback", "http://127.0.0.1:18382/api/v1/auth/me"))
    for host, url in targets:
        command = ["curl", "--noproxy", "*", "-sS", "-m", "3", "-D", "-", "-o", "/dev/null",
                   "-w", "\n%{http_code}", url]
        if host in HOSTS:
            command.extend(["--resolve", host + ":443:127.0.0.1"])
        output = run(command)
        if isinstance(output, bytes):
            output = output.decode()
        headers, _, status = output.rpartition("\n")
        require(status == "401", "api_route_auth_probe_failed")
        slots = re.findall(r"^X-TSZ-API-Slot: ([0-9]+)\r?$", headers, re.IGNORECASE | re.MULTILINE)
        if slots or require_header:
            require(len(slots) == 1 and int(slots[0]) in SLOTS, "api_route_slot_probe_failed")
            results[host] = int(slots[0])
        else:
            results[host] = LEGACY.port
    return results


def verify_route(run, slot):
    managed = INCLUDE.is_file()
    require(configured_slot() == slot
            and set(route(run, require_header=managed, include_internal=managed).values()) == {slot.port},
            "api_route_slot_mismatch")


def verify_web_runtime(run):
    port = WEB_PORT.read_text().strip() if WEB_PORT.is_file() else "3000"
    require(port in {"3000", "3100", "3101"}, "web_slot_invalid")
    unit = "tsz-web.service" if port == "3000" else f"tsz-web@{port}.service"
    process_id = pid(run, unit)
    require(process_id > 0 and environment(process_id).get("BACKEND_API_URL")
            == "http://127.0.0.1:18382/api/v1", "web_runtime_still_uses_fixed_api_slot")


def ready(slot):
    try:
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", slot.port, timeout=2)) as client:
            client.request("GET", "/readyz")
            response = client.getresponse()
            return response.status == 200 and response.read(4096) == b'{"status":"ready"}'
    except (OSError, http.client.HTTPException):
        return False


def wait_until(predicate, stage, *, seconds=30):
    deadline = time.monotonic() + seconds
    while True:
        if predicate():
            return
        require(time.monotonic() < deadline, stage)
        time.sleep(0.2)


def override_file(slot):
    return SYSTEMD / f"tsz-rust-slot-{slot.port}.env"


def allow_legacy_worker_drain(run):
    # The first bridge release can run on the original unit before slot provisioning.
    drop_in = SYSTEMD / "tsz-rust.service.d/90-deployment-drain.conf"
    atomic_text(drop_in, "[Service]\nTimeoutStopSec=infinity\n")
    run(["systemctl", "daemon-reload"])


def override_content(target):
    return (
        f"PORT={target.port}\n"
        "BIND_IP=127.0.0.1\n"
        "TSZ_WORKER_SLOT_FILE=/opt/tsz-rust/worker-slot\n"
        "DEPLOYMENT_SMOKE_ONLY=false\n"
    )


def provision(run, target):
    # Keep the original unit for the initial transition and for slot 8383.
    # Only modify its stopped instance, with an explicit owner gate and no
    # forced kill while an already-started worker batch is draining.
    atomic_text(override_file(target), override_content(target))
    settings = f"EnvironmentFile={override_file(target)}\nTimeoutStopSec=infinity\n"
    if target == LEGACY:
        atomic_text(SYSTEMD / "tsz-rust.service.d/90-deployment-slot.conf", "[Service]\n" + settings)
    else:
        atomic_text(SYSTEMD / target.unit, f"""[Unit]
Description=TSZ Rust API slot {target.port}
After=network.target

[Service]
Type=exec
WorkingDirectory=/opt/tsz-rust
EnvironmentFile=/opt/tsz-rust/.env
ExecStart={target.binary}
Restart=on-failure
RestartSec=2
{settings}
[Install]
WantedBy=multi-user.target
""")
    run(["systemctl", "daemon-reload"])


def ensure_owner(slot):
    lock = OWNER.with_suffix(".lock")
    with lock.open("a"):
        pass
    if not OWNER.exists():
        atomic_text(OWNER, str(slot.port) + "\n")
    require(OWNER.read_text().strip() == str(slot.port), "api_worker_owner_mismatch")


def worker_lock_held():
    with OWNER.with_suffix(".lock").open("r") as descriptor:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


def process_epoch(process_id):
    try:
        fields = Path(f"/proc/{process_id}/stat").read_text().rsplit(")", 1)[1].split()
        if fields[0] != "Z":
            return fields[19]
    except (FileNotFoundError, ProcessLookupError):
        pass
    return None


def nginx_workers(run, *, shutting_only=False):
    master = pid(run, "nginx.service")
    epoch = process_epoch(master)
    require(epoch is not None, "nginx_master_missing")
    workers = {}
    path = Path(f"/proc/{master}/task/{master}/children")
    for process_id in map(int, path.read_text().split()):
        try:
            command = Path(f"/proc/{process_id}/cmdline").read_bytes()
            prefix = b"nginx: worker process is shutting down" if shutting_only else b"nginx: worker process"
            if command.startswith(prefix):
                started = process_epoch(process_id)
                if started is not None:
                    workers[str(process_id)] = started
        except (FileNotFoundError, ProcessLookupError):
            continue
    require((shutting_only or workers) and process_epoch(master) == epoch, "nginx_workers_unstable")
    return workers


def nginx_shutting_down(run):
    return bool(nginx_workers(run, shutting_only=True))


def workers_drained(workers):
    return all(process_epoch(process_id) != started for process_id, started in workers.items())


def connections_drained(run, slot):
    # nginx worker exit covers buffered client responses as well. This check
    # also covers HTTP requests to the old listener from local callers.
    rows = run(["ss", "-H", "-tn", f"sport = :{slot.port}"]).splitlines()
    return not any(row.split()[0] in {b"ESTAB", b"CLOSE-WAIT", b"SYN-RECV"} for row in rows)
