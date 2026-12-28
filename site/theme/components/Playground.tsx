import { useCallback, useEffect, useRef, useState } from 'react';
import { CodeEditor } from '../live/CodeEditor';
import type { Request } from '../live/engine';
import { EXAMPLES } from '../live/examples.mjs';
import {
  AnswerView,
  languageOf,
  lineOf,
  Method,
  RequestForm,
} from '../live/parts';
import { parseRequests } from '../live/requests.mjs';
import { packed, unpacked } from '../live/share';
import { useExample } from '../live/useExample';

const GROUPS = [...new Set(EXAMPLES.map(({ group }) => group))];
const bySlug = (slug: string) => EXAMPLES.find((one) => one.slug === slug);

/** The engine as a workbench: examples, their files, requests and answers. */
export function Playground() {
  const [slug, setSlug] = useState(EXAMPLES[0].slug);
  const chosen = bySlug(slug) ?? EXAMPLES[0];
  const { files, log, error, progress, send, edit, open } = useExample(
    chosen.files,
  );
  const [saved, setSaved] = useState(() => parseRequests(chosen.requests));
  const [request, setRequest] = useState<Request>(saved[0]);
  const [file, setFile] = useState('mocks.yaml');
  const [shown, setShown] = useState<number>();
  const [isCopied, setCopied] = useState(false);

  const run = (wanted: Request) => {
    setShown(undefined);
    void send(wanted, files);
  };

  const choose = useCallback(
    (next: (typeof EXAMPLES)[number]) => {
      const requests = parseRequests(next.requests);
      setSlug(next.slug);
      setSaved(requests);
      setRequest(requests[0]);
      setFile(next.opens ?? 'mocks.yaml');
      setShown(undefined);
      open(next.files);
      void send(requests[0], next.files);
    },
    [open, send],
  );

  // What the address says: an example, or somebody's own mocks.
  const isOpened = useRef(false);
  useEffect(() => {
    if (isOpened.current) return;
    isOpened.current = true;
    const hash = location.hash.slice(1);
    if (!hash.startsWith('m=')) {
      choose(bySlug(hash) ?? EXAMPLES[0]);
      return;
    }
    unpacked(hash.slice(2)).then(
      (held) => {
        setSlug('');
        setSaved([held.request]);
        setRequest(held.request);
        open(held.files);
        void send(held.request, held.files);
      },
      () => choose(EXAMPLES[0]),
    );
  }, [choose, open, send]);

  const share = async () => {
    const isAsGiven = chosen.slug === slug && files === chosen.files;
    const hash = isAsGiven ? slug : `m=${await packed({ files, request })}`;
    history.replaceState(null, '', `#${hash}`);
    await navigator.clipboard.writeText(location.href);
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };

  const answer = log.find(({ id }) => id === shown) ?? log[0];
  const names = Object.keys(files);
  const current = names.includes(file) ? file : names[0];
  return (
    <main className="fm-pg">
      <nav className="fm-pg-side" aria-label="Examples">
        <h1>Playground</h1>
        <p>
          The real engine, running in this page. Nothing you type is sent
          anywhere.
        </p>
        <select
          aria-label="Example"
          value={slug}
          onChange={(event) => {
            const next = bySlug(event.target.value);
            if (next) choose(next);
          }}
        >
          {!slug && <option value="">Shared with you</option>}
          {EXAMPLES.map((one) => (
            <option key={one.slug} value={one.slug}>
              {one.name}
            </option>
          ))}
        </select>
        {GROUPS.map((group) => (
          <div className="fm-pg-group" key={group}>
            <h2>{group}</h2>
            {EXAMPLES.filter((one) => one.group === group).map((one) => (
              <button
                type="button"
                key={one.slug}
                aria-current={one.slug === slug}
                onClick={() => {
                  history.replaceState(null, '', `#${one.slug}`);
                  choose(one);
                }}
              >
                {one.name}
              </button>
            ))}
          </div>
        ))}
      </nav>

      <div className="fm-pg-main">
        <p className="fm-pg-about">
          {slug ? chosen.about : 'Mocks that somebody shared with you.'}
        </p>
        <div className="fm-pg-bench">
          <section className="fm-pg-pane" aria-label="Mocks">
            <header className="fm-lv-bar">
              <div className="fm-pg-files">
                {names.map((name) => (
                  <button
                    type="button"
                    key={name}
                    aria-pressed={name === current}
                    onClick={() => setFile(name)}
                  >
                    {name}
                  </button>
                ))}
              </div>
              <span className="fm-lv-tools">
                {slug && files !== chosen.files && (
                  <button type="button" onClick={() => choose(chosen)}>
                    Reset
                  </button>
                )}
                <button type="button" onClick={() => void share()}>
                  {isCopied ? 'Copied' : 'Copy link'}
                </button>
              </span>
            </header>
            <div className="fm-pg-source">
              <CodeEditor
                key={current}
                label={current}
                value={files[current] ?? ''}
                language={languageOf(current)}
                onChange={(text) => edit(current, text)}
                onRun={() => run(request)}
                hasNumbers
                wrongLine={error?.includes(current) ? lineOf(error) : undefined}
              />
            </div>
          </section>

          <section className="fm-pg-pane" aria-label="Requests">
            <div className="fm-lv-requests">
              <div className="fm-lv-saved">
                {saved.map((one) => (
                  <button
                    type="button"
                    key={`${one.title} ${one.method} ${one.path}`}
                    onClick={() => {
                      setRequest(one);
                      run(one);
                    }}
                  >
                    <Method name={one.method} />
                    {one.title ?? one.path}
                  </button>
                ))}
              </div>
              <RequestForm
                request={request}
                progress={progress}
                onChange={setRequest}
                onSend={() => run(request)}
              />
            </div>
            <div
              className="fm-pg-progress"
              data-busy={progress !== 'idle' || (answer?.isOpen ?? false)}
            />
            <AnswerView
              key={answer?.id}
              sent={answer}
              error={error}
              progress={progress}
            />
            {log.length > 1 && (
              <ol className="fm-pg-log" aria-label="Sent before">
                {log.map((one) => (
                  <li key={one.id}>
                    <button
                      type="button"
                      aria-current={!error && one.id === answer?.id}
                      onClick={() => setShown(one.id)}
                    >
                      <Method name={one.request.method} />
                      <span>{one.request.path}</span>
                      <span
                        className="fm-lv-code"
                        data-class={Math.floor((one.status ?? 400) / 100)}
                      >
                        {one.status ?? one.kind}
                      </span>
                    </button>
                  </li>
                ))}
              </ol>
            )}
          </section>
        </div>
      </div>
    </main>
  );
}
