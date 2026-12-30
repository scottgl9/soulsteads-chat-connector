# Which chat tests count as real-client QA?

**[Chat Connector](../../README.md)**  /  [All guides](../README.md)

Run the [offline ACP agent](../TEST-HARNESS.md) behind a connector so each
client sees the same scripted inputs. Pick the kind of evidence needed before
running a test, and state it clearly in your report.

| Evidence | What it can establish |
| --- | --- |
| **Wire contract** | Account-free HTTP/WebSocket fixtures show accepted events and exact text, thread, attachment bytes or acknowledgments. |
| **Preview** | A provider-specific renderer or layout tool shows a potential appearance. It cannot prove official-client behavior. |
| **Real client** | The running client renders the message and the user completes an interaction in the intended chat or thread. Record client version, viewport, scenario and screenshots for visual assertions. |

## Choose a test environment

| Chat surface | Highest-fidelity practical setup | What to use in regular CI |
| --- | --- | --- |
| Web provider | Example-only browser test bench on Chromium; for shipped UI, a separate disposable instance of actual Agent Messaging Workspace | Chromium at narrow and desktop widths; API and isolation tests |
| Matrix | Disposable [Synapse](https://github.com/element-hq/synapse) plus official [Element Web](https://github.com/element-hq/element-web); this is evidence for Element, not every Matrix client | Signed-in local client qualification when practical; routing and file fixtures for every change |
| Mattermost | [Official local preview](https://docs.mattermost.com/deployment-guide/quick-start-evaluation/docker-preview) or a supported disposable server with its native web client | Real server smoke when available; scripted WebSocket and HTTP fixtures otherwise |
| Slack | [Slack developer sandbox](https://docs.slack.dev/tools/developer-sandboxes/) with its actual web client; [Block Kit Builder](https://docs.slack.dev/tools/#block-kit-and-block-kit-builder) previews layouts only | Signed Events/Web API fixtures and payload snapshots; keep team and thread checks |
| Discord | Install a dedicated bot in a private [Discord test server](https://docs.discord.com/developers/quick-start/getting-started#installing-your-app) and use the official client | Gateway and REST fixtures. A third-party preview or [API reimplementation](https://github.com/spacebarchat/server) does not certify rendering |
| Telegram | A dedicated test bot and official client; [Telegram's test environment](https://core.telegram.org/bots/features/#testing-your-bot) requires separately provisioned test accounts | Bot API fixtures for edits/topics/uploads, plus [TDLib entity parsing](https://core.telegram.org/tdlib/docs/classtd_1_1td__api_1_1parse_text_entities.html) as an offline formatting oracle. It does not render the client |
| WhatsApp Business | [Meta's Cloud API test sender](https://developers.facebook.com/documentation/business-messaging/whatsapp/get-started#step-3-send-and-receive-messages) and a designated receiving account in the actual client | Signed webhook and media fixtures; validate wire schemas with [Meta OpenAPI](https://github.com/meta/openapi). Neither renders the native client |

## Suggested acceptance cases

Run these checks against a disposable, authorized conversation:

| Scenario | Expected outcome |
| --- | --- |
| Top-level and native-thread events, separately | Reply stays in its intended context |
| Markdown, underscore-containing IDs and long replies | Readable formatting and intact identifiers |
| Tool status and typing | In-place updates; indicators start and stop as intended |
| Allowed and denied actions; duplicated events | Only admitted actions happen, without unexpected duplicate replies |
| Attachment round trip | Received bytes match the expected transfer and user-visible presentation |
| Approvals and cancellation | Only test providers and host configurations that expose those controls; the intended decision or cancellation is reflected |

Capture the wire result beside screenshots when results differ: a missing
format field is not a client layout bug.

Keep the account-free suite as the PR gate. Reserve hosted Slack, Discord,
Telegram, and WhatsApp smoke runs for explicitly designated test chats and
test bots. Contexts should be disposable, synthetic input only, and tokens
must stay out of screenshots, recordings, and logs.

## Run the native chat checks

Use a disposable Linux x86-64 machine with stable Rust, Python 3.11 or newer
and Docker for the server checks. Run the commands from the repository root.
The tests create synthetic accounts. No provider credentials are needed.

With Node.js 24 installed, run the four simulator tests.

```sh
npm ci --prefix tests/native --ignore-scripts --no-audit --no-fund
python3 -B tests/native/run.py simulators
```

Expect four passing tests. The suite uses Slack Mock, telegram-bot-test-server,
wamock and a local Discord REST and Gateway simulator. Slack Mock delivers a
signed dropdown selection built from the stored Block Kit message. The
Discord simulator checks the original message reference, reaction intents,
command registration and interaction acknowledgments. These tests exercise
wire behavior. They do not check hosted client rendering.

In checkouts with the Teams adapter, install Chrome or Chromium and use a
Python virtual environment for the browser driver. Run these commands after
installing the simulator dependencies above.

```sh
python3 -m pip install playwright==1.62.0
python3 -B tests/native/teams.py
```

Expect group and channel mentions, a personal chat reply, a choice and a denial in Microsoft 365 Agents
Playground. The loopback transport uses synthetic activities. Installed app
menus and Bot Framework authentication require a test tenant.

With Docker and OpenSSL installed, run the three real-server tests.

```sh
python3 -B tests/native/run.py servers
```

Expect one Synapse test and two Mattermost tests. They check main and thread
replies, selections and reaction approvals. Mattermost also calls a local
HTTPS endpoint for buttons, dropdowns and slash commands. The runner starts
the pinned servers on an isolated network and removes the containers and
temporary account data on exit. These checks use the server APIs.

## Isolation and CI

Pull requests run Linux feature checks, including the provider library tests
that cover connected defaults and explicit opt-outs. Run the full suites
manually from **Native chat checks** on a trusted revision. Install and build
dependencies before running the fixtures.

The simulator and browser runners need util-linux, iproute2 and permission to
create user and network namespaces. They start with a new home directory and
only the loopback interface. Chromium runs with its sandbox enabled. The
Playground driver restricts HTTP and WebSocket requests to the local app.
Use a compatible runner if namespace creation or sandbox startup fails.

The server suite runs the compiled test executable inside the pinned Synapse
image on the same internal Docker network as the services. It publishes no
host ports. Only the callback container receives the temporary TLS key.
