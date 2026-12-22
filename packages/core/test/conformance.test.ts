/**
 * Conformance checks against the servers in `examples/conformance`: programs in
 * other languages, each with switches that plant one mistake.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { type Subprocess, spawn, which } from "bun";
import { fileURLToPath } from "node:url";
import { services } from "../src/index.ts";

const examples = fileURLToPath(new URL("../../../examples/conformance/", import.meta.url));
const running: Subprocess[] = [];

afterEach(() => {
  for (const server of running.splice(0)) server.kill();
});

const programs = {
  python: ["python3", `${examples}server.py`],
  node: ["node", `${examples}server.mjs`],
};

/** Starts a server on a free port and returns its URL. */
async function start(program: keyof typeof programs, bug = ""): Promise<string> {
  const probe = Bun.serve({ port: 0, fetch: () => new Response() });
  const port = probe.port;
  await probe.stop(true);
  const server = spawn([...programs[program], String(port)], {
    env: { ...process.env, BUG: bug },
    stdout: "pipe",
    stderr: "ignore",
  });
  running.push(server);
  const reader = server.stdout.getReader();
  const { value } = await reader.read();
  expect(new TextDecoder().decode(value)).toContain("listening");
  reader.releaseLock();
  return `http://127.0.0.1:${port}`;
}

const orders = `${examples}orders.yaml`;
const trial = `${examples}trial.yaml`;

const found = (report: { findings: { code: string; subject: string }[] }) =>
  report.findings.map((f) => `${f.code} ${f.subject}`);

test("python3 and node are there to run the examples", () => {
  expect(which("python3")).not.toBeNull();
  expect(which("node")).not.toBeNull();
});

describe("an order API in Python with SQLite", () => {
  test("conforms", async () => {
    const report = await services.checkConformance({
      targetUrl: await start("python"),
      file: orders,
    });
    expect(found(report)).toEqual(["V105 order"]);
    expect(report.ok).toBe(true);
    expect(report.provedCount).toBe(0);
  });

  const bugs: [string, string][] = [
    ["ship-unpaid", "V100 order: ship"],
    ["refund-twice", "V100 order: refund"],
    ["lost-cancel", "V100 order: read"],
    ["second-cancel", "V100 order: cancel"],
    ["over-refund", "V102 order: refund-within-payment"],
    ["total-changes", "V102 order: total-never-changes"],
    ["crash", "V103 order: refund"],
    ["race", "V101 order: pay + pay"],
  ];
  test.each(bugs)("%s is found", async (bug, expected) => {
    const report = await services.checkConformance({
      targetUrl: await start("python", bug),
      file: orders,
    });
    expect(report.ok).toBe(false);
    expect(found(report)).toContain(expected);
  });

  test("a finding comes with a script that shows it", async () => {
    const targetUrl = await start("python", "ship-unpaid");
    const report = await services.checkConformance({ targetUrl, file: orders });
    const deviation = report.findings.find((f) => f.code === "V100");
    expect(deviation?.message).toContain("invariant `pay-before-ship`");
    const script = deviation?.counterexample?.script ?? "";
    const shell = spawn(["bash", "-c", script], { stdout: "pipe", stderr: "pipe" });
    const output = await new Response(shell.stdout).text();
    expect(await shell.exited).toBe(0);
    expect(output).toContain('"status": "shipped"');
  });

  test("its machine can be learned, hidden state included", async () => {
    const learn = async (bug: string) =>
      services.learnMachine({
        targetUrl: await start("python", bug),
        machine: "order",
        openapi: [`${examples}orders.openapi.yaml`],
      });
    const [clean, flawed] = await Promise.all([learn(""), learn("second-cancel")]);
    expect(clean).toMatchObject({ states: 6, transitions: 5, extraStates: 1, notes: [] });
    expect(clean.yaml).toContain('"pay": "paid"');
    expect(flawed.states).toBe(7);
    expect(flawed.notes.join()).toContain("`paid_2` is a hidden state");
  });
});

describe("a subscription API in Node with timers", () => {
  test("conforms, with the server's clock moved", async () => {
    const report = await services.checkConformance({
      targetUrl: await start("node"),
      file: trial,
    });
    expect(found(report)).toEqual(["V105 subscription"]);
  });

  test.each(["late-expiry", "early-expiry", "zombie", "no-dunning"])(
    "%s is found",
    async (bug) => {
      const report = await services.checkConformance({
        targetUrl: await start("node", bug),
        file: trial,
      });
      expect(report.ok).toBe(false);
      expect(found(report).some((f) => f.startsWith("V100"))).toBe(true);
    },
  );
});
