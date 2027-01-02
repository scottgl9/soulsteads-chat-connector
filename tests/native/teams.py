"""Drive Microsoft 365 Agents Playground through group, channel and personal chats."""
from contextlib import ExitStack
import os
import shutil
import sys
from urllib.parse import urlsplit
import tempfile

from playwright.sync_api import sync_playwright

from isolate import build, check_loopback, isolated
from run import BIN, start


def main():
    if sys.argv[1:2] != ["--isolated"]:
        binary = build("teams_playground", "--features", "teams,bot-http", "--test", "teams_playground")
        return isolated(__file__, binary)
    check_loopback()
    binary = sys.argv[2]
    with ExitStack() as stack:
        fixture = start(stack, 13979, binary, "--ignored", "--exact", "personal_chat_cards")
        start(stack, 56151, "node", BIN / ".bin/agentsplayground", "start", "-e",
              "http://127.0.0.1:13979/api/messages", "-c", "msteams", "-p", "56151",
              "--disable-telemetry", cwd=stack.enter_context(tempfile.TemporaryDirectory()))
        pw = stack.enter_context(sync_playwright())
        chrome = shutil.which("google-chrome") or shutil.which("chromium")
        browser = pw.chromium.launch(headless=True, executable_path=chrome, chromium_sandbox=True)
        stack.callback(browser.close)
        context = browser.new_context(viewport={"width": 1400, "height": 960}, service_workers="block")
        def restrict(route):
            url = urlsplit(route.request.url)
            if url.scheme == "http" and url.netloc == "127.0.0.1:56151":
                route.continue_()
            else:
                route.abort()
        def restrict_socket(ws):
            url = urlsplit(ws.url)
            if url.scheme == "ws" and url.netloc == "127.0.0.1:56151":
                ws.connect_to_server()
            else:
                ws.close()
        context.route("**/*", restrict)
        context.route_web_socket("**/*", restrict_socket)
        page = context.new_page()
        page.set_default_timeout(15000)
        page.goto("http://127.0.0.1:56151", wait_until="domcontentloaded")
        page.get_by_text("Personal Chat", exact=True).first.wait_for()
        box = page.get_by_role("textbox").first
        for chat, kind in (("Group Chat", "groupChat"), ("General", "channel")):
            page.get_by_text(chat, exact=True).first.click()
            box.press_sequentially("@bot")
            page.get_by_text("Test Bot", exact=True).last.click()
            page.keyboard.type(" /qaping high")
            page.keyboard.press("Enter")
            page.get_by_text(f"pong {kind}", exact=True).first.wait_for()
        page.get_by_text("Personal Chat", exact=True).first.click()
        box.press_sequentially("/qaping high")
        box.press("Enter")
        page.get_by_text("pong personal", exact=True).first.wait_for()
        for action in ("Blue", "Deny"):
            page.get_by_text(action, exact=True).last.click()
        if fixture.wait(timeout=10):
            raise RuntimeError("Teams simulator rejected the submissions")
        print("Teams mentions, personal chat reply, choice and denial passed")


if __name__ == "__main__":
    os.umask(0o077)
    main()
