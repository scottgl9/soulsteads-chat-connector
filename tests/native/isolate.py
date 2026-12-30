"""Run the prebuilt fixtures with a fresh home, no secrets and only loopback."""
import json
import os
from pathlib import Path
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
