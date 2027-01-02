# Simulate Google Chat and WeChat

Run from the repository root on disposable Linux with Python 3.12, Rust,
libcairo2, util-linux, iproute2 and permission to create user and network namespaces.

```sh
python3.12 -m venv /tmp/chat-sim
/tmp/chat-sim/bin/python -m pip install --only-binary=:all: -r tests/chat_apps/requirements.txt
/tmp/chat-sim/bin/python -B tests/chat_apps/simulate.py
```

Expect three passing ignored Rust tests and a Google API revision. The runner
builds the connector and then runs an HTTP server and the actual Rust test
binary in a loopback-only namespace with a temporary home. No credentials
or external network are needed during simulation.

- The Google simulator checks REST request bodies against the discovery
  document bundled with Google's Python client. It stores sent cards and
  builds clicks from those buttons. It checks quotes, thread routing, private
  slash and quick command replies, Unicode reactions and approval decisions.
  The preview progress and Stop exchanges use explicit wire assertions based
  on Google's [streaming guide](https://developers.google.com/workspace/chat/stream-messages).
  These endpoints are absent from the pinned discovery document.
- The Official Account simulator uses wechatpy to encrypt, verify, decrypt
  and parse synthetic XML. It constructs click events from the posted menu
  and sends the option IDs returned by the customer-service menus. It checks
  typed slash arguments, typing and cancellation as well.
- The personal WeChat simulator uses ZXing to decode both the SVG and terminal
  QR codes. It checks the iLink binding and PIN sequence, restores credentials,
  validates polling cursors, verifies context-bound replies and typing, and
  responds to the actual numbered choices and approvals.
- All three are local protocol simulators. Live token issuance, hosted callback
  verification, app review, account eligibility and client rendering need
  separate checks with dedicated test installations.
