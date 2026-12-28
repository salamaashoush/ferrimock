import { useCallback, useMemo, useState } from 'react';
import { CodeEditor } from '../live/CodeEditor';
import type { Request } from '../live/engine';
import {
  AnswerView,
  languageOf,
  lineOf,
  Method,
  RequestForm,
} from '../live/parts';
import { parseRequests, templateMock } from '../live/requests.mjs';
import { type Files, useExample } from '../live/useExample';

interface LiveProps {
  source?: string;
  lang?: string;
  requests?: string;
}

const ROOT: Request = { method: 'GET', path: '/', headers: {}, body: '' };

/** A sample of the documentation, which can be changed and run. */
export function Live({ source = '', lang = 'yaml', requests = '' }: LiveProps) {
  const isTemplate = lang !== 'yaml';
  const name = isTemplate ? 'template' : 'mocks.yaml';
  const first = useMemo<Files>(() => ({ [name]: source }), [name, source]);
  const given = useMemo(() => {
    const parsed = parseRequests(requests);
    return parsed.length > 0 ? parsed : [ROOT];
  }, [requests]);
  const wrap = useCallback(
    (files: Files) =>
      isTemplate ? { 'mocks.yaml': templateMock(files.template) } : files,
    [isTemplate],
  );
  const example = useExample(first, wrap);
  const { files, log, error, progress, send, edit, open } = example;
  const [request, setRequest] = useState(given[0]);

  // Whoever reads the page as Markdown gets the example, and not its buttons.
  if (process.env.__SSR_MD__) {
    return <pre data-lang={lang}>{source}</pre>;
  }

  const run = () => void send(request, files);
  const isChanged = files[name] !== source;
  const hasRun = log.length > 0 || error !== undefined || progress !== 'idle';
  return (
    <section className="fm-lv" aria-label="Example to run">
      <header className="fm-lv-bar">
        <span className="fm-lv-name">{name}</span>
        <span className="fm-lv-tools">
          {(isChanged || log.length > 0) && (
            <button
              type="button"
              onClick={() => {
                open(first);
                setRequest(given[0]);
              }}
            >
              Reset
            </button>
          )}
          {isTemplate && (
            <button
              type="button"
              className="fm-lv-run"
              disabled={progress !== 'idle'}
              onClick={run}
            >
              Render
            </button>
          )}
        </span>
      </header>
      <div className="fm-lv-source">
        <CodeEditor
          label={name}
          value={files[name] ?? ''}
          language={languageOf(name)}
          onChange={(text) => edit(name, text)}
          onRun={run}
          wrongLine={isTemplate ? undefined : lineOf(error)}
        />
      </div>
      {!isTemplate && (
        <div className="fm-lv-requests">
          {given.length > 1 && (
            <div className="fm-lv-saved">
              {given.map((one) => (
                <button
                  type="button"
                  key={`${one.title} ${one.method} ${one.path}`}
                  onClick={() => {
                    setRequest(one);
                    void send(one, files);
                  }}
                >
                  <Method name={one.method} />
                  {one.title ?? one.path}
                </button>
              ))}
            </div>
          )}
          <RequestForm
            request={request}
            progress={progress}
            onChange={setRequest}
            onSend={run}
          />
        </div>
      )}
      {hasRun && (
        <AnswerView
          key={log[0]?.id}
          sent={log[0]}
          error={error}
          progress={progress}
        />
      )}
    </section>
  );
}

export default Live;
