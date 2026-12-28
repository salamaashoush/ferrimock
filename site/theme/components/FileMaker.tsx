import { useSite } from '@rspress/core/runtime';
import { useEffect, useRef, useState } from 'react';
import { Example } from '../live/engine';
import { Download, ResponseBody, size } from '../live/ResponseBody';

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
    <section className="fm-lv" aria-label="Make a file">
      <header className="fm-lv-bar">
        <span className="fm-lv-name">Make a file in this page</span>
      </header>
      <div className="fm-lv-requests">
        <div className="fm-lv-saved">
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
        <div className="fm-lv-form">
          <form
            className="fm-lv-line"
            onSubmit={(event) => {
              event.preventDefault();
              void make(name);
            }}
          >
            <input
              aria-label="Name of the file"
              value={name}
              spellCheck={false}
              autoCapitalize="off"
              onChange={(event) => setName(event.target.value)}
            />
            <button type="submit" disabled={isBusy}>
              {isBusy ? 'Making…' : 'Make'}
            </button>
          </form>
          <textarea
            className="fm-lv-data"
            aria-label="Data"
            rows={2}
            value={data}
            spellCheck={false}
            placeholder='Your data, if you like: {"customer": "Ada", "items": [{"name": "Tea", "price": 3}]}'
            onChange={(event) => setData(event.target.value)}
          />
        </div>
      </div>
      {error && (
        <div className="fm-lv-answer">
          <div className="fm-lv-trouble" role="alert">
            <strong>That file cannot be made</strong>
            <pre>{error}</pre>
          </div>
        </div>
      )}
      {made && (
        <div className="fm-lv-answer">
          <div className="fm-lv-status">
            <span className="fm-lv-code" data-class="2">
              {made.name}
            </span>
            <span>{size(made.bytes.length)}</span>
            <span className="fm-lv-tools">
              <Download type={made.type} bytes={made.bytes} name={made.name} />
            </span>
          </div>
          <ResponseBody key={made.name} type={made.type} bytes={made.bytes} />
        </div>
      )}
    </section>
  );
}

export default FileMaker;
