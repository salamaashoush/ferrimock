import { useEffect, useMemo } from 'react';
import { CodeView } from '../components/CodeView';

interface ResponseBodyProps {
  type: string;
  bytes: Uint8Array;
}

const EXTENSIONS: Record<string, string> = {
  'application/pdf': 'pdf',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document':
    'docx',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet': 'xlsx',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation':
    'pptx',
  'image/svg+xml': 'svg',
  'audio/mpeg': 'mp3',
  'text/plain': 'txt',
  'text/calendar': 'ics',
};

export function size(bytes: number): string {
  if (bytes < 1000) return `${bytes} bytes`;
  return bytes < 1e6
    ? `${(bytes / 1000).toFixed(1)} kB`
    : `${(bytes / 1e6).toFixed(1)} MB`;
}

/** Pretty JSON, or the text as it is where it is none. */
function pretty(text: string): { text: string; isJson: boolean } {
  try {
    return { text: JSON.stringify(JSON.parse(text), null, 2), isJson: true };
  } catch {
    return { text, isJson: false };
  }
}

/** What a language model says in a stream, put together. */
function spoken(events: string): string {
  let text = '';
  for (const line of events.split('\n')) {
    if (!line.startsWith('data: {')) continue;
    try {
      const data = JSON.parse(line.slice(6));
      text += data.choices?.[0]?.delta?.content ?? '';
    } catch {
      // The end of it is still on its way.
    }
  }
  return text;
}

const isText = (bytes: Uint8Array) => !bytes.subarray(0, 512).includes(0);

function useUrl(bytes: Uint8Array, media: string): string {
  const url = useMemo(
    () => URL.createObjectURL(new Blob([bytes as BlobPart], { type: media })),
    [bytes, media],
  );
  useEffect(() => () => URL.revokeObjectURL(url), [url]);
  return url;
}

const mediaOf = (type: string) => type.split(';')[0].trim();

interface DownloadProps extends ResponseBodyProps {
  /** Its name, to which an extension is added where it has none. */
  name: string;
}

export function Download({ type, bytes, name }: DownloadProps) {
  const media = mediaOf(type);
  const url = useUrl(bytes, media);
  const extension = EXTENSIONS[media] ?? media.split('/')[1] ?? 'bin';
  return (
    <a
      className="fm-lv-link"
      href={url}
      download={/\.\w+$/.test(name) ? name : `${name}.${extension}`}
    >
      Download
    </a>
  );
}

/** An answer as what it is: a picture, a document, sound, or text. */
export function ResponseBody({ type, bytes }: ResponseBodyProps) {
  const media = mediaOf(type);
  const url = useUrl(bytes, media);

  const [kind] = media.split('/');
  let shown: React.ReactNode = null;
  if (kind === 'image') {
    shown = <img src={url} alt="What the mock answered" />;
  } else if (media === 'application/pdf') {
    shown = <iframe src={`${url}#view=FitH`} title="The document" />;
  } else if (kind === 'audio') {
    // biome-ignore lint/a11y/useMediaCaption: a melody has no words
    shown = <audio src={url} controls />;
  } else if (kind === 'video') {
    shown = <video src={url} controls muted />;
  } else if (media === 'text/html') {
    shown = <iframe src={url} title="The page" sandbox="" />;
  } else if (isText(bytes)) {
    const { text, isJson } = pretty(new TextDecoder().decode(bytes));
    const most = 20_000;
    const code = text.length > most ? `${text.slice(0, most)}\n…` : text;
    shown = isJson ? (
      <CodeView code={code} language="json" showLineNumbers={false} />
    ) : (
      <>
        {media === 'text/event-stream' && spoken(text) && (
          <p className="fm-lv-spoken">{spoken(text)}</p>
        )}
        <pre className="fm-lv-text">{code}</pre>
      </>
    );
  }
  return (
    <div className="fm-lv-body" data-kind={kind}>
      {shown ?? (
        <p className="fm-lv-hint">
          {size(bytes.length)} that a browser does not show. Download it to open
          it.
        </p>
      )}
    </div>
  );
}
