"""Run ignored connector tests only against disposable loopback providers."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import socket
import subprocess as sp
import tempfile
import time
import sys

from isolate import build, check_loopback, isolated

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SIMULATORS = ["discord", "slack", "telegram", "whatsapp"]
SERVERS = ["matrix", "mattermost"]
BIN = HERE / "node_modules"
BUN = BIN / "@oven/bun-linux-x64/bin/bun"


def available(port):
    with socket.socket() as sock:
        return sock.connect_ex(("127.0.0.1", port)) == 0


def stop(process):
    process.terminate()
    try:
        process.wait(timeout=5)
    except sp.TimeoutExpired:
        process.kill()
        process.wait()


def start(stack, port, *command, cwd=HERE):
    if available(port):
        raise RuntimeError(f"Loopback port {port} is already occupied")
    process = sp.Popen(command, cwd=cwd, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    stack.callback(stop, process)
    for _ in range(150):
        if process.poll() is not None:
            break
        if available(port):
            return process
        time.sleep(0.1)
    raise RuntimeError(f"{Path(command[0]).name} failed to start on port {port}")


def simulators(stack):
    for port in [14041, 14042]:
        if available(port):
            raise RuntimeError(f"Loopback port {port} is occupied")
    start(stack, 14043, "node", "webhook.mjs")
    start(stack, 14045, BUN, "slack.ts")
    start(stack, 14044, BUN, "discord.ts")
    start(stack, 4004, "node", BIN / ".bin/wamock", "start", "--quiet",
          "--app-secret", "local-synthetic-secret", "--phone-number-id", "8888888",
          "--waba-id", "7777777", "--verify-token", "wamock-verify-token",
          "--webhook-url", "http://127.0.0.1:14043/wa")


def run_cases(binary, tests, env):
    result = sp.run([binary, "--ignored", "--test-threads=1", *tests],
                    cwd=ROOT, timeout=180, stdout=sp.PIPE, text=True, env=env)
    print(result.stdout, flush=True)
    result.check_returncode()
    for name in tests:
        if f"{name} ... ok" not in result.stdout:
            raise RuntimeError(f"Missing test result for {name}")


def main():
    if sys.argv[1:2] == ["--isolated"]:
        check_loopback()
        with ExitStack() as stack:
            simulators(stack)
            run_cases(sys.argv[2], ["::native::sim_" + name for name in SIMULATORS], os.environ)
        return

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["simulators", "servers"])
    servers = parser.parse_args().suite == "servers"
    features = SERVERS if servers else SIMULATORS
    binary = build("soulsteads_chat_connector", "--lib", "--features", ",".join(features))
    if not servers:
        return isolated(__file__, binary)

    from providers import provision, SYNAPSE
    with tempfile.TemporaryDirectory(prefix="chat-qa-") as tmp, ExitStack() as stack:
        network = provision(stack, Path(tmp))
        mounts = []
        for script in ("run.py", "isolate.py", "providers.py"):
            mounts.extend(["-v", f"{HERE / script}:/tests/native/{script}:ro"])
        sp.run(["docker", "run", "--rm", "--network", network, "--cap-drop=ALL",
                "--pids-limit", "256", "--memory", "1g", "--cpus", "2",
                "--user", f"{os.getuid()}:{os.getgid()}", "--tmpfs", "/qa:mode=1777",
                "-e", "HOME=/qa", "-e", "NATIVE_RUN_DIR=/qa",
                "-v", f"{tmp}/events:/qa/hook:ro", "-v", f"{binary}:/check:ro",
                *mounts, "--entrypoint", "python", SYNAPSE,
                "-B", "/tests/native/providers.py"], check=True)


if __name__ == "__main__":
    os.umask(0o077)
    os.environ.update(NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost")
    main()
