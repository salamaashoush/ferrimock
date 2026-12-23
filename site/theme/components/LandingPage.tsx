import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { type ReactNode, useState } from 'react';
import {
  FINDINGS,
  INSTALL,
  MSW_SAMPLE,
  NEWS,
  PLACES,
  PROTOCOLS,
  type Protocol,
  SPEED,
  STEPS,
  WORKFLOW,
} from '../data/landing';
import { type CodeLanguage, CodeView } from './CodeView';

function Install() {
  const [chosen, setChosen] = useState(0);
  const [copied, setCopied] = useState(false);
  const { command } = INSTALL[chosen];
  const copy = async () => {
    await navigator.clipboard.writeText(command);
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };
  return (
    <div className="fm-install">
      <fieldset className="fm-install-kinds">
        <legend className="fm-hidden">What to install</legend>
        {INSTALL.map(({ label }, i) => (
          <label key={label} className="fm-install-kind">
            <input
              type="radio"
              name="install"
              checked={i === chosen}
              onChange={() => setChosen(i)}
            />
            <span>{label}</span>
          </label>
        ))}
      </fieldset>
      <div className="fm-install-line">
        <code>{command}</code>
        <button type="button" className="fm-copy" onClick={copy}>
          {copied ? 'Copied' : 'Copy'}
        </button>
      </div>
    </div>
  );
}

function Frame({
  title,
  className = '',
  children,
}: {
  title: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <figure className={`fm-frame ${className}`}>
      <figcaption>{title}</figcaption>
      {/* biome-ignore lint/a11y/noNoninteractiveTabindex: long lines scroll, and a keyboard has to reach them */}
      <section className="fm-frame-body" aria-label={title} tabIndex={0}>
        {children}
      </section>
    </figure>
  );
}

function Code({ code, language }: { code: string; language: CodeLanguage }) {
  return <CodeView code={code} language={language} showLineNumbers={false} />;
}

function Hero() {
  return (
    <header className="fm-hero fm-container">
      <h1>
        Mock any API from one file.
        <span className="fm-accent">
          Then check that your server follows it.
        </span>
      </h1>
      <p className="fm-lead">
        Write down how an API behaves. ferrimock answers as if it were real,
        proves the rules you wrote, and tests the actual server against the same
        file.
      </p>
      <div className="fm-actions">
        <Link href="/guide/quickstart" className="fm-button">
          Get started
        </Link>
        <Link href="/guide/from-msw" className="fm-link">
          Coming from MSW or WireMock?
        </Link>
        <Link href="/guide/whats-new" className="fm-link">
          New in 0.13
        </Link>
      </div>
      <Install />
    </header>
  );
}

function Loop() {
  return (
    <section className="fm-section fm-container">
      <h2>One file, from first mock to finished server</h2>
      <div className="fm-loop">
        <Frame title="orders.yaml" className="fm-loop-file">
          <Code code={WORKFLOW} language="yaml" />
        </Frame>
        <ol className="fm-steps">
          {STEPS.map((step) => (
            <li key={step.title}>
              <h3>{step.title}</h3>
              <p>{step.text}</p>
              <Frame title={step.command} className="fm-terminal">
                <pre className={`fm-output fm-output-${step.tone}`}>
                  {step.output}
                </pre>
              </Frame>
            </li>
          ))}
        </ol>
      </div>
      <p className="fm-note">
        Fix the server, and the last command says{' '}
        <em>all 21 tests of a complete suite passed</em>.{' '}
        <Link href="/verify/conformance">What that means exactly</Link>
      </p>
    </section>
  );
}

function Samples({
  heading,
  samples,
}: {
  heading: string;
  samples: Protocol[];
}) {
  return (
    <section className="fm-section fm-container">
      <h2>{heading}</h2>
      <div className="fm-protocols">
        {samples.map(({ title, text, href, code, language }) => (
          <article key={title}>
            <h3>
              <Link href={href}>{title}</Link>
            </h3>
            <p>{text}</p>
            <Frame title={title}>
              <Code code={code} language={language} />
            </Frame>
          </article>
        ))}
      </div>
    </section>
  );
}

function Findings() {
  return (
    <section className="fm-section fm-container">
      <h2>What it finds</h2>
      <p className="fm-lead">
        A report says what was <strong>proved</strong> for every case, what was
        only <strong>tested</strong>, and what it could not decide. It never
        passes because it found nothing to look at.
      </p>
      <div className="fm-findings">
        {FINDINGS.map(({ title, how, href, items }) => (
          <article key={title}>
            <h3>
              <Link href={href}>{title}</Link>
              <span className="fm-how">{how}</span>
            </h3>
            <ul>
              {items.map((item) => (
                <li key={item}>{item}</li>
              ))}
            </ul>
          </article>
        ))}
      </div>
    </section>
  );
}

function News() {
  return (
    <section className="fm-section fm-container">
      <h2>Also new in 0.13</h2>
      <dl className="fm-news">
        {NEWS.map(({ title, text, href }) => (
          <div key={title}>
            <dt>
              <Link href={href}>{title}</Link>
            </dt>
            <dd>{text}</dd>
          </div>
        ))}
      </dl>
      <p className="fm-note">
        <Link href="/guide/whats-new">Everything in 0.13</Link>
      </p>
    </section>
  );
}

function Speed() {
  const slowest = Math.max(...SPEED.map(({ msw }) => msw));
  return (
    <section className="fm-section fm-container fm-speed">
      <div>
        <h2>Your MSW handlers, 4 to 6 times faster</h2>
        <p className="fm-lead">
          Change the import and keep the tests. The matching runs in Rust, in
          the same process.
        </p>
        <Frame title="setup.ts">
          <Code code={MSW_SAMPLE} language="typescript" />
        </Frame>
      </div>
      <div>
        <dl className="fm-bars">
          {SPEED.map(({ scenario, ferrimock, msw }) => (
            <div key={scenario}>
              <dt>{scenario}</dt>
              {[
                { name: 'ferrimock', time: ferrimock },
                { name: 'MSW 2', time: msw },
              ].map(({ name, time }) => (
                <dd key={name} data-name={name}>
                  <span>{name}</span>
                  <i style={{ width: `${(time / slowest) * 100}%` }} />
                  <span>{time.toFixed(1)} µs</span>
                </dd>
              ))}
            </div>
          ))}
        </dl>
        <p className="fm-note">
          Bun on an Apple M5 Max, each library in a process of its own. In Node
          it is 3 to 5 times, and about 20 times against MSW 3. In a browser, 2
          to 3 times.{' '}
          <Link href="/comparison/benchmarks">Method and all numbers</Link>
        </p>
      </div>
    </section>
  );
}

function Closing() {
  return (
    <footer className="fm-closing">
      <div className="fm-container">
        <div className="fm-closing-call">
          <h2>Five minutes to a first mock</h2>
          <Link href="/guide/quickstart" className="fm-button">
            Get started
          </Link>
        </div>
        <nav aria-label="Footer">
          <Link href="/guide/writing-mocks">Writing mocks</Link>
          <Link href="/verify/overview">Verification</Link>
          <Link href="/cli/reference">CLI</Link>
          <Link href="/sdk/node">Node</Link>
          <Link href="/sdk/rust">Rust</Link>
          <a href="https://github.com/salamaashoush/ferrimock">GitHub</a>
          <a href={withBase('/llms.txt')}>llms.txt</a>
        </nav>
        <p>MIT or Apache-2.0</p>
      </div>
    </footer>
  );
}

export function LandingPage() {
  return (
    <main className="fm-landing">
      <Hero />
      <Loop />
      <Samples
        heading="The same format for every protocol"
        samples={PROTOCOLS}
      />
      <Samples heading="Wherever you need it" samples={PLACES} />
      <Findings />
      <Speed />
      <News />
      <Closing />
    </main>
  );
}
