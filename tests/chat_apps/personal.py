"""Stateful local iLink self-binding, polling and delivery simulator."""
import base64
import io
import re
import secrets
from urllib.parse import parse_qs

from cairosvg import svg2png
from PIL import Image
from zxingcpp import read_barcode


OWNER = "owner@im.wechat"
BOT = "example@im.bot"


def message(n, text):
    return dict(message_id=str(10**19 + n), from_user_id=OWNER, to_user_id=BOT,
                context_token=f"context-{n}", message_type=1, message_state=2,
                item_list=[dict(type=1, text_item={"text": text})])


class Personal:
    def __init__(self):
        self.qr = "https://example.invalid/scan/" + secrets.token_hex(8)
        self.code = "+qr&session="
        self.scanned = False
        self.step = self.polls = 0
        self.sent = set()
        self.typing = []
        self.picks = []

    def scan(self, payload):
        # Reconstruct the pixels of a light-on-dark terminal with two rows per glyph.
        lines = payload["terminal"].splitlines()
        grid = Image.new("L", (len(lines[0]), 2 * len(lines)))
        for y, line in enumerate(lines):
            for x, char in enumerate(line):
                grid.putpixel((x, 2 * y), 255 if char in "▀█" else 0)
                grid.putpixel((x, 2 * y + 1), 255 if char in "▄█" else 0)
        enlarged = grid.resize((grid.width * 6, grid.height * 6), Image.Resampling.NEAREST)
        assert read_barcode(enlarged).text == self.qr
        image = Image.open(io.BytesIO(svg2png(bytestring=payload["svg"].encode()))).convert("RGB")
        assert read_barcode(image).text == self.qr
        self.scanned = True
        return {}

    def status(self, path, headers):
        assert self.scanned and path.path == "/ilink/bot/get_qrcode_status"
        assert headers["iLink-App-Id"] == "bot"
        for key in ("Authorization", "AuthorizationType", "X-WECHAT-UIN"):
            assert key not in headers
        expected = {"qrcode": [self.code]}
        if self.step == 2:
            expected["verify_code"] = ["012345"]
        assert parse_qs(path.query) == expected
        self.step += 1
        if self.step == 4:
            return dict(status="confirmed", ilink_bot_id=BOT, ilink_user_id=OWNER,
                        bot_token="local", baseurl="https://ilinkai.weixin.qq.com")
        return {"status": ["scaned", "confirmed_but_need_verifycode", "scaned"][self.step - 1]}

    def post(self, path, headers, body):
        assert headers["iLink-App-Id"] == "bot"
        assert int(headers["iLink-App-ClientVersion"]) == 0x030001
        assert headers["AuthorizationType"] == "ilink_bot_token"
        assert 0 <= int(base64.b64decode(headers["X-WECHAT-UIN"], validate=True)) < 2**32
        if path.path == "/ilink/bot/get_bot_qrcode":
            assert parse_qs(path.query) == {"bot_type": ["3"]}
            assert "Authorization" not in headers and body == {"local_token_list": []}
            return {"qrcode": self.code, "qrcode_img_content": self.qr}
        assert self.step == 4 and headers["Authorization"] == "Bearer local"
        assert body.pop("base_info")["channel_version"].startswith("3.0.1/soulsteads-")
        if path.path == "/ilink/bot/getupdates":
            assert body == {"get_updates_buf": f"checkpoint-{self.polls}" if self.polls else ""}
            if self.polls:
                rows = [message(self.polls + 2, self.picks.pop())]
            else:
                rows = [message(1, "ping"), message(2, "/help reports"),
                        dict(message(3, "echo"), message_type=2),
                        dict(message(4, "group"), group_id="family")]
            self.polls += 1
            return dict(ret=0, msgs=rows, get_updates_buf=f"checkpoint-{self.polls}")
        if path.path == "/ilink/bot/getconfig":
            assert body == {"ilink_user_id": OWNER, "context_token": "context-1"}
            return dict(ret=0, typing_ticket="ticket")
        if path.path == "/ilink/bot/sendtyping":
            self.typing.append(body.pop("status"))
            assert body == {"ilink_user_id": OWNER, "typing_ticket": "ticket"}
        else:
            assert path.path == "/ilink/bot/sendmessage"
            msg = body["msg"]
            assert msg["to_user_id"] == OWNER and msg["from_user_id"] == ""
            assert msg["message_state"] == 2 and msg["message_type"] == 2
            assert msg["client_id"] and msg["client_id"] not in self.sent
            self.sent.add(msg["client_id"])
            item, = msg["item_list"]
            assert item["type"] == 1
            text = item["text_item"]["text"]
            if len(self.sent) == 1:
                assert text == "> ping\n\npong" and msg["context_token"] == "context-1"
            else:
                assert msg["context_token"] == "context-2"
                code = re.search(r"!pick ([a-f0-9]{8}) ", text)[1]
                number = 1 if len(self.sent) == 3 else 2
                label = ["Blue", "Approve once", "Deny"][len(self.sent) - 2]
                assert f"{number}. {label}" in text.splitlines()
                self.picks.append(f"!pick {code} {number}")
        return dict(ret=0)
