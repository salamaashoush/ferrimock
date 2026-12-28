import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { useEffect, useState } from 'react';
import { useScene } from './useScene';

/** Made by `ferrimock fake image`: file, width at a height of 440, what it is. */
const WALL: Array<Array<[string, number, string]>> = [
  [
    ['sea', 660, 'photo'],
    ['ada', 440, 'person'],
    ['screen', 660, 'screenshot'],
    ['food', 440, 'food'],
    ['map', 550, 'map'],
    ['invoice', 330, 'document'],
    ['chart', 629, 'chart'],
    ['cover', 440, 'cover'],
    ['blue', 550, 'blueprint'],
    ['qr', 440, 'qr, and it scans'],
  ],
  [
    ['term', 688, 'terminal'],
    ['product', 440, 'product'],
    ['floor', 550, 'floorplan'],
    ['hills', 660, 'photo'],
    ['scan', 330, 'scan'],
    ['lin', 440, 'person'],
    ['diag', 629, 'diagram'],
    ['badge', 688, 'badge'],
    ['heat', 629, 'heatmap'],
    ['wave', 880, 'waveform'],
  ],
];

const FORMATS =
  'pdf docx xlsx pptx odt rtf epub csv tsv json ndjson yaml xml sql html md txt png jpeg webp gif bmp ico svg mp3 wav mp4 mov eml ics vcf srt vtt geojson kml gpx log zip tar tgz gz bin env'.split(
    ' ',
  );

interface Protocol {
  name: string;
  /** What is said before the connection breaks, when it asks, and after. */
  log: [string, string, string];
}

const PROTOCOLS: Protocol[] = [
  {
    name: 'tus',
    log: [
      'PATCH /files/7f3a   Upload-Offset: 0',
      'HEAD /files/7f3a    Upload-Offset: 5000000',
      'PATCH /files/7f3a   Upload-Offset: 5000000',
    ],
  },
  {
    name: 'IETF draft',
    log: [
      'PATCH /files/7f3a   upload-offset: 0',
      'HEAD /files/7f3a    upload-offset: 5000000',
      'PATCH /files/7f3a   upload-offset: 5000000',
    ],
  },
  {
    name: 'Google Cloud',
    log: [
      'PUT  bytes 0-7999999/8000000',
      'PUT  bytes */8000000   308, range: 0-4999999',
      'PUT  bytes 5000000-7999999/8000000',
    ],
  },
];

const BREAK = 62.5;

function UploadScene() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>();
  const [which, setWhich] = useState(0);
  const [step, setStep] = useState(3);
  const isMoving = isShown && !isStill;

  useEffect(() => {
    if (!isMoving) {
      setStep(3);
      return;
    }
    const timers: number[] = [];
    const play = () => {
      setStep(0);
      const at: Array<[number, number]> = [
        [80, 1],
        [2100, 2],
        [3500, 3],
      ];
      for (const [wait, next] of at) {
        timers.push(window.setTimeout(() => setStep(next), wait));
      }
      timers.push(
        window.setTimeout(() => {
          setWhich((now) => (now + 1) % PROTOCOLS.length);
          play();
        }, 7000),
      );
    };
    play();
    return () => timers.forEach(window.clearTimeout);
  }, [isMoving]);

  const protocol = PROTOCOLS[which] ?? PROTOCOLS[0];
  const done = step === 0 ? 0 : step < 3 ? BREAK : 100;
  return (
    <div className={`fm-upload is-step-${step}`} ref={ref}>
      <div className="fm-upload-top">
        <span>photo.png, 8 MB</span>
        <span className="fm-upload-by">
          {PROTOCOLS.map((item, index) => (
            <i key={item.name} className={index === which ? 'is-on' : ''}>
              {item.name}
            </i>
          ))}
        </span>
      </div>
      <div className="fm-upload-rail">
        <div style={{ width: `${done}%` }} />
        <span aria-hidden="true" style={{ left: `${BREAK}%` }} />
      </div>
      <ol>
        {protocol?.log.map((line, index) => (
          <li key={line} className={step > index ? 'is-said' : ''}>
            <code>{line}</code>
            <span>
              {index === 0
                ? 'the connection breaks at 5 MB'
                : index === 1
                  ? 'how far did it come?'
                  : 'and it goes on from there'}
            </span>
          </li>
        ))}
      </ol>
    </div>
  );
}

export function FilesSection() {
  return (
    <section className="fm-section fm-files" aria-label="Files and uploads">
      <div className="fm-container">
        <div className="fm-scene-head">
          <span className="fm-eyebrow">Files, both ways</span>
          <h2 className="fm-scene-title">
            Nobody drew these. <em>ferrimock did.</em>
          </h2>
          <p className="fm-section-desc">
            Pictures and documents that look like what they stand for, in 43
            formats, made of your data and the same for the same seed.
          </p>
        </div>
      </div>

      <div className="fm-wall">
        {WALL.map((row, index) => (
          <div key={row[0]?.[0]} className={`fm-wall-row is-${index}`}>
            {[0, 1].map((copy) => (
              <div key={copy} className="fm-wall-half" aria-hidden={copy === 1}>
                {row.map(([file, width, kind]) => (
                  <figure key={file}>
                    <img
                      src={withBase(`/gallery/${file}.webp`)}
                      width={width}
                      height={440}
                      alt={copy ? '' : `A made-up ${kind}`}
                      loading="lazy"
                      decoding="async"
                    />
                    <figcaption>{kind}</figcaption>
                  </figure>
                ))}
              </div>
            ))}
          </div>
        ))}
      </div>

      <div className="fm-container">
        <div className="fm-files-pair">
          <div className="fm-files-card">
            <h3>Any format, by its name</h3>
            <pre className="fm-files-cmd">
              <code>
                <span>$</span> ferrimock fake file invoice.docx
              </code>
            </pre>
            <p className="fm-formats">
              {FORMATS.map((format) => (
                <span key={format}>{format}</span>
              ))}
            </p>
            <Link href="/concepts/files">
              Make one in the page <span aria-hidden="true">→</span>
            </Link>
          </div>
          <div className="fm-files-card">
            <h3>Uploads that break, on purpose</h3>
            <p>
              Presigned URLs, parts, forms and resumable uploads. With{' '}
              <code>interrupt: 5MB</code> each one breaks off once, so you see
              whether your client goes on.
            </p>
            <UploadScene />
            <Link href="/concepts/files#a-place-for-uploads">
              S3, tus, the IETF draft and Google Cloud{' '}
              <span aria-hidden="true">→</span>
            </Link>
          </div>
        </div>
      </div>
    </section>
  );
}
