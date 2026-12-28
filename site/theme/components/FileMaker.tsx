import { useSite } from '@rspress/core/runtime';
import { useEffect, useRef, useState } from 'react';
import { Example } from '../live/engine';
import { ResponseBody } from '../live/ResponseBody';

interface Made {
  name: string;
  type: string;
  bytes: Uint8Array;
}

const NAMES = [
  'invoice.pdf',
  'sea.jpg',
  'orders.xlsx',
  'donut.svg',
  'report.docx',
  'clip.mp4',
  'melody.wav',
  'dashboard.png',
  'menu.pdf',
  'customers.csv',
  'meeting.ics',
  'backup.zip',
];

/** `fake_file` in the page: a name in, the file out. */
export function FileMaker() {
  const base = useSite().site.base;
  const [name, setName] = useState('invoice.pdf');
  const [data, setData] = useState('');
  const [made, setMade] = useState<Made>();
  const [error, setError] = useState<string>();
  const [isBusy, setBusy] = useState(false);
  const engine = useRef<Promise<Example>>(undefined);

  useEffect(
    () => () => {
      engine.current?.then(
        (example) => example.close(),
        () => {},
      );
    },
    [],
  );

  const make = async (wanted: string) => {
    setBusy(true);
    setError(undefined);
    try {
      const about = data.trim() ? JSON.parse(data) : undefined;
      engine.current ??= Example.start(base, {});
      const uri = await (await engine.current).fake('file_data_uri', {
        name: wanted,
        ...(about === undefined ? {} : { data: about }),
      });
      const response = await fetch(String(uri));
      setMade({
        name: wanted,
        type: response.headers.get('content-type') ?? '',
        bytes: new Uint8Array(await response.arrayBuffer()),
      });
    } catch (caught) {
      setMade(undefined);
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="fm-live" aria-label="Make a file">
      <header className="fm-live-bar">
        <span>Make a file in this page</span>
      </header>
      <div className="fm-live-chips">
        {NAMES.map((one) => (
          <button
            type="button"
            key={one}
            onClick={() => {
              setName(one);
              void make(one);
            }}
          >
            {one}
          </button>
        ))}
      </div>
      <form
        className="fm-live-request"
        onSubmit={(event) => {
          event.preventDefault();
          void make(name);
        }}
      >
        <input
          aria-label="Name of the file"
          value={name}
          spellCheck={false}
          onChange={(event) => setName(event.target.value)}
        />
        <button type="submit" disabled={isBusy}>
          {isBusy ? 'Making…' : 'Make'}
        </button>
      </form>
      <textarea
        className="fm-live-sent"
        aria-label="Data"
        rows={2}
        value={data}
        spellCheck={false}
        placeholder='Data, if you like: {"customer": "Ada", "items": [{"name": "Tea", "price": 3}]}'
        onChange={(event) => setData(event.target.value)}
      />
      <div className="fm-live-answer" aria-live="polite">
        {error && <pre className="fm-live-error">{error}</pre>}
        {made && (
          <ResponseBody
            key={made.name}
            type={made.type}
            bytes={made.bytes}
            name={made.name}
          />
        )}
        {!made && !error && (
          <p className="fm-live-hint">
            The first one loads the engine, 4 MB. Nothing is sent anywhere.
          </p>
        )}
      </div>
    </section>
  );
}

export default FileMaker;
