import { withBase } from '@rspress/core/runtime';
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

/** From one side to the other, by way of the mark. */
export function Through({ beat }: { beat: number | string }) {
  return (
    <div className="fm-learn-link" aria-hidden="true">
      <svg viewBox="0 0 120 40" preserveAspectRatio="none">
        <title>What goes in and what comes out</title>
        <path d="M0 20H120" />
        <path key={beat} className="is-pulse" d="M0 20H120" pathLength={1} />
      </svg>
      <img src={withBase('/icon.svg')} alt="" />
    </div>
  );
}

/** Each request beside the code that it became. */
export function LearnStage() {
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

      <Through beat={at} />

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
  );
}
