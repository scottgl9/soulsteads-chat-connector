"""Run ignored connector tests only against disposable loopback providers."""
import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import socket
import subprocess as sp
import tempfile
import time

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["simulators", "servers"])
    args = parser.parse_args()
    servers = args.suite == "servers"
    features = SERVERS if servers else SIMULATORS
    command = ["cargo", "test", "--locked", "--lib", "--features", ",".join(features)]
    sp.run([*command, "--no-run"], cwd=ROOT, check=True)
    with tempfile.TemporaryDirectory(prefix="chat-qa-") as tmp, ExitStack() as stack:
        os.environ["NATIVE_RUN_DIR"] = tmp
        if servers:
            from providers import provision
            provision(stack, Path(tmp))
        else:
            simulators(stack)
        # Run exact test names and reject a missing or accidentally unignored test.
        names = ["mattermost_live", "mattermost_slash", "matrix_live"] if servers else [
            "sim_" + name for name in SIMULATORS]
        tests = ["::native::" + name for name in names]
        result = sp.run([*command, "--", "--ignored", "--test-threads=1", *tests],
                        cwd=ROOT, timeout=180, stdout=sp.PIPE, text=True)
        print(result.stdout, flush=True)
        result.check_returncode()
        for name in tests:
            if f"{name} ... ok" not in result.stdout:
                raise RuntimeError(f"Missing test result for {name}")


if __name__ == "__main__":
    os.umask(0o077)
    os.environ.update(CARGO_TERM_COLOR="never", NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost")
    main()
