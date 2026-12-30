let ws,
  sequence = 0,
  intents,
  cmd,
  serial = 500;
const messages = new Map(),
  pending = new Set();
const channel = { id: "300", guild_id: "900", type: 0 },
  user = { id: "200", bot: false },
  bot = { id: "100", bot: true };
const send = (t, d) => ws.send(JSON.stringify({ op: 0, s: ++sequence, t, d }));
const emit = (event) => {
  let id = String(++serial);
  pending.add(id);
  send("INTERACTION_CREATE", {
    guild_id: "900",
    channel_id: "300",
    member: { user },
    application_id: "100",
    id,
    token: "sim" + id,
    ...event,
  });
};
const ok = () => new Response(null, { status: 204 }),
  bad = () => new Response("{}", { status: 400 });
Bun.serve({
  hostname: "127.0.0.1",
  port: 14044,
  async fetch(r, s) {
    let path = new URL(r.url).pathname;
    if (path == "/gateway" && s.upgrade(r)) return;
    const obj = r.method == "POST" ? await r.json() : {};
    if (path == "/channels/300") return Response.json(channel);
    if (path == "/applications/100/guilds/900/commands") {
      cmd = {
        ...obj,
        id: "451",
        type: 1,
        guild_id: "900",
        application_id: "100",
      };
      return Response.json(cmd);
    }
    if (path == "/channels/300/messages") {
      if (
        obj.message_reference?.message_id !== "400" ||
        obj.message_reference.channel_id !== "300" ||
        obj.message_reference.fail_if_not_exists !== true
      )
        return bad();
      let msg = {
        ...obj,
        id: String(++serial),
        channel_id: "300",
        author: bot,
      };
      messages.set(msg.id, msg);
      return Response.json(msg);
    }
    if (path.startsWith("/interactions/")) {
      let id = path.split("/")[2];
      return pending.delete(id) && obj.type === 4 && obj.data.flags === 64
        ? ok()
        : bad();
    }
    if (path.includes("/reactions/")) {
      const msg = messages.get(path.split("/")[4]);
      if (!msg) return bad();
      msg.seeded ??= [];
      msg.seeded.push(decodeURIComponent(path.split("/")[6]));
      return ok();
    }
    if (path == "/act") {
      if (obj.command) emit({ type: 2, data: cmd });
      if (obj.click) {
        const msg = messages.get(obj.click),
          c = msg.components[0].components[0];
        emit({
          type: 3,
          message: msg,
          data: {
            component_type: c.type,
            custom_id: c.custom_id,
            values: c.options ? [c.options[0].value] : undefined,
          },
        });
      }
      if (obj.react) {
        let msg = messages.get(obj.react);
        if (!(intents & 1024) || msg.seeded.length !== 2) return bad();
        send("MESSAGE_REACTION_ADD", {
          guild_id: "900",
          channel_id: "300",
          message_author_id: bot.id,
          user_id: user.id,
          member: { user },
          message_id: msg.id,
          emoji: { id: null, name: msg.seeded[0] },
        });
      }
      return Response.json({ pending: pending.size });
    }
    return bad();
  },
  websocket: {
    open(c) {
      ws = c;
      c.send(JSON.stringify({ op: 10, d: { heartbeat_interval: 30000 } }));
    },
    message(c, packet) {
      const { op, d } = JSON.parse(packet);
      if (op === 1) c.send(JSON.stringify({ op: 11 }));
      if (op === 2) {
        intents = d.intents;
        send("READY", { user: bot, application: { id: bot.id } });
        if (intents & 512)
          send("MESSAGE_CREATE", {
            id: "400",
            channel_id: "300",
            guild_id: "900",
            type: 0,
            author: user,
            content: "qa ping",
          });
      }
    },
  },
});
