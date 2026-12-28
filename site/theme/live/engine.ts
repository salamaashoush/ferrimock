/** Talks to `public/live/worker.js`, where the engine of an example runs. */

import { bodyOf } from './requests.mjs';

export interface Answer {
  kind: 'response' | 'error' | 'passthrough' | 'none' | 'piece' | 'end';
  mockId?: string;
  status?: number;
  headers?: Record<string, string>;
  body?: Uint8Array;
  took?: number;
  piece?: Uint8Array;
}

export interface Request {
  title?: string;
  method: string;
  path: string;
  headers: Record<string, string>;
  body: string;
}

interface Waiting {
  tell: (value: unknown) => void;
  resolve: () => void;
  reject: (error: Error) => void;
}

let compiled: Promise<WebAssembly.Module> | undefined;

/** Fetched and compiled once for all examples of a visit. */
function compile(base: string): Promise<WebAssembly.Module> {
  compiled ??= (async () => {
    const response = await fetch(`${base}live/ferrimock_wasm_bg.wasm`);
    if (!response.ok) throw new Error(`the engine: HTTP ${response.status}`);
    return WebAssembly.compile(await response.arrayBuffer());
  })().catch((error) => {
    compiled = undefined;
    throw error;
  });
  return compiled;
}

export class Example {
  private readonly waiting = new Map<number, Waiting>();
  private next = 0;

  private constructor(private readonly worker: Worker) {
    worker.onmessage = ({ data }) => {
      const held = this.waiting.get(data.id);
      if (!held) return;
      if (data.error === undefined) held.tell(data.value);
      if (!data.done) return;
      this.waiting.delete(data.id);
      if (data.error === undefined) held.resolve();
      else held.reject(new Error(data.error));
    };
    worker.onerror = (event) => {
      const error = new Error(event.message || 'the engine did not start');
      for (const held of this.waiting.values()) held.reject(error);
      this.waiting.clear();
    };
  }

  static async start(
    base: string,
    files: Record<string, string>,
  ): Promise<Example> {
    const module = await compile(base);
    const worker = new Worker(`${base}live/worker.js`, { type: 'module' });
    const example = new Example(worker);
    try {
      await example.call('start', { module, given: files }, () => {});
    } catch (error) {
      example.close();
      throw error;
    }
    return example;
  }

  private call(
    action: string,
    rest: object,
    tell: (value: unknown) => void,
  ): Promise<void> {
    const id = this.next++;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { tell, resolve, reject });
      this.worker.postMessage({ id, action, ...rest });
    });
  }

  send(request: Request, tell: (answer: Answer) => void): Promise<void> {
    const headers = { ...request.headers };
    const has = (name: string) =>
      Object.keys(headers).some((held) => held.toLowerCase() === name);
    if (request.body && !has('content-type')) {
      headers['content-type'] = 'application/json';
    }
    const body = bodyOf(request);
    return this.call('send', { ...request, headers, body }, (value) =>
      tell(value as Answer),
    );
  }

  async fake(generator: string, args: object): Promise<unknown> {
    let made: unknown;
    await this.call('fake', { generator, args }, (value) => {
      made = value;
    });
    return made;
  }

  close(): void {
    this.worker.terminate();
    for (const held of this.waiting.values()) {
      held.reject(new Error('stopped'));
    }
    this.waiting.clear();
  }
}
