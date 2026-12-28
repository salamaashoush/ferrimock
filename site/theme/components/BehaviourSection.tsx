import { Link } from '@rspress/core/theme';
import { useEffect, useState } from 'react';
import { FORMATS, UploadScene, Wall } from './FileScenes';
import { useScene } from './useScene';

const EVENTS = ['pay', 'ship', 'refund'] as const;
type Event = (typeof EVENTS)[number];
const MACHINE: Record<string, Partial<Record<Event, string>>> = {
  draft: { pay: 'paid' },
  paid: { ship: 'shipped', refund: 'refunded' },
  shipped: { refund: 'refunded' },
  refunded: {},
};
const PLACES: Array<[string, number, number]> = [
  ['draft', 60, 60],
  ['paid', 230, 60],
  ['shipped', 400, 60],
  ['refunded', 315, 158],
];
const EDGES: Array<[string, string, string]> = [
  ['draft', 'paid', 'M108 60H180'],
  ['paid', 'shipped', 'M274 60H346'],
  ['paid', 'refunded', 'M240 84C250 122 262 142 276 150'],
  ['shipped', 'refunded', 'M392 84C382 122 370 142 356 150'],
];

/** A workflow to click through. */
function States() {
  const [state, setState] = useState('draft');
  const [said, setSaid] = useState<{
    event: Event;
    from: string;
    to?: string;
  }>();
  const send = (event: Event) => {
    const to = MACHINE[state]?.[event];
    setSaid({ event, from: state, to });
    if (to) setState(to);
  };
  return (
    <div className="fm-states">
      <svg
        viewBox="0 0 460 190"
        role="img"
        aria-label={`An order that is ${state}`}
      >
        {EDGES.map(([from, to, d]) => (
          <path
            key={`${from}${to}`}
            d={d}
            className={said?.from === from && said.to === to ? 'is-on' : ''}
          />
        ))}
        {PLACES.map(([name, x, y]) => (
          <g key={name} className={name === state ? 'is-on' : ''}>
            <rect x={x - 48} y={y - 21} width={96} height={42} rx={21} />
            <text x={x} y={y + 5}>
              {name}
            </text>
          </g>
        ))}
      </svg>
      <div className="fm-states-ask">
        {EVENTS.map((event) => (
          <button key={event} type="button" onClick={() => send(event)}>
            {event}
          </button>
        ))}
        <button
          type="button"
          className="is-quiet"
          onClick={() => {
            setState('draft');
            setSaid(undefined);
          }}
        >
          reset
        </button>
        <output className={said && !said.to ? 'is-refusal' : ''}>
          {said
            ? said.to
              ? `200  ${said.from} to ${said.to}`
              : `409  no ${said.event} from ${said.from}`
            : 'Send it a request'}
        </output>
      </div>
    </div>
  );
}

/** Answers as they come under chaos: most are quick, some are not. */
const WAITS = Array.from({ length: 46 }, (_, index) => {
  const spread = Math.abs(Math.sin(index * 12.9898) * 43758.5453) % 1;
  const isFault = index % 13 === 7;
  return { wait: 0.1 + spread ** 3.2 * 0.9, isFault };
});

function Chaos() {
  const { ref, isShown } = useScene<HTMLDivElement>();
  return (
    <div
      className={`fm-chaos${isShown ? ' is-on' : ''}`}
      ref={ref}
      aria-hidden="true"
    >
      {WAITS.map(({ wait, isFault }, index) => (
        <i
          // biome-ignore lint/suspicious/noArrayIndexKey: the bars never move.
          key={index}
          className={isFault ? 'is-fault' : ''}
          style={{
            height: `${wait * 100}%`,
            transitionDelay: `${index * 14}ms`,
          }}
        />
      ))}
    </div>
  );
}

const MANNERS: Array<[string, string]> = [
  ['the same Idempotency-Key twice', 'one order'],
  ['If-None-Match', '304'],
  ['If-Match, but it changed', '412'],
  ['GET after DELETE', '410'],
  ['a list right after a write', 'lags behind'],
];

const TRIES = ['503', '503', '200'];

function Retries() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>();
  const [done, setDone] = useState(3);
  useEffect(() => {
    if (!isShown || isStill) return setDone(3);
    setDone(0);
    const timer = window.setInterval(
      () => setDone((now) => (now >= 5 ? 0 : now + 1)),
      800,
    );
    return () => window.clearInterval(timer);
  }, [isShown, isStill]);
  return (
    <div className="fm-tries" ref={ref} aria-hidden="true">
      {TRIES.map((status, index) => (
        <span
          // biome-ignore lint/suspicious/noArrayIndexKey: two of them are the same.
          key={index}
          className={`${done > index ? 'is-on' : ''} is-${status}`}
        >
          {status}
        </span>
      ))}
    </div>
  );
}

export function BehaviourSection() {
  return (
    <section className="fm-section fm-behave" aria-label="How mocks behave">
      <div className="fm-container">
        <div className="fm-scene-head">
          <h2 className="fm-scene-title">
            As good as the real one. <em>And as difficult.</em>
          </h2>
          <p className="fm-section-desc">
            The bugs are not in the happy answer. They are in the second
            payment, the slow page and the upload that breaks at 62 percent.
          </p>
        </div>

        <div className="fm-behave-grid">
          <div className="fm-files-card is-wide">
            <h3>It knows what may happen when</h3>
            <States />
            <Link href="/concepts/state-machines">
              States, guards and timers <span aria-hidden="true">→</span>
            </Link>
          </div>
          <div className="fm-files-card">
            <h3>Fails twice, then works</h3>
            <Retries />
            <p>
              <code>times: 2</code>, and then the next mock answers. For every
              retry you wrote and never saw run.
            </p>
            <Link href="/concepts/chaos-and-times">
              A number of answers <span aria-hidden="true">→</span>
            </Link>
          </div>
          <div className="fm-files-card">
            <h3>Chaos you can repeat</h3>
            <Chaos />
            <p>
              Four shapes of latency and seven kinds of faults, from a reset
              connection to a stream cut in the middle. The same seed gives the
              same bad day.
            </p>
            <Link href="/concepts/chaos-and-times#deterministic-seeded-chaos-chaos">
              Latency and faults <span aria-hidden="true">→</span>
            </Link>
          </div>
          <div className="fm-files-card">
            <h3>The manners of a real server</h3>
            <ul className="fm-manners">
              {MANNERS.map(([when, then]) => (
                <li key={when}>
                  <span>{when}</span>
                  <b>{then}</b>
                </li>
              ))}
            </ul>
            <Link href="/concepts/serve-and-world#behaviour-of-a-real-service">
              Behaviour <span aria-hidden="true">→</span>
            </Link>
          </div>
          <div className="fm-files-card">
            <h3>Uploads that break, on purpose</h3>
            <UploadScene />
            <Link href="/concepts/files#a-place-for-uploads">
              S3, tus, the IETF draft, Google Cloud{' '}
              <span aria-hidden="true">→</span>
            </Link>
          </div>
        </div>

        <div className="fm-made">
          <h3>
            And data that looks like data.{' '}
            <span>ferrimock drew all of these.</span>
          </h3>
          <p>
            Names that fit their emails, QR codes that scan, invoices that add
            up, in {FORMATS.length} file formats and the same again with the
            same seed. <Link href="/concepts/files">Make one in the page</Link>
          </p>
        </div>
      </div>
      <Wall />
    </section>
  );
}
