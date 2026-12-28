import { useSite } from '@rspress/core/runtime';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { CodeLanguage } from '../data/landingData';
import { CodeEditor } from '../live/CodeEditor';
import { type Answer, Example, type Request } from '../live/engine';
import { ResponseBody, size } from '../live/ResponseBody';
import { parseRequests, templateMock } from '../live/requests.mjs';

interface LiveProps {
  source?: string;
  lang?: string;
  requests?: string;
  /** `mocks.yaml` and what it names, instead of `source`. */
  files?: Record<string, string>;
  /** Run the first request at once. */
  autoRun?: boolean;
}

interface Shown extends Answer {
  request: string;
  bytes: Uint8Array;
  isOpen: boolean;
}

const METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE'];
const ROOT: Request = { method: 'GET', path: '/', headers: {}, body: '' };

function joined(one: Uint8Array, two: Uint8Array): Uint8Array {
  const all = new Uint8Array(one.length + two.length);
  all.set(one);
  all.set(two, one.length);
  return all;
}

const wordOf = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

/** Mocks to change, and requests to send them, with the engine in the page. */
export function Live({
  source = '',
  lang = 'yaml',
  requests = '',
  files,
  autoRun = false,
}: LiveProps) {
  const base = useSite().site.base;
  const isTemplate = lang !== 'yaml';
  const given = useMemo(() => {
    const parsed = parseRequests(requests);
    return parsed.length > 0 ? parsed : [ROOT];
  }, [requests]);

  const all = useMemo<Record<string, string>>(
    () => files ?? { [isTemplate ? 'template' : 'mocks.yaml']: source },
    [files, isTemplate, source],
  );
  const [texts, setTexts] = useState<Record<string, string>>(all);
  const names = Object.keys(all);
  const [open, setOpen] = useState(names[0]);
  const [request, setRequest] = useState<Request>(given[0]);
  const [shown, setShown] = useState<Shown>();
  const [error, setError] = useState<string>();
  const [state, setState] = useState<'idle' | 'starting' | 'sending'>('idle');

  const engine = useRef<Promise<Example>>(undefined);
  const turn = useRef(0);

  const stop = useCallback(() => {
    turn.current++;
    engine.current?.then(
      (example) => example.close(),
      () => {},
    );
    engine.current = undefined;
  }, []);
  useEffect(() => stop, [stop]);

  const send = useCallback(
    async (wanted: Request, held: Record<string, string>) => {
      const mine = ++turn.current;
      const isMine = () => turn.current === mine;
      setError(undefined);
      setState(engine.current ? 'sending' : 'starting');
      try {
        engine.current ??= Example.start(
          base,
          isTemplate
            ? { ...held, 'mocks.yaml': templateMock(held.template) }
            : held,
        );
        const example = await engine.current;
        if (!isMine()) return;
        setState('sending');
        await example.send(wanted, (answer) => {
          if (!isMine()) return;
          setShown((before) => {
            if (answer.kind === 'piece' && before && answer.piece) {
              return { ...before, bytes: joined(before.bytes, answer.piece) };
            }
            if (answer.kind === 'end' && before) {
              return { ...before, isOpen: false };
            }
            return {
              ...answer,
              request: `${wanted.method} ${wanted.path}`,
              bytes: answer.body ?? new Uint8Array(),
              isOpen: 'streamId' in answer,
            };
          });
        });
      } catch (caught) {
        if (!isMine()) return;
        setShown(undefined);
        setError(wordOf(caught));
        engine.current = undefined;
      } finally {
        if (isMine()) setState('idle');
      }
    },
    [base, isTemplate],
  );

  // Another example, from the list of the playground.
  const first = useRef(true);
  useEffect(() => {
    if (first.current && !autoRun) {
      first.current = false;
      return;
    }
    first.current = false;
    stop();
    setTexts(all);
    setOpen(Object.keys(all)[0]);
    setRequest(given[0]);
    setShown(undefined);
    setError(undefined);
    if (autoRun) void send(given[0], all);
  }, [all, given, autoRun, send, stop]);

  const change = (name: string, text: string) => {
    // What was created is gone with the mocks that it was created by.
    stop();
    setState('idle');
    setTexts((before) => ({ ...before, [name]: text }));
  };
  const reset = () => {
    stop();
    setState('idle');
    setTexts(all);
    setRequest(given[0]);
    setShown(undefined);
    setError(undefined);
  };

  const run = () => void send(request, texts);
  const type = shown?.headers?.['content-type'] ?? '';
  const isBusy = state !== 'idle';
  const label = { idle: 'Run', starting: 'Loading…', sending: 'Running…' }[
    state
  ];
  const language: CodeLanguage = open.endsWith('.graphql')
    ? 'graphql'
    : isTemplate
      ? 'json'
      : 'yaml';

  // Whoever reads the page as Markdown gets the example, and not its buttons.
  if (process.env.__SSR_MD__) {
    return <pre data-lang={lang}>{source}</pre>;
  }
  return (
    <section className="fm-live" aria-label="Example to run">
      <header className="fm-live-bar">
        <div className="fm-live-tabs">
          {names.map((name) => (
            <button
              type="button"
              key={name}
              aria-pressed={name === open}
              onClick={() => setOpen(name)}
            >
              {name}
            </button>
          ))}
        </div>
        <button type="button" className="fm-live-reset" onClick={reset}>
          Reset
        </button>
      </header>
      <CodeEditor
        label={open}
        value={texts[open] ?? ''}
        language={language}
        onChange={(text) => change(open, text)}
        onRun={run}
      />
      {given.length > 1 && (
        <div className="fm-live-chips">
          {given.map((one) => (
            <button
              type="button"
              key={`${one.title} ${one.method} ${one.path}`}
              onClick={() => {
                setRequest(one);
                void send(one, texts);
              }}
            >
              {one.title ?? `${one.method} ${one.path}`}
            </button>
          ))}
        </div>
      )}
      <form
        className="fm-live-request"
        onSubmit={(event) => {
          event.preventDefault();
          run();
        }}
      >
        <select
          aria-label="Method"
          value={request.method}
          onChange={(event) =>
            setRequest({ ...request, method: event.target.value })
          }
        >
          {METHODS.map((method) => (
            <option key={method}>{method}</option>
          ))}
        </select>
        <input
          aria-label="Path"
          value={request.path}
          spellCheck={false}
          onChange={(event) =>
            setRequest({ ...request, path: event.target.value })
          }
        />
        <button type="submit" disabled={isBusy}>
          {label}
        </button>
      </form>
      {request.method !== 'GET' && request.method !== 'DELETE' && (
        <textarea
          className="fm-live-sent"
          aria-label="Body"
          rows={Math.min(8, request.body.split('\n').length)}
          value={request.body}
          spellCheck={false}
          placeholder="Body"
          onChange={(event) =>
            setRequest({ ...request, body: event.target.value })
          }
        />
      )}
      <div className="fm-live-answer" aria-live="polite">
        {error && <pre className="fm-live-error">{error}</pre>}
        {shown?.kind === 'none' && (
          <pre className="fm-live-error">
            No mock answers {shown.request}. A server says 404 here.
          </pre>
        )}
        {shown?.kind === 'error' && (
          <pre className="fm-live-error">
            The connection broke, as `{shown.mockId}` says.
          </pre>
        )}
        {shown?.kind === 'response' && (
          <>
            <p className="fm-live-status">
              <strong data-bad={(shown.status ?? 200) >= 400}>
                {shown.status}
              </strong>
              {type && <span>{type.split(';')[0]}</span>}
              <span>{size(shown.bytes.length)}</span>
              {shown.mockId && <span>answered by {shown.mockId}</span>}
              {shown.isOpen && <span>streaming…</span>}
            </p>
            {shown.bytes.length > 0 && (
              <ResponseBody type={type} bytes={shown.bytes} name="answer" />
            )}
          </>
        )}
        {!shown && !error && (
          <p className="fm-live-hint">
            {state === 'starting'
              ? 'Loading the engine, 4 MB, once for all examples.'
              : 'Change anything and press Run. The engine runs in this page.'}
          </p>
        )}
      </div>
    </section>
  );
}

export default Live;
