import { useSite } from '@rspress/core/runtime';
import { useCallback, useEffect, useRef, useState } from 'react';
import { type Answer, Example, type Request } from './engine';

export type Files = Record<string, string>;

/** A request that was sent, with what came back so far. */
export interface Sent extends Answer {
  id: number;
  request: Request;
  bytes: Uint8Array;
  isOpen: boolean;
}

export type Progress = 'idle' | 'starting' | 'sending';

const MOST_SENT = 30;

function joined(one: Uint8Array, two: Uint8Array): Uint8Array {
  const all = new Uint8Array(one.length + two.length);
  all.set(one);
  all.set(two, one.length);
  return all;
}

const wordOf = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

/** Mocks that are being edited, and the engine that answers with them. */
export function useExample(first: Files, wrap = (files: Files) => files) {
  const base = useSite().site.base;
  const [files, setFiles] = useState(first);
  const [log, setLog] = useState<Sent[]>([]);
  const [error, setError] = useState<string>();
  const [progress, setProgress] = useState<Progress>('idle');
  const engine = useRef<Promise<Example>>(undefined);
  const turn = useRef(0);
  const sent = useRef(0);
  const wrapped = useRef(wrap);
  wrapped.current = wrap;

  const stop = useCallback(() => {
    turn.current++;
    engine.current?.then(
      (example) => example.close(),
      () => {},
    );
    engine.current = undefined;
    setProgress('idle');
  }, []);
  useEffect(
    () => () => {
      turn.current++;
      engine.current?.then(
        (example) => example.close(),
        () => {},
      );
    },
    [],
  );

  const send = useCallback(
    async (request: Request, held: Files) => {
      const mine = ++turn.current;
      const id = ++sent.current;
      const isMine = () => turn.current === mine;
      setError(undefined);
      setProgress(engine.current ? 'sending' : 'starting');
      const update = (change: (one: Sent) => Sent) =>
        setLog((before) =>
          before.map((one) => (one.id === id ? change(one) : one)),
        );
      try {
        engine.current ??= Example.start(base, wrapped.current(held));
        const example = await engine.current;
        if (!isMine()) return;
        setProgress('sending');
        await example.send(request, (answer) => {
          if (!isMine()) return;
          const { piece } = answer;
          if (answer.kind === 'piece' && piece) {
            update((one) => ({ ...one, bytes: joined(one.bytes, piece) }));
          } else if (answer.kind === 'end') {
            update((one) => ({ ...one, isOpen: false }));
          } else {
            const one: Sent = {
              ...answer,
              id,
              request,
              bytes: answer.body ?? new Uint8Array(),
              isOpen: 'streamId' in answer,
            };
            setLog((before) => [one, ...before].slice(0, MOST_SENT));
          }
        });
      } catch (caught) {
        if (!isMine()) return;
        setError(wordOf(caught));
        engine.current = undefined;
      } finally {
        if (isMine()) setProgress('idle');
      }
    },
    [base],
  );

  /** What was created is gone with the mocks that it was created by. */
  const edit = useCallback(
    (name: string, text: string) => {
      stop();
      setError(undefined);
      setFiles((before) => ({ ...before, [name]: text }));
    },
    [stop],
  );

  const open = useCallback(
    (next: Files) => {
      stop();
      setFiles(next);
      setLog([]);
      setError(undefined);
    },
    [stop],
  );

  return { files, log, error, progress, send, edit, open };
}
