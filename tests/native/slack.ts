import { SlackMock } from "@desplega.ai/slack-mock";
import { blockActionsPayload } from "./node_modules/@desplega.ai/slack-mock/src/events.ts";

const slack = await SlackMock.start({
  port: 14041,
  echoBotMessages: false,
  httpDelivery: {
    eventsUrl: "http://127.0.0.1:14043/slack",
    signingSecret: "mock-signing-secret",
  },
});

// The simulator exposes button clicks only. Derive the select action from the
// stored Block Kit message and use its normal HTTP signing and delivery paths.
Bun.serve({
  hostname: "127.0.0.1",
  port: 14045,
  async fetch(request) {
    const { ts, reply } = await request.json();
    const channel = slack.channel("general");
    const message = slack.store.findMessage(channel.id, ts);
    const block = message.blocks.find((b) => b.type === "actions");
    const element = block.elements[0];
    if (element.type !== "static_select")
      return new Response(null, { status: 400 });
    const payload = blockActionsPayload(slack.store, {
      message,
      channel,
      user: slack.user("alice"),
      triggerId: "test",
      responseUrl: "http://127.0.0.1:14041/actions/test",
      actions: [
        {
          type: element.type,
          block_id: block.block_id,
          action_id: element.action_id,
          selected_option: element.options[0],
        },
      ],
    });
    await slack.delivery.send("interactive", payload, true);
    return Response.json({
      root: slack.store.findMessage(channel.id, reply).thread_ts,
    });
  },
});
