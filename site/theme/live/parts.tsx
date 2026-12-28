import { useState } from 'react';
import type { CodeLanguage } from '../data/landingData';
import { CodeEditor } from './CodeEditor';
import type { Request } from './engine';
import { Download, ResponseBody, size } from './ResponseBody';
import type { Progress, Sent } from './useExample';

const METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'];
const REASONS: Record<number, string> = {
  200: 'OK',
  201: 'Created',
  202: 'Accepted',
  204: 'No Content',
  302: 'Found',
  304: 'Not Modified',
  400: 'Bad Request',
  401: 'Unauthorized',
  403: 'Forbidden',
  404: 'Not Found',
  409: 'Conflict',
  410: 'Gone',
  422: 'Unprocessable Content',
  429: 'Too Many Requests',
  500: 'Internal Server Error',
  503: 'Service Unavailable',
};

export function languageOf(name: string): CodeLanguage {
  if (name.endsWith('.graphql')) return 'graphql';
  return /\.ya?ml$/.test(name) ? 'yaml' : 'json';
}

/** The line that the engine complains about, if it says one. */
export function lineOf(error: string | undefined): number | undefined {
  const found = /line (\d+)/.exec(error ?? '');
  return found ? Number(found[1]) : undefined;
}

export function Method({ name }: { name: string }) {
  return (
    <span className="fm-lv-method" data-method={name}>
      {name}
    </span>
  );
}

interface RequestFormProps {
  request: Request;
  progress: Progress;
  onChange: (request: Request) => void;
  onSend: () => void;
}

export function RequestForm({
  request,
  progress,
  onChange,
  onSend,
}: RequestFormProps) {
  const hasBody = !['GET', 'HEAD', 'DELETE'].includes(request.method);
  return (
    <div className="fm-lv-form">
      <form
        className="fm-lv-line"
        onSubmit={(event) => {
          event.preventDefault();
          onSend();
        }}
      >
        <select
          aria-label="Method"
          data-method={request.method}
          value={request.method}
          onChange={(event) =>
            onChange({ ...request, method: event.target.value })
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
          autoCapitalize="off"
          onChange={(event) =>
            onChange({ ...request, path: event.target.value })
          }
        />
        <button type="submit" disabled={progress !== 'idle'}>
          Send
        </button>
      </form>
      {hasBody && (
        <div className="fm-lv-sent">
          <CodeEditor
            label="Body"
            placeholder="Body, if it has one"
            value={request.body}
            language="json"
            onChange={(body) => onChange({ ...request, body })}
            onRun={onSend}
          />
        </div>
      )}
    </div>
  );
}

interface AnswerProps {
  sent?: Sent;
  error?: string;
  progress: Progress;
}

/** What came back, or why nothing did. */
export function AnswerView({ sent, error, progress }: AnswerProps) {
  const [tab, setTab] = useState<'body' | 'headers'>('body');
  if (error) {
    return (
      <div className="fm-lv-answer">
        <div className="fm-lv-trouble" role="alert">
          <strong>The mocks do not load</strong>
          <pre>{error}</pre>
        </div>
      </div>
    );
  }
  if (!sent) {
    return (
      <div className="fm-lv-answer">
        <p className="fm-lv-hint">
          {progress === 'starting'
            ? 'Loading the engine. It is 4 MB, once.'
            : 'Send a request to see what the mocks answer.'}
        </p>
      </div>
    );
  }
  if (sent.kind !== 'response') {
    return (
      <div className="fm-lv-answer">
        <div className="fm-lv-trouble">
          <strong>
            {sent.kind === 'none'
              ? 'No mock answers this'
              : 'The connection broke'}
          </strong>
          <p>
            {sent.kind === 'none'
              ? `Nothing matches ${sent.request.method} ${sent.request.path}. A server answers 404.`
              : `That is what the mock ${sent.mockId} is for.`}
          </p>
        </div>
      </div>
    );
  }

  const status = sent.status ?? 200;
  const type = sent.headers?.['content-type'] ?? '';
  const headers = Object.entries(sent.headers ?? {}).filter(
    ([name]) => name !== 'x-mock-id',
  );
  const name = sent.request.path.split('?')[0].split('/').pop() || 'answer';
  return (
    <div className="fm-lv-answer">
      <div className="fm-lv-status">
        <span className="fm-lv-code" data-class={Math.floor(status / 100)}>
          {status} {REASONS[status]}
        </span>
        {sent.isOpen ? (
          <span className="fm-lv-open">streaming</span>
        ) : (
          <span>{size(sent.bytes.length)}</span>
        )}
        {sent.mockId && (
          <span className="fm-lv-by">
            by <span>{sent.mockId}</span>
          </span>
        )}
        <span className="fm-lv-tools">
          {(['body', 'headers'] as const).map((one) => (
            <button
              type="button"
              key={one}
              aria-pressed={tab === one}
              onClick={() => setTab(one)}
            >
              {one === 'body' ? 'Body' : `Headers ${headers.length}`}
            </button>
          ))}
          {sent.bytes.length > 0 && !sent.isOpen && (
            <Download type={type} bytes={sent.bytes} name={name} />
          )}
        </span>
      </div>
      {tab === 'headers' ? (
        <dl className="fm-lv-headers">
          {headers.map(([header, value]) => (
            <div key={header}>
              <dt>{header}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>
      ) : sent.bytes.length > 0 ? (
        <ResponseBody type={type} bytes={sent.bytes} />
      ) : (
        <p className="fm-lv-hint">{sent.isOpen ? 'Waiting…' : 'No body.'}</p>
      )}
    </div>
  );
}
