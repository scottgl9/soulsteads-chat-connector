"""Build first, then exercise three stateful HTTP simulators with loopback only."""
import base64
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit
from xml.etree import ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
SPACE = "spaces/A"
THREAD = SPACE + "/threads/t"
USER = {"name": "users/7", "type": "HUMAN"}
TIME = "2026-02-01T12:00:00Z"
SOURCE = SPACE + "/messages/t.t"
SCOPES = ["google_chat", "wechat", "personal"]


def launch():
    output = subprocess.check_output([
        "cargo", "test", "--locked", "--lib", "--features", "google-chat,wechat,wechat-personal",
        "--no-run", "--message-format=json",
    ], cwd=ROOT, text=True)
    binary, = [row["executable"] for row in map(json.loads, output.splitlines())
               if row.get("executable") and row["target"]["name"] == "soulsteads_chat_connector"]
    with tempfile.TemporaryDirectory() as home:
        subprocess.run([
            "unshare", "--user", "--map-current-user", "--net", "--keep-caps", "sh", "-ec",
            'ip link set lo up; exec "$@"', "chat-sim", sys.executable, "-B",
            str(Path(__file__).resolve()), binary,
        ], env={"PATH": os.environ["PATH"], "HOME": home, "TMPDIR": home},
            check=True, timeout=60)


def validate(schema, data):
    """Check fields, nested resource types and enums against Google's bundled discovery doc."""
    if "$ref" in schema:
        schema = discovery["schemas"][schema["$ref"]]
    kind = schema["type"]
    if kind == "object":
        assert isinstance(data, dict)
        for name, value in data.items():
            field = schema.get("properties", {}).get(name, schema.get("additionalProperties"))
            assert field, name
            validate(field, value)
    elif kind == "array":
        assert isinstance(data, list)
        for item in data:
            validate(schema["items"], item)
    else:
        assert type(data) is {"integer": int, "string": str, "boolean": bool}[kind]
        if "enum" in schema:
            assert data in schema["enum"]


class Chat:
    def __init__(self):
        self.sent = []
        self.reacted = False
        self.stream = None
        self.discarded = False

    def post(self, path, body):
        methods = discovery["resources"]["spaces"]["resources"]["messages"]
        if path.path == "/v1/" + SPACE + "/streamMessages":
            assert body == {"referencedMessage": SOURCE, "progressText": "Thinking"}
            assert self.stream is None
            self.stream = SPACE + "/streamMessages/progress"
            return dict(body, name=self.stream, nextChunkToken="local")
        if path.path.endswith("/reactions"):
            method = methods["resources"]["reactions"]["methods"]["create"]
            assert path.path == "/" + method["path"].replace("{+parent}", SOURCE)
            validate(method["request"], body)
            assert body == {"emoji": {"unicode": "👍"}}
            self.reacted = True
            return dict(body, name=SOURCE + "/reactions/added")
        method = methods["methods"]["create"]
        assert path.path == "/" + method["path"].replace("{+parent}", SPACE)
        validate(method["request"], body)
        if body.get("text") == "private":
            assert body["privateMessageViewer"]["name"] == USER["name"]
            assert "quotedMessageMetadata" not in body and not path.query
        else:
            assert parse_qs(path.query) == {"messageReplyOption": ["REPLY_MESSAGE_OR_FAIL"]}
            assert body["thread"] == {"name": THREAD}
            assert body["quotedMessageMetadata"] == {"name": SOURCE, "lastUpdateTime": TIME}
        result = dict(body, name=SPACE + "/messages/t." + str(len(self.sent) + 1),
                      threadReply="thread" in body, sender={"name": "users/42", "type": "BOT"})
        self.sent.append(result)
        return result

    def event(self, kind):
        event = dict(space={"name": SPACE}, user=USER, eventTime=TIME)
        if kind == "google_stop":
            assert self.stream and not self.discarded
            return dict(event, type="SYSTEM_COMMAND", user={"name": USER["name"]},
                        systemCommandMetadata={"cancelStream": {"streamMessage": self.stream}})
        if kind == "google_reaction":
            data = {"reaction": {"name": self.sent[-1]["name"] + "/reactions/approval",
                                 "user": USER, "emoji": {"unicode": "✅"}}}
            validate({"$ref": "ReactionCreatedEventData"}, data)
            return data
        if kind == "google_choice":
            card = self.sent[-1]
            widgets = card["cardsV2"][0]["card"]["sections"][0]["widgets"]
            action = widgets[1]["buttonList"]["buttons"][1]["onClick"]["action"]
            params = {pair["key"]: pair["value"] for pair in action["parameters"]}
            event.update(type="CARD_CLICKED", message=card,
                         common=dict(invokedFunction=action["function"], parameters=params))
        elif kind == "quick":
            event.update(type="APP_COMMAND",
                         appCommandMetadata={"appCommandId": 19, "appCommandType": "QUICK_COMMAND"})
        else:
            assert kind in ("google", "slash")
            message = dict(name=SOURCE, sender=USER, createTime=TIME, text="ping")
            if kind == "slash":
                message.update(slashCommand={"commandId": "17"}, text="/help")
            else:
                message.update(thread={"name": THREAD}, threadReply=True)
            event.update(type="MESSAGE", message=message)
        validate({"$ref": "DeprecatedEvent"}, event)
        return event


class OfficialAccount:
    def __init__(self):
        from wechatpy.crypto import WeChatCrypto
        key = base64.b64encode(secrets.token_bytes(32)).decode().rstrip("=")
        self.sdk = WeChatCrypto("simulator", key, "wx-test")
        self.counter = 0
        self.calls = []

    def post(self, path, body):
        assert parse_qs(path.query) == {"access_token": ["local"]}
        if path.path == "/cgi-bin/menu/create":
            self.command, = body["button"]
            assert self.command["type"] == "click" and self.command["name"] == "help"
            self.calls.append("install")
        else:
            assert body["touser"] == "o7"
            if path.path == "/cgi-bin/message/custom/typing":
                self.calls.append(body["command"])
            else:
                assert path.path == "/cgi-bin/message/custom/send"
                self.calls.append(body["msgtype"])
                if body["msgtype"] == "msgmenu":
                    self.buttons = body["msgmenu"]["list"]
                    assert len({item["id"] for item in self.buttons}) == len(self.buttons)
                else:
                    assert body["text"]["content"] == "> ping\n\npong"
        return {"errcode": 0, "errmsg": "ok"}

    def event(self, kind):
        from wechatpy import parse_message
        self.counter += 1
        fields = dict(FromUserName="o7", ToUserName="gh_acct", CreateTime="1770000000")
        if kind == "wechat_command":
            fields.update(MsgType="event", Event="CLICK", EventKey=self.command["key"])
        else:
            fields.update(MsgType="text", MsgId=str(9876543210123456000 + self.counter), Content="ping")
            if kind == "wechat_slash":
                fields.update(Content="/help reports")
            elif kind != "wechat":
                item = self.buttons[0 if kind == "wechat_approve" else 1]
                fields.update(Content=item["content"], bizmsgmenuid=item["id"])
        root = ET.Element("xml")
        for key, value in fields.items():
            ET.SubElement(root, key).text = value
        nonce = secrets.token_hex(8)
        encrypted = self.sdk.encrypt_message(ET.tostring(root, encoding="unicode"), nonce, fields["CreateTime"])
        signature = ET.fromstring(encrypted).findtext("MsgSignature")
        xml = self.sdk.decrypt_message(encrypted, signature, fields["CreateTime"], nonce)
        message = parse_message(xml)
        assert message.source == "o7" and message.target == "gh_acct"
        return message._data


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, data):
        payload = json.dumps(data).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        if self.path.startswith("/ilink/"):
            self.respond(personal.status(urlsplit(self.path), self.headers))
            return
        assert self.path.startswith("/event/")
        kind = self.path.split("/")[-1]
        app = wechat if kind.startswith("wechat") else google
        self.respond(app.event(kind))

    def do_DELETE(self):
        assert self.headers["Authorization"] == "Bearer local"
        assert self.path == "/v1/" + google.stream and not google.discarded
        google.discarded = True
        self.respond({})

    def do_POST(self):
        path = urlsplit(self.path)
        payload = self.rfile.read(int(self.headers["Content-Length"]))
        if path.path == "/scan":
            self.respond(personal.scan(json.loads(payload)))
            return
        body = json.loads(payload)
        if path.path.startswith("/ilink/"):
            self.respond(personal.post(path, self.headers, body))
            return
        if path.path.startswith("/v1/"):
            assert self.headers["Authorization"] == "Bearer local"
            self.respond(google.post(path, body))
        else:
            self.respond(wechat.post(path, body))


if __name__ == "__main__":
    if len(sys.argv) == 1:
        launch()
        sys.exit()
    if not __debug__ or {name for _, name in socket.if_nameindex()} != {"lo"}:
        raise RuntimeError("Requires assertions and a loopback-only namespace")
    from googleapiclient.discovery_cache import get_static_doc
    discovery = json.loads(get_static_doc("chat", "v1"))
    from personal import Personal
    google, wechat, personal = Chat(), OfficialAccount(), Personal()
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        output = subprocess.run(
            [sys.argv[1], "--ignored", "--test-threads=1", *["::simulate_" + s for s in SCOPES]],
            env={"CHAT_SIM_PORT": str(server.server_port)}, stdout=subprocess.PIPE,
            text=True, timeout=45)
        print(output.stdout)
        output.check_returncode()
        for scope in SCOPES:
            assert f"::simulate_{scope} ... ok" in output.stdout
        assert google.reacted and google.discarded and len(google.sent) == 6
        assert wechat.calls == ["Typing", "CancelTyping", "text", "install", "msgmenu", "msgmenu", "msgmenu"]
        assert personal.typing == [1, 2] and len(personal.sent) == 4
        assert personal.polls == 4 and not personal.picks
        print("Personal WeChat QR, PIN, polling, typing, replies and decisions passed")
        print("Google Chat API revision", discovery["revision"], "and WeChat encrypted callbacks passed")
