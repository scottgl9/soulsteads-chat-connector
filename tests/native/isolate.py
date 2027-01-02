"""Run the prebuilt fixtures with a fresh home, no secrets and only loopback."""
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess as sp
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]


def build(target, *flags):
    output = sp.check_output([
        "cargo", "test", "--locked", *flags, "--no-run", "--message-format=json",
    ], cwd=ROOT, text=True)
    for row in map(json.loads, output.splitlines()):
        if row.get("executable") and row["target"]["name"] == target:
            return row["executable"]
    raise RuntimeError(f"No test executable for {target}")


def isolated(script, binary):
    # On GitHub Ubuntu, systemd provisions the network and drops privileges
    # before the fixture starts. Never change host namespace or sandbox policy.
    if os.environ.get("CHAT_FIXTURE_SYSTEMD") == "1":
        node = Path(shutil.which("node") or "node").resolve()
        if os.getuid() == 0 or not node.is_file():
            raise RuntimeError("Run as the ordinary runner user with Node installed")
        sp.run([
            "sudo", "-n", "systemd-run", "--quiet", "--wait", "--pipe", "--collect",
            f"--uid={os.getuid()}", f"--gid={os.getgid()}", "--property=PrivateNetwork=yes",
            "--property=PrivateTmp=yes", "--property=NoNewPrivileges=yes",
            "--property=ProtectSystem=strict", "--property=CapabilityBoundingSet=",
            "--property=RuntimeMaxSec=240", "--property=KillMode=control-group",
            "/usr/bin/env", "-i", "HOME=/tmp", "TMPDIR=/tmp", "NATIVE_RUN_DIR=/tmp",
            "NO_PROXY=127.0.0.1,localhost", f"PATH={node.parent}:/usr/bin:/bin",
            sys.executable, "-B", str(Path(script).resolve()), "--isolated", binary,
        ], check=True, timeout=270)
        return

    # Do not inherit host credentials, browser profiles or proxy settings.
    with tempfile.TemporaryDirectory(prefix="chat-fixture-") as tmp:
        env = {"HOME": tmp, "NATIVE_RUN_DIR": tmp, "PATH": os.environ["PATH"],
               "NO_PROXY": "127.0.0.1,localhost", "TMPDIR": tmp}
        sp.run([
            "unshare", "--user", "--map-current-user", "--net", "--keep-caps",
            "sh", "-ec", 'ip link set lo up; exec "$@"', "chat-fixture",
            sys.executable, "-B", script, "--isolated", binary,
        ], env=env, check=True, timeout=240)


def check_loopback():
    if {name for _, name in socket.if_nameindex()} != {"lo"}:
        raise RuntimeError("The fixture requires a loopback-only namespace")
