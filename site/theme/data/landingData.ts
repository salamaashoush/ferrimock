export type CodeLanguage =
  | 'yaml'
  | 'typescript'
  | 'rust'
  | 'bash'
  | 'json'
  | 'toml'
  | 'graphql';

export interface InstallMethod {
  id: string;
  label: string;
  command: string;
  note: string;
}

export interface WorkbenchScenario {
  id: 'http-openapi' | 'real-server' | 'mcp' | 'ai-sse' | 'verify-check';
  tabLabel: string;
  protocolTag: string;
  accentToken: 'emerald' | 'cyan' | 'violet' | 'rose' | 'amber';
  filename: string;
  language: CodeLanguage;
  actionLabel: string;
  runningLabel: string;
  cliCommand: string;
  statusBadge: string;
  code: string;
}

export const INSTALL_METHODS: InstallMethod[] = [
  {
    id: 'cli',
    label: 'CLI',
    command: 'npm install -g @ferrimock/cli',
    note: 'One binary: serve mocks, check them, test a real server, record and proxy traffic.',
  },
  {
    id: 'npm',
    label: 'Node, Bun & browser',
    command: 'npm install -D ferrimock',
    note: 'The API of MSW: change the import and keep your handlers. Add @ferrimock/playwright for Playwright.',
  },
  {
    id: 'cargo',
    label: 'Cargo',
    command: 'cargo install ferrimock-cli --locked',
    note: 'The same command, built from source.',
  },
  {
    id: 'rust',
    label: 'Rust crate',
    command: 'cargo add ferrimock --no-default-features --features engine',
    note: 'The matching engine alone, in about 100 crates, for your own tools and tests.',
  },
];

export const WIRE_WORKBENCH_SCENARIOS: WorkbenchScenario[] = [
  {
    id: 'http-openapi',
    tabLabel: 'HTTP + OpenAPI',
    protocolTag: 'REST · WORLD',
    accentToken: 'emerald',
    filename: 'mocks/orders.yaml',
    language: 'yaml',
    actionLabel: 'Replay Request ▶',
    runningLabel: 'Intercepting…',
    cliCommand: 'ferrimock serve ./mocks --port 3006',
    statusBadge: '200 OK · 153.9 ns',
    code: `# A whole API from its OpenAPI file, and one route of your own
world:
  schemas: [./specs/orders.openapi.yaml]
  seed: 42

mocks:
  - id: orders-api
    match: { url: "/api" }
    serve:
      protocol: rest
      behaviour: { idempotency: true }

  - id: get-order-vip
    priority: 100
    match:
      method: GET
      url: "/api/orders/:id"
      headers: { x-tier: "vip" }
    times: 3                    # then the API answers again
    response:
      status: 200
      template: |
        {
          "id": {{ captures.id | json_encode }},
          "customer": {{ fake_name() | json_encode }},
          "status": "priority_shipped"
        }`,
  },
  {
    id: 'mcp',
    tabLabel: 'MCP',
    protocolTag: 'STREAMABLE HTTP',
    accentToken: 'cyan',
    filename: 'mocks/ops-mcp.yaml',
    language: 'yaml',
    actionLabel: 'Replay Request ▶',
    runningLabel: 'Streaming RPC…',
    cliCommand: 'ferrimock serve ./mocks --port 3006',
    statusBadge: 'JSON-RPC · 2026-07-28',
    code: `# A tool that reports progress while it works
mocks:
  - id: mcp-deploy
    match:
      method: POST
      url: "/mcp"
      mcp:
        tool: deploy_service
        arguments: { env: "staging" }
    response:
      mcp:
        progress:
          - progress: 50
            total: 100
            message: "pushing image"
            delay: "40ms"
          - progress: 100
            total: 100
            message: "rollout healthy"
        structured_content:
          release: "v2.14.0"
          env: "staging"
          healthy: true`,
  },
  {
    id: 'ai-sse',
    tabLabel: 'LLM streams',
    protocolTag: 'ANTHROPIC SSE',
    accentToken: 'violet',
    filename: 'mocks/claude-agent.yaml',
    language: 'yaml',
    actionLabel: 'Replay Stream ▶',
    runningLabel: 'Streaming SSE…',
    cliCommand: 'ferrimock serve ./mocks --port 3006',
    statusBadge: 'SSE · 120 tok/s',
    code: `# Anthropic's own stream format, with a tool call
mocks:
  - id: claude-dispatch-agent
    match:
      method: POST
      url: "/v1/messages"
      ai:
        protocol: anthropic
        model: "claude-sonnet-4*"
    response:
      ai:
        stream: auto
        content: "Checking order #42 shipment status now."
        tool_calls:
          - name: deploy_service
            arguments: { env: "staging", order: "ord_42" }
        cadence:
          ttft: "30ms"
          tokens_per_sec: 120
          seed: 42`,
  },
  {
    id: 'verify-check',
    tabLabel: 'Check the design',
    protocolTag: 'PROOFS',
    accentToken: 'rose',
    filename: 'mocks/orders-verify.yaml',
    language: 'yaml',
    actionLabel: 'Run Proof ▶',
    runningLabel: 'Proving…',
    cliCommand: 'ferrimock check mocks/orders-verify.yaml',
    statusBadge: '2 VIOLATED · 48 ms',
    code: `machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped } }
      - { name: shipped }
      - { name: cancelled }
    on: { cancel: cancelled }     # from anywhere, even shipped

invariants:
  - id: shipped-never-cancelled
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"

mocks:
  - id: get-order
    match: "GET /api/orders/:id"
    response: { json: { id: "42", status: draft } }
  - id: export-orders             # :id takes this request
    priority: 50
    match: "GET /api/orders/export"
    response: { body: "id,status\\n42,shipped" }`,
  },
  {
    id: 'real-server',
    tabLabel: 'Test the real server',
    protocolTag: 'CONFORMANCE',
    accentToken: 'amber',
    filename: 'orders.yaml',
    language: 'yaml',
    actionLabel: 'Run Suite ▶',
    runningLabel: 'Testing…',
    cliCommand: 'ferrimock check conform http://localhost:8080 orders.yaml',
    statusBadge: '1 BUG · 159 ms',
    code: `machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped } }
      - { name: shipped }

invariants:
  - id: pay-before-ship
    machine: order
    precedes: { before: paid, target: shipped }

conformance:                      # how to reach the real server
  order:
    create: { POST: /orders, json: { total: 40 } }
    observe: { GET: "/orders/{id}", state: $.status }
    events:
      pay: { POST: "/orders/{id}/pay", json: { amount: 40 } }
      ship: { POST: "/orders/{id}/ship" }
    delete: { DELETE: "/orders/{id}" }`,
  },
];
