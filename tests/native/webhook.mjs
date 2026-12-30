// Capture exact signed request bodies. Publish each complete callback atomically.
import http from "node:http";
import fs from "node:fs";
import { startTestServer } from "telegram-bot-test-server";

const group = -1001000000001,
  actor = 5000000001;
const tg = await startTestServer({
  host: "127.0.0.1",
  port: 14042,
  botToken: "123456:TEST",
  chats: [{ id: group, title: "QA", ownerId: actor }],
});
let answer;
function save(name, delivery) {
  const path = process.env.NATIVE_RUN_DIR + "/" + name;
  fs.writeFileSync(path + ".tmp", JSON.stringify(delivery), { mode: 0o600 });
  fs.renameSync(path + ".tmp", path);
}
let slackActor;
http
  .createServer(async (req, res) => {
    try {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const body = Buffer.concat(chunks).toString();
      const headers = req.headers;
      if (req.url === "/slack") {
        const type = body.startsWith("{")
          ? JSON.parse(body).event.type
          : body.startsWith("payload=")
            ? "action"
            : "slash";
        if (type === "message") slackActor = JSON.parse(body).event.user;
        if (
          type === "reaction_added" &&
          JSON.parse(body).event.user !== slackActor
        )
          return res.end();
        if (["message", "action", "slash", "reaction_added"].includes(type)) {
          save("slack-" + type, {
            body,
            time: headers["x-slack-request-timestamp"],
            sig: headers["x-slack-signature"],
            content: headers["content-type"],
          });
        }
        return res.end();
      }
      if (req.url.startsWith("/wa")) {
        if (req.method === "GET") {
          return res.end(
            new URL(req.url, "http://localhost").searchParams.get(
              "hub.challenge",
            ),
          );
        }
        if (JSON.parse(body).entry[0].changes[0].value.messages) {
          save("wa", { body, sig: headers["x-hub-signature-256"] });
        }
        return res.end();
      }
      if (req.url !== "/tg") return res.writeHead(404).end();
      const q = JSON.parse(body);
      let result = {};
      if (q.start) result.id = await tg.post(group, actor, "/qaping high");
      if (q.check) result = await tg.getMessage(group, q.check);
      if (q.button) {
        answer = tg.pressButton(group, q.button, actor, "sc1:blue");
        await tg.react(group, q.react, actor, "👍");
      }
      if (q.ack) result.answered = (await answer).answered;
      res.end(JSON.stringify(result));
    } catch {
      res.writeHead(400).end();
    }
  })
  .listen(14043, "127.0.0.1");
