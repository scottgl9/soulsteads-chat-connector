# Connect a Google Chat app

Use an HTTP Chat app with a verified endpoint. The host authenticates the
installation and supplies a short-lived app token. Users install the app in
Google Chat and pick their space.

## Test locally

Run the [provider simulators](../tests/chat_apps/README.md) or run
`cargo test --locked --features google-chat --lib native_prompt` from this
checkout. The tests cover thread boundaries, command metadata and one-use
card actions without a Google account.

## Install in a test space

1. Enable the Chat API and [configure an interactive Chat app](https://developers.google.com/workspace/chat/configure-chat-api)
   with an HTTPS endpoint. Use the Chat interaction event schema. Workspace
   add-on envelopes and incoming webhooks use other formats.
2. [Configure commands](https://developers.google.com/workspace/chat/commands)
   with stable IDs. For example, assign 17 to `/help` and 19 to a quick
   command. Keep the ID-to-operation mapping in the host.
3. Obtain an app access token using the host's Google credentials and the
   `https://www.googleapis.com/auth/chat.bot` scope. Call
   `GoogleChat::connect(&token)` once per installation. Use
   `refresh_access_token` for token rotation within the same installation.
   A new connection invalidates existing reply handles.
   Verify the new token belongs to this installation before refreshing it.
   The SDK checks syntax only and keeps existing reply and prompt bindings.
   If the account changes or its identity is uncertain, create a new connection.
4. Invite the app to a test space. Save its exact `spaces/…` name and a
   named human's `users/…` ID in the installation's [access policy](ACCESS.md).
   The main conversation and each `spaces/…/threads/…` are distinct scopes.

## Handle events

[Verify the bearer token, issuer and audience](https://developers.google.com/workspace/chat/verify-requests)
before calling `verified_event` with the decoded JSON. Acknowledge accepted
deliveries promptly. Deduplicate provider retries and do longer work on a queue.

- For `GoogleChatEvent::Message`, admit `Interaction::Text` before using
  `Chat::respond`. Replies [quote the exact source version](https://developers.google.com/workspace/chat/create-messages)
  and use `REPLY_MESSAGE_OR_FAIL` for thread replies. A thread resource on
  a root message alone does not grant thread permissions.
- For `Command { id, message }`, require a known ID and an explicit
  `Interaction::Command` grant. Treat the text as untrusted input. Slash
  commands arrive as `MESSAGE`, quick commands as `APP_COMMAND`. Replies
  go privately to the invoking user. A successful receipt requires that
  same user in the returned `privateMessageViewer.name`. Treat a missing or
  conflicting viewer as unknown delivery and never resend automatically.
  Message actions are ignored.
- Call `choices` or `approval` with the current policy. Keep the returned
  prompt. Pass a `Selection` from a card click to
  `prompt.admit(&selection, &current_policy)`. Only a matching actor,
  installation, card and context can claim it. Expire prompts in the host
  and store a durable claim before performing an effect.

Use `react` for a Unicode reaction on an ordinary source message. For
incoming approvals, [subscribe to Workspace reaction events](https://developers.google.com/workspace/events/guides/events-chat)
with resource data, and authenticate the delivery and expected subscription.
Pass the CloudEvent type and decoded data to `verified_reactions`.
Single and batched creations support ✅ and ❌ on a pending approval card.
Removed reactions and conflicting batch votes yield no decision. The API
requires the reaction resource, emoji and human identity. Fetch missing
resource data through the authenticated host if necessary.

## Show live progress

Google Chat has no standalone ephemeral typing method. The shared typing
operation returns `Unsupported`. In a threaded space or active direct chat
with [streaming preview access](https://developers.google.com/workspace/chat/stream-messages),
call `start_progress(&message, "Thinking")` for a public message after
admission. Keep the returned handle. For a `GoogleChatEvent::Stop(request)`,
stop the worker only when `progress.matches_stop(&request)` succeeds.

Call `discard_progress(&progress)` on cancellation, error or completion.
Send any final reply separately, observing Google's per-space write limits.
This helper sends a status label only. No partial answer is committed.
Set a cleanup deadline well before Google's ten-minute inactivity timeout.
Private messages and commands are excluded from this progress flow.

Confirm a threaded reply, private slash result and both buttons in the
installed client before rollout. The local simulator checks wire behavior.
