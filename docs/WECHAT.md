# Connect a WeChat Official Account

Use a service account with permission to send customer-service messages.
For ClawBot QR pairing see [personal WeChat](WECHAT-PERSONAL.md).
Group chat and WeCom are outside this adapter.

## Test locally

Run the [provider simulators](../tests/chat_apps/README.md) to exercise
encrypted XML callbacks and menu clicks. For Rust-only tests run
`cargo test --locked --features wechat --lib native_prompt`.

## Connect the account

1. Configure the [Official Account](https://developers.weixin.qq.com/doc/offiaccount/Basic_Information/Access_Overview.html)
   server URL, verification token and encryption key in the operator's console.
   Use safe mode. Keep secrets and access-token URLs out of logs.
2. Have the host handle the verification challenge and use the provider SDK
   to check the message signature, timestamp, nonce, decrypted AppID and
   installation. Use a bounded XML decoder with external entities disabled.
   Reject duplicate fields. Never pass unverified public request data to
   `verified_event`.
3. Call `WeChat::connect(original_id, &access_token)` once per installation.
   Use the original account ID from `ToUserName`, such as `gh_example`.
   Refresh the short-lived token with `refresh_access_token` for that same
   installation. The host owns token acquisition and rotation.
   Verify the new token belongs to this installation before refreshing it.
   The SDK checks syntax only and keeps existing reply and prompt bindings.
   If the account changes or its identity is uncertain, create a new connection.
4. Preserve the SDK's flat XML field names in a JSON object. Keep `MsgId`
   as a string or unsigned integer to avoid losing precision. Pass this object
   and the host command catalog to `verified_event`. Return the required
   acknowledgement promptly and deduplicate retries before processing work.

## Test a conversation

Send a message from an authorized follower. The conversation and sender
are the follower's OpenID within this account. Require an exact access rule
in `ContextScope::Main`. Use `Chat::respond` for plain text or
`Chat::respond_quoted` for a short excerpt. The customer-service API
acknowledges a successful send without a provider message ID, so its
`Receipt.message_id` is empty. Do not use that value as a deduplication key.
The API enforces a customer-service window and quotas. A rejected send
does not trigger an alternative delivery.

- For slash text, use `CommandCatalog::admit_text` with the current policy.
  For a [custom menu](https://developers.weixin.qq.com/doc/offiaccount/Custom_Menus/Creating_Custom-Defined_Menu.html),
  use `click` buttons with keys such as `soulsteads.help`. Only registered
  names produce a `WeChatEvent::Command`. Require the same command grant.
- `replace_command_menu` publishes one to three top-level buttons using
  command names up to 16 bytes. **It replaces the entire default menu.**
  Call it only during an intentional installation or update. Connecting
  leaves existing account menus alone.
- Use `choices` and `approval` to send
  [customer-service menus](https://developers.weixin.qq.com/doc/offiaccount/Message_Management/Service_Center_messages.html#7).
  Keep the returned prompt. Preserve `bizmsgmenuid` on inbound text.
  A click is a selection, even if its displayed text resembles a command.
  Pass it to `prompt.admit(&selection, &current_policy)`. Grant commands
  and approvals separately. Expire prompts and persist a one-time claim
  before executing any action.

Call `Chat::indicate_typing` after admission. Use `cancel_typing` if work
stops before a reply. Account eligibility and timing limits apply.

The adapter does not
synthesize native reaction events, thread IDs or a slash-command picker.
Confirm actual account eligibility, menu rendering and delivery on a test phone.
