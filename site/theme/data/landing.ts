import type { CodeLanguage } from '../components/CodeView';

export const INSTALL = [
  { label: 'npm', command: 'npm install -g @ferrimock/cli' },
  { label: 'Cargo', command: 'cargo install ferrimock-cli --locked' },
  { label: 'Node library', command: 'npm install -D ferrimock' },
  {
    label: 'Rust crate',
    command: 'cargo add ferrimock --no-default-features --features engine',
  },
];

/** The file every step below runs on. */
export const WORKFLOW = `machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped } }
      - { name: shipped }

invariants:
  - id: pay-before-ship
    machine: order
    precedes: { before: paid, target: shipped }

mocks:
  - id: create-order
    match: "POST /orders"
    response:
      status: 201
      template: '{"id": "{{ fake_uuid() }}", "status": "draft"}'
  - id: get-order
    match: "GET /orders/:id"
    response:
      template: |
        {"status": "{{ machine_state(
          machine="order", key=captures.id) }}"}
  - id: pay-order
    match: "POST /orders/:id/pay"
    fire: { machine: order, key: "{{ captures.id }}", event: pay }
    response: { json: { ok: true } }
  - id: ship-order
    match: "POST /orders/:id/ship"
    fire: { machine: order, key: "{{ captures.id }}", event: ship }
    response: { json: { ok: true } }

conformance:
  order:
    create: { POST: /orders, json: { total: 40 } }
    observe: { GET: "/orders/{id}", state: $.status }
    events:
      pay: { POST: "/orders/{id}/pay", json: { amount: 40 } }
      ship: { POST: "/orders/{id}/ship" }`;

export interface Step {
  title: string;
  text: string;
  command: string;
  /** Printed by the command on WORKFLOW. Long lines are cut at `…`. */
  output: string;
  tone: 'good' | 'bad' | 'plain';
}

export const STEPS: Step[] = [
  {
    title: 'Serve it',
    text: 'Clients can build against it today. It keeps state, so an order that was not paid cannot be shipped.',
    command: 'ferrimock serve orders.yaml --port 8080',
    output: `$ curl -X POST localhost:8080/orders/$ID/ship
{"error":"machine \`order\` has no \`ship\`
  transition from \`draft\`", …} 409`,
    tone: 'plain',
  },
  {
    title: 'Check the design',
    text: 'Proves that every mock can be reached, no order gets stuck, and nothing ships before it is paid. No server needed.',
    command: 'ferrimock check orders.yaml',
    output: 'PASS  11 proved  (89ms)',
    tone: 'good',
  },
  {
    title: 'Check the real server',
    text: 'Works out the requests that tell a right server from a wrong one, and sends them. This one ships orders nobody paid for.',
    command: 'ferrimock check conform http://localhost:8080 orders.yaml',
    output: `FAIL  1 violated, 2 unchecked  (147ms)
  [error V100 conformance-deviation] order: ship:
    on a fresh instance, \`ship\` was accepted (HTTP 200),
    but the model is in \`draft\` and expects refused;
    this breaks invariant \`pay-before-ship\`
      step 1: POST /orders
      step 2: POST /orders/24/ship`,
    tone: 'bad',
  },
];

export interface Protocol {
  title: string;
  text: string;
  href: string;
  language: CodeLanguage;
  code: string;
}

export const PROTOCOLS: Protocol[] = [
  {
    title: 'HTTP, SSE and WebSocket',
    text: 'Write routes by hand, or serve a whole OpenAPI document with data that stays consistent. POST creates what GET then finds.',
    href: '/protocols/http',
    language: 'yaml',
    code: `world:
  schemas: [./specs/orders.openapi.yaml]
mocks:
  - id: orders-api
    match: { url: /api }
    serve: rest`,
  },
  {
    title: 'GraphQL',
    text: 'Match by operation and variables. Queries are parsed, not compared as text.',
    href: '/protocols/graphql',
    language: 'yaml',
    code: `mocks:
  - id: get-user
    match:
      POST: /graphql
      graphql: { query: GetUser, variables: { id: "42" } }
    response:
      json: { data: { user: { name: Ada } } }`,
  },
  {
    title: 'LLM streams',
    text: 'OpenAI, Anthropic and Gemini, with tool calls, thinking and realistic timing.',
    href: '/protocols/ai-llm',
    language: 'yaml',
    code: `mocks:
  - id: weather
    match:
      url: /v1/messages
      ai: { protocol: anthropic, prompt: weather }
    response:
      ai:
        tool_calls:
          - { name: get_weather, arguments: { city: Tokyo } }`,
  },
  {
    title: 'MCP servers',
    text: 'Tools, resources and prompts for agents, over HTTP or stdio, for clients of 2026-07-28 and earlier.',
    href: '/protocols/mcp',
    language: 'yaml',
    code: `mocks:
  - id: deploy
    match:
      url: /mcp
      mcp: { tool: deploy_service }
    response:
      mcp:
        structuredContent: { status: rolled_out }`,
  },
];

/** What 0.13 added, in the order of /guide/whats-new. */
export const NEWS = [
  {
    title: 'Learn a workflow from a server',
    text: 'check learn asks a running server and writes down its state machine.',
    href: '/verify/conformance#learning-the-machine',
  },
  {
    title: 'Evidence for every proof',
    text: 'A run that checked nothing fails, and what was not decided is listed.',
    href: '/verify/overview',
  },
  {
    title: 'Serve a description as it is',
    text: 'An OpenAPI or GraphQL file is all it needs. Invalid requests get a 400.',
    href: '/concepts/serve-and-world',
  },
  {
    title: 'MCP without sessions',
    text: 'Clients of 2026-07-28 and of earlier versions, at the same URL.',
    href: '/protocols/mcp',
  },
  {
    title: 'The API of MSW 3',
    text: 'The same imports, and GraphQL subscriptions. MSW 2 handlers keep working.',
    href: '/guide/from-msw',
  },
  {
    title: 'Completion in your editor',
    text: 'A published schema for mock files. A misspelled key fails the check.',
    href: '/guide/writing-mocks#in-your-editor',
  },
];

export const PLACES: Protocol[] = [
  {
    title: 'In the browser',
    text: 'A service worker and the same engine as WebAssembly. Load your mock files, or a whole API description.',
    href: '/guide/browser',
    language: 'typescript',
    code: `import { http, HttpResponse, setupWorker }
  from "ferrimock/browser";

const worker = setupWorker(
  http.get("/api/user", () =>
    HttpResponse.json({ name: "Ada" })),
);
await worker.start();
await worker.loadMockFile("/mocks/api.yaml");`,
  },
  {
    title: 'With the types you have',
    text: 'Zod, ArkType or Valibot schemas become linked records that stay the same on every run. No OpenAPI file needed.',
    href: '/concepts/records',
    language: 'typescript',
    code: `const db = world.define({
  Customer: z.object({ id: z.string(), email: z.email() }),
  Order: z.object({
    id: z.string(),
    customerId: z.string(),
    total: z.number().min(1),
  }),
});
db.Order.list({ filter: { total: { gt: 50 } } });`,
  },
  {
    title: 'In pull requests',
    text: 'Every finding is shown at the line it is about.',
    href: '/verify/overview#in-ci',
    language: 'yaml',
    code: `- uses: salamaashoush/ferrimock@v0.13.0
  with:
    path: mocks
    openapi: api.yaml`,
  },
  {
    title: 'Beside a coding agent',
    text: 'Two skills: mock an API that is not there yet, and prove the backend the agent just wrote.',
    href: '/guide/agents',
    language: 'bash',
    code: `npx skills add salamaashoush/ferrimock
npm install -g @ferrimock/cli`,
  },
];

export const FINDINGS = [
  {
    title: 'In your mocks',
    how: 'Proved or sampled',
    href: '/verify/static-proofs',
    items: [
      'A mock another one always answers first',
      'A response that does not fit the OpenAPI document',
      'A template that breaks when a value has a quote in it',
    ],
  },
  {
    title: 'In your workflows',
    how: 'Proved',
    href: '/verify/model-checking',
    items: [
      'A state nothing leads to, or nothing leads out of',
      'A rule that some order of events breaks',
      'A deadline that can be missed',
    ],
  },
  {
    title: 'In your servers',
    how: 'Tested',
    href: '/verify/conformance',
    items: [
      'A step the workflow does not allow',
      'Two requests at once that both succeed',
      'A field that changes when it must not',
    ],
  },
];

export const MSW_SAMPLE = `import { http, HttpResponse } from "ferrimock";
import { setupServer } from "ferrimock/node";

const server = setupServer(
  http.get("/api/users/:id", ({ params }) =>
    HttpResponse.json({ id: params.id }),
  ),
);

server.listen();`;

/** From /comparison/benchmarks, in microseconds for one request. */
export const SPEED = [
  { scenario: 'Static JSON', ferrimock: 3.0, msw: 18.4 },
  { scenario: 'Handler with parameters', ferrimock: 3.9, msw: 17.0 },
  { scenario: 'Handler with fake data', ferrimock: 4.0, msw: 26.2 },
];
