// A subscription API on node:http, with timers and a clock tests can move.
//
//   node server.mjs 8080
//   BUG=late-expiry node server.mjs 8080
//
// BUG plants one mistake: late-expiry and early-expiry (a trial
// lasts 20 or 10 seconds instead of 14), zombie (a cancelled subscription is revived by a retried payment), no-dunning.
import { createServer } from "node:http";

const BUG = process.env.BUG ?? "";
const TRIAL = { "late-expiry": 20_000, "early-expiry": 10_000 }[BUG] ?? 14_000;
const GRACE = 7_000;
let offset = 0;
let next = 1;
const now = () => Date.now() + offset;
const subs = new Map();

const enter = (sub, state) => Object.assign(sub, { state, since: now() });

/** Timed moves happen when somebody looks, as they would with a lazy job. */
function settle(sub) {
  if (sub.state === "TRIALING" && now() - sub.since >= TRIAL) enter(sub, "expired");
  if (sub.state === "DUNNING" && now() - sub.since >= GRACE && BUG !== "no-dunning") {
    enter(sub, "cancelled");
  }
  return sub;
}

const moves = {
  activate: { TRIALING: "active", expired: "active" },
  cancel: { TRIALING: "cancelled", active: "cancelled", DUNNING: "cancelled" },
  payment_failed: { active: "DUNNING" },
  payment_succeeded: { DUNNING: "active", ...(BUG === "zombie" && { cancelled: "active" }) },
};

const server = createServer(async (req, res) => {
  const reply = (status, body) => {
    res.writeHead(status, { "content-type": "application/json" });
    res.end(JSON.stringify(body));
  };
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const body = JSON.parse(Buffer.concat(chunks).toString() || "{}");
  const [, root, id, action] = req.url.split("/");

  if (req.method === "POST" && req.url === "/test/clock") {
    offset += body.advance_ms;
    return reply(200, { now: now() });
  }
  if (root !== "subscriptions") return reply(404, { error: "no such page" });
  if (req.method === "POST" && !id) {
    const sub = enter({ id: `sub_${next++}`, plan: body.plan }, "TRIALING");
    subs.set(sub.id, sub);
    return reply(201, { data: { id: sub.id, state: sub.state } });
  }
  const sub = subs.get(id);
  if (!sub) return reply(404, { error: "no such subscription" });
  settle(sub);
  if (req.method === "GET") return reply(200, { data: { id, state: sub.state, plan: sub.plan } });
  if (req.method === "DELETE") return subs.delete(id), reply(200, {});
  const target = moves[action === "events" ? body.type : action]?.[sub.state];
  if (!target) return reply(409, { error: `not while ${sub.state}` });
  enter(sub, target);
  return reply(200, { data: { state: sub.state } });
});

const port = Number(process.argv[2] ?? 8080);
server.listen(port, "127.0.0.1", () => console.log(`listening on http://127.0.0.1:${port}`));
