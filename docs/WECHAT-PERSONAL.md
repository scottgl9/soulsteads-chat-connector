# Pair personal WeChat

Use the `wechat-personal` feature for a direct conversation between an eligible
WeChat user and their ClawBot. The user scans a QR code and confirms on the
phone. No API key, public callback or Official Account is needed.

This integration uses [Tencent's iLink protocol](https://github.com/Tencent/openclaw-weixin/blob/main/docs/protocol.md)
for the account owner's own bot. It cannot read unrelated conversations,
impersonate the user, join groups or send messages to arbitrary contacts.
For customer-service messaging see [WeChat Official Accounts](WECHAT.md).

## Try one reply

Run the [local simulator](../tests/chat_apps/README.md) first. It uses
synthetic credentials and scans both QR formats.

For a real installation, use a dedicated eligible account and a private Linux
terminal with light text on a dark background. The example uses
`systemd-ask-password` if WeChat requests digits. From the source checkout run

```sh
cargo run --locked --example wechat_personal --features wechat-personal
```

Scan the code in WeChat and confirm the binding. If prompted, enter the
digits shown on the phone. Send `/ping` to the paired ClawBot. Look for
a quoted excerpt and `pong` on your phone. An API acknowledgement alone
doesn't establish delivery.

The example exits after one reply or a five-minute timeout. It stores no
credentials. Pairing creates a real binding that may outlive the process.
Remove the test binding in the WeChat ClawBot settings when finished.

## Integrate in your host

1. Start `Pairing::begin().await` and display `qr_svg()` in the initiating
   user's authenticated UI. Keep the QR private. Poll with `poll(None)`.
   On `Status::PinRequired`, prompt securely and pass the digits as a string
   to the next poll. Preserve leading zeros. On expiry, offer a fresh scan.
   For `AlreadyBound`, restore the existing record or have the owner unbind.
   On restart, restore only a trusted record saved together after pairing.
   The SDK validates the record format. The host verifies that the account,
   owner, and token belong to the same installation.
2. On `Connected(bot)`, store `bot_id()`, `owner_id()`, `base_url()` and
   `token_for_storage()` together in a private credential store. Show the
   owner which connection they are enabling before granting access. Call
   `PersonalWeChat::restore` with those four values on restart. A fresh
   instance invalidates old reply and prompt handles.
3. Run one poller per binding. Start with `bot.poll("")` or its saved
   checkpoint. Save the inbox and `next_cursor` atomically. Deduplicate
   on installation and event ID before effects. Inspect `skipped` for bot
   echoes, other senders, group traffic, unsupported content or incomplete
   messages. Only direct text with a valid reply context is delivered.
4. Use `Provider::WeChatPersonal`, `ContextScope::Main` and the owner's
   exact `@im.wechat` ID as both sender and conversation. Grant text,
   commands and approvals separately. Route typed slash commands through
   `CommandCatalog::admit_text`. Never execute a command from quoted text.
5. After admission, use `Chat::indicate_typing`, `cancel_typing` and
   `Chat::respond_quoted`. The reply uses the original context token and
   a literal source excerpt. The receipt holds a client correlation ID.
   On ambiguous results reconcile before resending. On authentication
   failure stop polling and ask the owner to reconnect.

## Offer choices and approvals

iLink provides typing and text delivery. It has no native command picker,
button callbacks or emoji reaction events in this protocol. Use `choices`
or `approval` to send a numbered menu. For example, a user can send
`!pick a1b2c3d4 2` for the second option on that prompt. Keep each
`PersonalPrompt` until a short host-defined deadline. Pass the reply and
current policy to `prompt.admit`. A valid choice consumes the prompt once.
Persist the claim before performing work. Discard expired or unmatched
control messages. Media transfer and third-party account binding are outside
this adapter.
