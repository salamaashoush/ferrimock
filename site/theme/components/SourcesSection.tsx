import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import type { CodeLanguage } from '../data/landingData';
import { CodeView } from './CodeView';
import { LearnStage, Through } from './LearnStage';

interface Source {
  id: string;
  title: string;
  hint: string;
  /** Left out where the source has a stage of its own. */
  file?: { name: string; language: CodeLanguage; code: string };
  /** What is asked, what comes back, and whether that is a refusal. */
  gives?: Array<[string, string, boolean?]>;
  note: string;
  href: string;
  more: string;
}

const SOURCES: Source[] = [
  {
    id: 'spec',
    title: 'A specification',
    hint: 'OpenAPI, GraphQL, MCP',
    file: {
      name: 'terminal',
      language: 'bash',
      code: `# The whole API, without a mock file
ferrimock serve api.yaml

# A GraphQL schema works the same way
ferrimock serve schema.graphql

# Or all of them over the same records
ferrimock serve mocks/shop.yaml`,
    },
    gives: [
      [
        'POST /orders  { "total": 18 }',
        '201  { "id": "01MAY9DR…", "total": 18 }',
      ],
      ['GET /orders/01MAY9DR…', '200  the same order'],
      [
        'POST /orders  { "total": "many" }',
        '400  /total: expected number',
        true,
      ],
    ],
    note: 'Records belong together, stay after a POST, and are the same over REST, GraphQL and MCP. What the document does not allow is refused.',
    href: '/concepts/serve-and-world',
    more: 'OpenAPI, GraphQL and the world',
  },
  {
    id: 'types',
    title: 'Your types',
    hint: 'Zod, ArkType, Valibot, or a few words',
    file: {
      name: 'mocks/shop.ts',
      language: 'typescript',
      code: `import { serve, world } from "ferrimock";
import { z } from "zod";

const { Order } = world.define({
  types: {
    Customer: z.object({ id: z.number().int(), email: z.email() }),
    Order: z.object({
      id: z.number().int(),
      customerId: z.number().int(),
      status: z.enum(["open", "paid"]),
    }),
  },
  states: { "Order.status": { open: { pay: "paid" }, paid: {} } },
});

export default serve(Order, { at: "/orders", actions: ["pay"] });`,
    },
    gives: [
      ['GET /orders?status=open&limit=2', '200  two open orders'],
      ['POST /orders/7/pay', '200  { "status": "paid" }'],
      ['POST /orders/7/pay', '409  it is paid already', true],
    ],
    note: 'Lists with filters and pages, links that lead somewhere, and actions that refuse what the states do not allow. Typed in your editor.',
    href: '/concepts/records',
    more: 'Records',
  },
  {
    id: 'traffic',
    title: 'Your app in use',
    hint: 'ferrimock learn',
    note: 'Types, routes, links and states, written as TypeScript or YAML. The recording is replayed against them, and the next time adds what is new and keeps your changes.',
    href: '/concepts/learn',
    more: 'Learn an API from its traffic',
  },
  {
    id: 'recording',
    title: 'A recording',
    hint: 'HAR, Playwright, VCR cassettes',
    file: {
      name: 'terminal',
      language: 'bash',
      code: `# From browser tools or Playwright, as it is
ferrimock serve session.har.zip

# Record once against staging, then run CI without a network
ferrimock proxy --forward --vcr record-new --cassette api.yaml
ferrimock proxy --forward --vcr replay-strict --cassette api.yaml

# Many requests that differ in an id become one mock
ferrimock consolidate session.har -o mocks/api.yaml

# What changed since last week?
ferrimock diff before.har after.har`,
    },
    gives: [
      ['a request that was recorded', 'the same bytes, in the same order'],
      ['passwords, tokens, cookies', '[REDACTED]'],
      ['5,000 recorded requests', 'merged in 10.8 ms'],
    ],
    note: 'Event streams, WebSockets, GraphQL variables and MCP calls are told apart, so each request finds its own answer.',
    href: '/concepts/proxy-vcr-har',
    more: 'Proxy, VCR, HAR and diff',
  },
  {
    id: 'msw',
    title: 'MSW handlers',
    hint: 'change the import',
    file: {
      name: 'mocks/node.ts',
      language: 'typescript',
      code: `// was "msw" and "msw/node"
import { http, HttpResponse } from "ferrimock";
import { setupServer } from "ferrimock/node";

export const server = setupServer(
  http.get("/api/user", () => HttpResponse.json({ name: "Ada" })),
);

// The same tests, and more to ask of them
server.verify("handler:GET:0", { atLeast: 1 });
server.check({ openapi: ["./api.yaml"] });`,
    },
    gives: [
      ['the API of MSW 2 and 3', 'http, graphql, ws, sse, passthrough'],
      ['in Bun', '4 to 6 times faster'],
      ['in Node', '3 to 5 times faster'],
    ],
    note: 'setupServer for tests, setupWorker for the browser, and an adapter for Playwright. YAML mocks and recordings load beside your handlers.',
    href: '/guide/from-msw',
    more: 'Coming from MSW or WireMock',
  },
  {
    id: 'hand',
    title: 'A few lines',
    hint: 'YAML, TypeScript or Rust',
    file: {
      name: 'mocks/orders.yaml',
      language: 'yaml',
      code: `mocks:
  - id: get-order
    match: GET /orders/:id
    response:
      headers: { content-type: application/json }
      template: |
        { "id": {{ captures.id | json_encode }},
          "buyer": {{ fake_name() | json_encode }} }

  - id: slow-search
    match: { method: GET, url: /search, query: { q: "?" } }
    delay: 800ms
    response: { json: { results: [] } }`,
    },
    gives: [
      ['GET /orders/42', '200  { "id": "42", "buyer": "…" }'],
      ['GET /search?q=lamp', '200  after 800 ms'],
      ['GET /order/42', '404  and which mock came closest', true],
    ],
    note: 'More than 150 generators, completion in your editor, reload on save, and an error for every misspelled key.',
    href: '/guide/writing-mocks',
    more: 'Writing mocks',
  },
];

export function SourcesSection() {
  const [id, setId] = useState('spec');
  const source = SOURCES.find((item) => item.id === id) ?? SOURCES[0];
  if (!source) return null;
  return (
    <section className="fm-section fm-sources" aria-label="What to begin with">
      <div className="fm-container">
        <div className="fm-scene-head">
          <h2 className="fm-scene-title">
            Begin with what you have. <em>Get a whole backend.</em>
          </h2>
        </div>

        <div className="fm-sources-tabs" role="tablist" aria-label="Sources">
          {SOURCES.map((item) => (
            <button
              key={item.id}
              type="button"
              role="tab"
              aria-selected={item.id === id}
              className={item.id === id ? 'is-on' : ''}
              onClick={() => setId(item.id)}
            >
              <b>{item.title}</b>
              <span>{item.hint}</span>
            </button>
          ))}
        </div>

        <div role="tabpanel">
          {source.file && source.gives ? (
            <div className="fm-learn-stage is-code-first">
              <div className="fm-learn-code">
                <div className="fm-learn-bar">{source.file.name}</div>
                <CodeView
                  code={source.file.code}
                  language={source.file.language}
                  showLineNumbers={false}
                />
              </div>
              <Through beat={id} />
              <div className="fm-learn-feed">
                <div className="fm-learn-bar">
                  <span className="fm-wb-signal" aria-hidden="true" />
                  {id === 'recording' || id === 'msw'
                    ? 'what you get'
                    : 'localhost:3006'}
                </div>
                <ol className="fm-then" key={id}>
                  {source.gives.map(([ask, answer, isRefusal], index) => (
                    <li
                      key={`${ask}${answer}`}
                      style={{ animationDelay: `${0.25 + index * 0.22}s` }}
                    >
                      <span>{ask}</span>
                      <b className={isRefusal ? 'is-refusal' : ''}>{answer}</b>
                    </li>
                  ))}
                </ol>
              </div>
            </div>
          ) : (
            <LearnStage />
          )}
          <p className="fm-sources-note">
            {source.note}{' '}
            <Link href={source.href}>
              {source.more} <span aria-hidden="true">→</span>
            </Link>
          </p>
        </div>
      </div>
    </section>
  );
}
