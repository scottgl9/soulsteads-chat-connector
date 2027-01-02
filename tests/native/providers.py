"""Disposable, digest-pinned services for the Matrix and Mattermost checks."""
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import time
import urllib.error
import urllib.request

# Matrix Synapse 1.167.1, Mattermost Team Edition 12.2.1, PostgreSQL 16 Alpine.
SYNAPSE = "matrixdotorg/synapse@sha256:51cd87504ab4e6816d5587f2c75f5a3f7da3af348fa74feaf5003c01906e0d2e"
MATTERMOST = "mattermost/mattermost-team-edition@sha256:a622768eb335d90f323f1be9358f62eaa642b0483daf25012bf9a9c1e0c7d956"
POSTGRES = "postgres@sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93"
MX = "http://127.0.0.1:18008/_matrix/client/v3/"
MM = "http://127.0.0.1:18065/api/v4/"
CONFIG = """
/start.py generate
cat >>/data/homeserver.yaml <<'EOF'

enable_registration: true
enable_registration_without_verification: true
rc_message:
  per_second: 100
  burst_count: 200
rc_registration:
  per_second: 10
  burst_count: 100
EOF
exec /start.py
"""


def ready(url):
    for _ in range(180):
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(0.5)
    raise TimeoutError(f"Server did not start at {url}")


def api(url, data=None, token=None, login=False):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    body = json.dumps(data).encode() if data is not None else None
    with urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=15) as response:
        return response.headers["Token"] if login else json.load(response)


def matrix():
    ready(MX + "login")
    accounts = {}
    for name in ("person", "robot", "other"):
        accounts[name] = api(MX + "register", {
            "auth": {"type": "m.login.dummy"}, "username": name,
            "password": secrets.token_urlsafe(24),
        })["access_token"]
    room = api(MX + "createRoom", {
        "name": "QA", "preset": "private_chat",
        "invite": ["@robot:qa.test", "@other:qa.test"],
    }, accounts["person"])["room_id"]
    for name in ("robot", "other"):
        api(MX + "join/" + room, {}, accounts[name])
    return dict(accounts, room=room)


def mattermost():
    ready(MM + "system/ping")
    password = secrets.token_urlsafe(20) + "X1!"
    actor = api(MM + "users", dict(email="actor@example.org", username="tester", password=password))["id"]
    admin = api(MM + "users/login", dict(login_id="tester", password=password), login=True)

    def call(path, data=None):
        return api(MM + path, data, admin)

    team = call("teams", dict(name="qa-team", display_name="QA Team", type="O"))["id"]
    channel = call(f"teams/{team}/channels/name/town-square")["id"]
    bot = call("bots", dict(username="qabot", display_name="QA Bot"))["user_id"]
    call(f"teams/{team}/members", dict(team_id=team, user_id=bot))
    call(f"channels/{channel}/members", dict(user_id=bot))
    bt = call(f"users/{bot}/tokens", dict(description="connector QA"))["token"]
    slash = call("commands", dict(team_id=team, trigger="qaping", method="P",
                 url="https://qahook:9443/slash", auto_complete=True,
                 auto_complete_desc="test native command"))["token"]
    return dict(admin=admin, actor=actor, team=team, channel=channel, bot=bot, bt=bt, slash=slash)


def provision(stack, tmp):
    network = "native-" + secrets.token_hex(5)
    sp.run(["docker", "network", "create", "--internal", network], check=True, stdout=sp.DEVNULL)
    stack.callback(sp.run, ["docker", "network", "rm", network], stdout=sp.DEVNULL, check=True)

    def start(name, image, *options, env=None, args=()):
        command = ["docker", "run", "--rm", "-d", "--network", network, "--network-alias", name,
                   "--pids-limit", "512", "--memory", "1536m", "--cpus", "2"]
        for key, value in (env or {}).items():
            command.extend(["-e", f"{key}={value}"])
        cid = sp.check_output([*command, *options, image, *args], text=True).strip()
        stack.callback(sp.run, ["docker", "rm", "-f", cid], stdout=sp.DEVNULL, check=True)

    start("db", POSTGRES, env=dict(POSTGRES_DB="qa", POSTGRES_USER="qa", POSTGRES_PASSWORD="local"))
    start("mx", SYNAPSE, "--entrypoint", "/bin/sh",
          "--tmpfs", "/data", args=["-ec", CONFIG],
          env=dict(SYNAPSE_SERVER_NAME="qa.test", SYNAPSE_REPORT_STATS="no", UID=0, GID=0))
    # Only the isolated callback service sees its private key.
    hook = tmp / "hook"
    hook.mkdir()
    sp.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=qahook", "-addext", "subjectAltName=DNS:qahook",
            "-keyout", hook / "key.pem", "-out", hook / "ca.pem"], check=True, stderr=sp.DEVNULL)
    (hook / "ca.pem").chmod(0o644)
    (tmp / "events").mkdir()
    handler = Path(__file__).with_name("callback.py")
    start("qahook", SYNAPSE, "--user", f"{os.getuid()}:{os.getgid()}",
          "-v", f"{hook}:/hook:ro", "-v", f"{tmp}/events:/events", "--entrypoint", "python", args=["-c", handler.read_text()])
    start("mm", MATTERMOST, "-v", f"{hook}/ca.pem:/qa.crt:ro",
          env=dict(SSL_CERT_FILE="/qa.crt", NO_PROXY="qahook", no_proxy="qahook",
                   MM_SQLSETTINGS_DATASOURCE="postgres://qa:local@db:5432/qa?sslmode=disable",
                   MM_SERVICESETTINGS_ENABLEBOTACCOUNTCREATION="true",
                   MM_SERVICESETTINGS_ENABLECOMMANDS="true",
                   MM_SERVICESETTINGS_ENABLEUSERACCESSTOKENS="true",
                   MM_SERVICESETTINGS_ALLOWEDUNTRUSTEDINTERNALCONNECTIONS="qahook",
                   MM_SERVICESETTINGS_SITEURL=MM.split("/api")[0],
                   MM_LOGSETTINGS_ENABLEDIAGNOSTICS="false",
                   MM_EMAILSETTINGS_SENDEMAILNOTIFICATIONS="false"))
    return network


def check():
    from run import run_cases
    tmp = Path(os.environ["NATIVE_RUN_DIR"])
    (tmp / "matrix").write_text(json.dumps(matrix()))
    (tmp / "mattermost").write_text(json.dumps(mattermost()))
    run_cases("/check", ["::native::mattermost_live", "::native::mattermost_slash",
                         "::native::matrix_live"], os.environ)


async def relay(reader, writer, host, port):
    # Keep plaintext test endpoints loopback-only in the connector.
    try:
        remote, upstream = await asyncio.open_connection(host, port)
    except OSError:
        writer.close()
        return

    async def pipe(src, dst):
        try:
            while data := await src.read(65536):
                dst.write(data)
                await dst.drain()
        finally:
            dst.close()

    await asyncio.gather(pipe(reader, upstream), pipe(remote, writer), return_exceptions=True)


async def main():
    async with (
        await asyncio.start_server(lambda r, w: relay(r, w, "mx", 8008), "127.0.0.1", 18008),
        await asyncio.start_server(lambda r, w: relay(r, w, "mm", 8065), "127.0.0.1", 18065),
    ):
        await asyncio.to_thread(check)


if __name__ == "__main__":
    import asyncio
    os.umask(0o077)
    asyncio.run(main())
