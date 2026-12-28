import { useState } from 'react';
import { EXAMPLES } from '../live/examples.mjs';
import { Live } from './Live';

/** Examples to choose from, each with the engine behind it. */
export function Playground() {
  const [at, setAt] = useState(0);
  const example = EXAMPLES[at] ?? EXAMPLES[0];
  return (
    <main className="fm-play">
      <h1>Playground</h1>
      <p>
        The whole engine, as WebAssembly, in this page. Change the mocks, send a
        request, see what comes back. Nothing you type leaves your browser.
      </p>
      <div className="fm-play-list">
        {EXAMPLES.map(({ name }, index) => (
          <button
            type="button"
            key={name}
            aria-pressed={index === at}
            onClick={() => setAt(index)}
          >
            {name}
          </button>
        ))}
      </div>
      <p className="fm-play-about">{example.about}</p>
      <Live files={example.files} requests={example.requests} autoRun />
    </main>
  );
}
