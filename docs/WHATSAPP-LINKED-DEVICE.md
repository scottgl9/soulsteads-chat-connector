# WhatsApp linked-device adapter

The opt-in Rust feature `whatsapp-linked-device` is separate from
`whatsapp`, the [official WhatsApp Business Cloud API](WHATSAPP.md).
It wraps the native linked-device SDK used by Agent Messaging, not a
business token or webhook. `LinkedDevice::prepare_with_messages` adds incoming
text and a reply handle for the source message. The handle supports text,
editing a sent message in that conversation, and image/document uploads.
The host decides which senders to admit and what messages to send.

## Connect with native replies and reactions

Use `LinkedDevice::prepare_native(directory, pairing, receive, react)` to
receive text and live reactions together. Use `Reply::quoted_text` to reply to
one message, `Reply::react` to react to it, and an empty emoji to remove your
reaction. The original `prepare_with_interactions` only delivers self-chat
reactions. The native path also accepts incoming direct-chat reactions and
group reactions with a verified local target participant. An empty reaction
means removal. Reject it as an approval.

Match the full `Reply::sender_address()`, canonical chat and target ID to a
live, authorized prompt before claiming it once. The short-lived duplicate
cache cannot replace persistent host replay checks. For personal accounts,
`Reply::command_menu` sends a quoted text list. Parse slash text with
`CommandCatalog::parse` and check access before dispatch. Business Cloud
command suggestions and interactive buttons require the separate Cloud API.

## Prepare private storage

The host application must explicitly select an exclusively assigned
private authentication directory (owned mode 0700 on a supported Unix host,
with no symbolic links in its path). Every physical ancestor must belong to
root or the current effective user, with group and other writes blocked.
A root-owned sticky temporary ancestor such as `/tmp` is allowed: sticky
entry ownership protects the next checked trusted entry from replacement
by an unrelated unprivileged user. A group/world-writable ordinary ancestor,
or an ancestor owned by another unprivileged account, is refused before
SQLite opens the pathname.

The connector prepares `whatsapp.db` there and checks its sidecars. This is
not isolation from the same UID or root, nor an advisory lock or a
descriptor-bound SDK open. The host must exclusively assign the directory
to one instance and keep the pathname and all trusted ancestors stable.
The host is responsible for access policy, the user's approval to link
their device, state protection, and stopping the session before moving or
changing its authentication state.

Preparation is local and does not establish a connection. Calling
`LinkedDevice::run` explicitly starts the native SDK. It may produce a
short-lived `PairingQr` event; the host must keep the SVG private and ask
the authorized owner to complete pairing in WhatsApp. Do not log, publish,
or transmit the QR to ordinary chat. No pairing-code login is exposed by
this API. If the host requests shutdown, the SDK disconnects and flushes
its state. Before reporting `Health::Stopped`, the connector cancels pending
pairing, message and reaction callbacks and waits for their futures to drop.
The host owns any tasks it starts independently inside those callbacks.
Health means the local SDK reports both connected and logged
in; neither having a database nor generating a QR establishes a login.

This source preview is not a replacement for the existing Cloud API.
The synthetic tests exercise local database open/reopen, QR rendering,
private state validation, and a loopback WebSocket initial SDK handshake
and shutdown. They do not perform a real WhatsApp login, deliver a
message on a live account, or qualify a complete live linked-device session.
