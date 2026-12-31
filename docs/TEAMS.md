# Connect Microsoft Teams

Use the `teams` feature with a host that already authenticates Microsoft
365 Agents SDK activities. The adapter handles ordinary text, targeted
reply routing, Adaptive Card submissions and individual reaction changes on
one connection. The host owns the HTTP endpoint and Microsoft credentials.

## Connect a verified turn

1. Configure the bot recipient ID and tenant ID from the installation. Use
   the Teams channel account ID for the recipient, which can differ from the
   Microsoft Entra application ID.
2. Implement `TeamsTransport::reply_to_activity` with the host's authenticated
   Connector client. Forward the conversation ID, original activity ID and
   JSON body to its reply-to-activity operation. Return the provider's
   resource ID as `Receipt.message_id`. Treat an uncertain write as
   `Error::Transport` and avoid automatic retries.
3. Call `Teams::connect(tenant_id, bot_recipient_id, transport)?` once per
   installation. Keep this instance for subsequent turns.
4. Authenticate incoming activities with the Agents SDK. Verify the token,
   audience, service URL, channel and tenant before calling
   `teams.verified_activity(&activity)?`. Never use an arbitrary request
   body as an authenticated turn or take a service endpoint from that body.
   Keep private targeted activities out of shared conversations. This
   adapter does not support sending private targeted messages.
5. Handle `TeamsEvent::Message` under the installation's current
   [access policy](ACCESS.md). A plain reply with
   `teams.reply(&message, "pong").await?` uses the original conversation
   and activity ID. Import the `Reply` trait for this call.

Use the exact Teams sender ID from `from.id`. Personal and group chats
use the conversation ID and main context. Channel turns use the Teams
channel ID. For a conversation of the form `<channel>;messageid=<root>`,
a post whose activity ID equals the root and has no parent uses the main
grant. A reply must identify that root in `replyToId` and uses a thread
grant keyed by the root activity ID. The adapter rejects ambiguous channel
turns. If the SDK issues a different activity ID for a new post, use
`verified_channel_post` only when the host independently verified that the
turn started a new post. An absent parent alone is insufficient. The adapter keeps the full conversation ID for delivery. Card submissions and
reactions target the card ID and use the original prompt’s grant. Discovery is
manual. For a saved chat reference use its canonical ID, not a deep link.

## Publish and handle commands

For each installed scope, include the output of
`teams::command_list(&catalog, "personal")?` in the bot's `commandLists`
array in the [app manifest](https://learn.microsoft.com/microsoftteams/platform/bots/how-to/create-a-bot-commands-menu).
Other supported scopes are `team` and `groupChat`. Each list accepts up to
ten entries. Publish the updated app package for command discovery.

Check delivered command text with `catalog.admit_text(&message, &policy, None)`.
A leading bot mention is stripped only if the matching mention entity
identifies this bot. Command text alone cannot prove how it was entered.
A separate `Interaction::Command` grant is required.

## Handle native choices and approvals

- `teams.choices(&message, "Pick one", &["Blue", "Red"], &policy).await?`
  posts up to five buttons and returns a pending prompt. Indexes start at zero.
- `teams.approval(&message, "Run the job?", &policy).await?` requires an
  approval grant. The card offers Approve and Deny and explains that adding
  a like to this exact card also means approve.
- Store the prompt by installation, conversation and `prompt.message_id()`.
  For a submit or reaction, find it by the event's `target()`. Call
  `prompt.admit(&event, &policy)` immediately before claiming the action.
  A removed reaction, another actor or a revoked grant yields no decision.
- Expire prompts and deduplicate event IDs. Atomically claim each pending
  action once across buttons and reactions. Discard live handles when the
  connector restarts. No action executes inside the adapter.

## Verify the connection

Run `cargo test --locked --features teams --test teams`. For a local UI
check, use Microsoft 365 Agents Playground with a disposable bot and synthetic
accounts. Enter a registered command, check its exact reply and click both a
choice and an approval on separate prompts. The playground does not load
the Teams app manifest. Verify menu discovery on a tenant with the package
installed before rollout.
