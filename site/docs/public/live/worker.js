// The engine of an example. Each example has a worker of its own, so that one
// knows nothing of the records and mocks of another, and one that never ends
// can be thrown away.

import init, * as engine from './ferrimock_wasm.js';

const files = new Map();
const name = (path) => path.replace(/^(\.?\/)+/, '');
let mocks;

const actions = {
  async start({ module, given }) {
    await init({ module_or_path: module });
    engine.readFilesWith(async (path) => {
      const text = files.get(name(path));
      if (text === undefined) throw new Error('this example has no such file');
      return new TextEncoder().encode(text);
    });
    mocks = new engine.Engine();
    for (const [path, text] of Object.entries(given))
      files.set(name(path), text);
    if (files.has('mocks.yaml')) await mocks.loadFile('mocks.yaml');
    return mocks.listMocks();
  },

  async send({ method, path, headers, body }, tell) {
    const url = new URL(path, 'http://localhost');
    const query = url.search ? url.search.slice(1) : undefined;
    const bytes = body ? new TextEncoder().encode(body) : undefined;
    const began = performance.now();
    const answer = await mocks.answer(
      method,
      url.pathname,
      query,
      { host: 'localhost', ...headers },
      bytes,
      undefined,
      [],
    );
    if (!answer) return { kind: 'none' };
    const took = performance.now() - began;
    if (answer.streamId === undefined) return { ...answer, took };
    tell({ ...answer, took });
    for (;;) {
      const piece = await mocks.readStream(answer.streamId);
      if (!piece) return { kind: 'end' };
      tell({ kind: 'piece', piece });
    }
  },

  fake({ generator, args }) {
    return engine.fake(generator, args);
  },
};

self.onmessage = async ({ data: { id, action, ...rest } }) => {
  try {
    const tell = (value) => self.postMessage({ id, value });
    self.postMessage({
      id,
      value: await actions[action](rest, tell),
      done: true,
    });
  } catch (error) {
    self.postMessage({
      id,
      error: String(error?.message ?? error),
      done: true,
    });
  }
};
