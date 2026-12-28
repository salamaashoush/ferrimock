import { Link } from '@rspress/core/theme';
import { OrderRings } from './OrderRings';

type Sure = 'proof' | 'complete' | 'test' | 'learned';

/** The table of `verify/overview.md`, for whoever has not opened it yet. */
const QUESTIONS: Array<[string, string, Sure, string]> = [
  [
    'Can every mock be reached, and does it fit the spec?',
    'check',
    'proof',
    '/verify/static-proofs',
  ],
  [
    'Can a refunded order still ship?',
    'check orders.yaml',
    'proof',
    '/verify/model-checking',
  ],
  [
    'Does the real server follow the workflow?',
    'check conform',
    'complete',
    '/verify/conformance',
  ],
  [
    'Which workflow does this server have?',
    'check learn',
    'learned',
    '/verify/conformance#learning-the-machine',
  ],
  [
    'Do server, spec and mocks still agree?',
    'check live',
    'test',
    '/verify/trace-and-live',
  ],
  [
    'Did anything go wrong in this recording?',
    'check trace',
    'test',
    '/verify/trace-and-live',
  ],
  [
    'Does the new spec break a client?',
    'check spec',
    'proof',
    '/verify/static-proofs#breaking-changes-v014',
  ],
  [
    'Is this MCP server or LLM endpoint correct?',
    'check mcp, check ai',
    'test',
    '/verify/mcp-ai-oracles',
  ],
];

const NAMES: Record<Sure, string> = {
  proof: 'proof',
  complete: 'complete suite',
  test: 'test',
  learned: 'learned model',
};

export function ProveSection() {
  return (
    <section className="fm-section fm-prove" aria-label="What ferrimock proves">
      <div className="fm-container">
        <div className="fm-prove-top">
          <div>
            <h2 className="fm-scene-title">
              Every order of events. <em>Not a few examples.</em>
            </h2>
            <p className="fm-section-desc">
              Write the rule down once: an order is paid before it ships.{' '}
              <code>ferrimock check</code> follows every path there is and
              proves it, or gives you the requests that break it. Then the same
              file tests the real server, in whatever language that is written.
            </p>
            <p className="fm-section-desc">
              What was only tried is never called proved. What could not be
              decided is listed, with the reason.
            </p>
          </div>
          <OrderRings />
        </div>
        <ul className="fm-questions">
          {QUESTIONS.map(([question, command, sure, href]) => (
            <li key={question}>
              <Link href={href}>
                <span>{question}</span>
                <code>ferrimock {command}</code>
                <i className={`is-${sure}`}>{NAMES[sure]}</i>
              </Link>
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}
