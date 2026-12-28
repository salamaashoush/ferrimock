import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { useEffect, useState } from 'react';
import { CodeView } from './CodeView';
import { useScene } from './useScene';

interface Exchange {
  method: 'GET' | 'POST';
  path: string;
  status: number;
  /** What was understood of it. */
  says: string;
  /** Lines of the code that it became. */
  lines: number[];
}

const HANDLERS = `import { serve } from "ferrimock";
import { Customer, Order } from "./records.js";

export const handlers = [
  ...serve(Customer, { at: "/v1/me", record: 7, only: ["get"] }),
  ...serve(Order, {
    at: "/v1/orders",
    only: ["list", "get", "create"],
    list: {
      answer: { data: "Order(id, status, total)[]", total: "integer" },
      query: { status: "string", limit: "integer" },
    },
    errors: { 404: { error: "not_found" } },
    actions: { ship: { set: { status: "shipped" } } },
  }),
  ...serve(Order, {
    at: "/v1/customers/:customer_id/orders",
    only: ["list"],
  }),
];`;

const TRAFFIC: Exchange[] = [
  {
    method: 'GET',
    path: '/v1/me',
    status: 200,
    says: 'One record, with an address of its own',
    lines: [5],
  },
  {
    method: 'GET',
    path: '/v1/orders?status=open&limit=2',
    status: 200,
    says: 'A list with an envelope, a filter and a limit',
    lines: [9, 10, 11, 12],
  },
  {
    method: 'POST',
    path: '/v1/orders',
    status: 201,
    says: 'Clients can add to it, and find it later',
    lines: [7, 8],
  },
  {
    method: 'GET',
    path: '/v1/orders/999',
    status: 404,
    says: 'How an error looks here',
    lines: [13],
  },
  {
    method: 'POST',
    path: '/v1/orders/3/ship',
    status: 200,
    says: 'Something is done to an order, and changes it',
    lines: [14],
  },
  {
    method: 'GET',
    path: '/v1/customers/7/orders',
    status: 200,
    says: 'Orders belong to customers',
    lines: [16, 17, 18, 19],
  },
];

const EVERY = 1900;

export function LearnSection() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>();
  const [at, setAt] = useState(0);
  const [isHeld, setIsHeld] = useState(false);
  const isMoving = isShown && !isStill && !isHeld;

  useEffect(() => {
    if (!isMoving) return;
    const timer = window.setInterval(
      () => setAt((now) => (now + 1) % TRAFFIC.length),
      EVERY,
    );
    return () => window.clearInterval(timer);
  }, [isMoving]);

  const current = TRAFFIC[at] ?? TRAFFIC[0];
  return (
    <section className="fm-section fm-learn" aria-label="Learning an API">
      <div className="fm-container">
        <div className="fm-scene-head">
          <span className="fm-eyebrow">New in 0.15</span>
          <h2 className="fm-scene-title">
            Use your app. <em>Get its backend as code.</em>
          </h2>
          <p className="fm-section-desc">
            <code>ferrimock learn</code> stands in front of a server while you
            click around, and then writes the mocks you would have written:
            types, routes, links and actions. The recording is replayed against
            them, and next time it adds what is new and keeps your changes.
          </p>
        </div>

        <div className="fm-learn-stage" ref={ref}>
          <div className="fm-learn-feed">
            <div className="fm-learn-bar">
              <span className="fm-wb-signal" aria-hidden="true" />
              ferrimock learn https://api.example.com -o mocks
            </div>
            <ul>
              {TRAFFIC.map((exchange, index) => (
                <li key={`${exchange.method} ${exchange.path}`}>
                  <button
                    type="button"
                    className={index === at ? 'is-on' : ''}
                    aria-pressed={index === at}
                    onPointerEnter={() => {
                      setIsHeld(true);
                      setAt(index);
                    }}
                    onPointerLeave={() => setIsHeld(false)}
                    onFocus={() => {
                      setIsHeld(true);
                      setAt(index);
                    }}
                    onBlur={() => setIsHeld(false)}
                    onClick={() => setAt(index)}
                  >
                    <span className={`fm-learn-method is-${exchange.method}`}>
                      {exchange.method}
                    </span>
                    <span className="fm-learn-path">{exchange.path}</span>
                    <span
                      className={`fm-learn-status${exchange.status >= 400 ? ' is-error' : ''}`}
                    >
                      {exchange.status}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          </div>

          <div className="fm-learn-link" aria-hidden="true">
            <svg viewBox="0 0 120 40" preserveAspectRatio="none">
              <title>From traffic to code</title>
              <path d="M0 20H120" />
              <path
                key={at}
                className="is-pulse"
                d="M0 20H120"
                pathLength={1}
              />
            </svg>
            <img src={withBase('/icon.svg')} alt="" />
          </div>

          <div className="fm-learn-code">
            <div className="fm-learn-bar">
              mocks/handlers.ts
              <span className="fm-learn-says" key={at}>
                {current?.says}
              </span>
            </div>
            <CodeView
              code={HANDLERS}
              language="typescript"
              highlightLines={current?.lines}
            />
          </div>
        </div>

        <ul className="fm-learn-files">
          <li>
            <b>records.ts</b> types, and how they belong together
          </li>
          <li>
            <b>handlers.ts</b> the routes, as above
          </li>
          <li>
            <b>seed.json</b> the records that were seen
          </li>
          <li>
            <b>report.md</b> what was understood, and what is a guess
          </li>
          <li>
            <Link href="/concepts/learn">
              How it learns <span aria-hidden="true">→</span>
            </Link>
          </li>
        </ul>
      </div>
    </section>
  );
}
