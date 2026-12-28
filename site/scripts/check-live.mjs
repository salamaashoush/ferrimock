#!/usr/bin/env bun
/**
 * Runs what a reader can run: every example of the playground, and every code
 * block marked `live`, each in the worker that a page uses.
 *
 *   scripts/build-wasm.sh site && bun site/scripts/check-live.mjs
 */

import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { EXAMPLES } from '../theme/live/examples.mjs';
import {
  bodyOf,
  parseRequests,
  templateMock,
} from '../theme/live/requests.mjs';

const site = join(import.meta.dir, '..');
const live = join(site, 'docs/public/live');
const module = await WebAssembly.compile(
  readFileSync(join(live, 'ferrimock_wasm_bg.wasm')),
);

const cases = EXAMPLES.map(({ name, files, requests }) => ({
  name,
  files,
  requests,
}));
const block =
  /^```(\w+) live\n([\s\S]*?)^```\n(?:\s*^```http\n([\s\S]*?)^```$)?/gm;
for (const path of readdirSync(join(site, 'docs'), { recursive: true })) {
  if (!/\.mdx?$/.test(path)) continue;
  const text = readFileSync(join(site, 'docs', path), 'utf8');
  for (const [, lang, source, requests = 'GET /'] of text.matchAll(block)) {
    const line = text.slice(0, text.indexOf(source)).split('\n').length;
    const mocks = lang === 'yaml' ? source : templateMock(source);
    cases.push({
      name: `${relative('.', path)}:${line}`,
      files: { 'mocks.yaml': mocks },
      requests,
    });
  }
}

function open() {
  const worker = new Worker(join(live, 'worker.js'), { type: 'module' });
  let next = 0;
  const waiting = new Map();
  worker.onmessage = ({ data }) => {
    const held = waiting.get(data.id);
    if (data.error !== undefined) held.reject(new Error(data.error));
    held.values.push(data.value);
    if (data.done) held.resolve(held.values);
  };
  return {
    close: () => worker.terminate(),
    call: (action, rest) =>
      new Promise((resolve, reject) => {
        const id = next++;
        waiting.set(id, { resolve, reject, values: [] });
        worker.postMessage({ id, action, ...rest });
      }),
  };
}

let failed = 0;
for (const { name, files, requests } of cases) {
  const engine = open();
  const said = [];
  try {
    await engine.call('start', { module, given: files });
    for (const request of parseRequests(requests)) {
      const headers = {
        'content-type': 'application/json',
        ...request.headers,
      };
      const answers = await engine.call('send', {
        ...request,
        headers,
        body: bodyOf(request),
      });
      const [answer] = answers;
      const what = `${request.method} ${request.path}`;
      if (answer.kind !== 'response')
        throw new Error(`${what}: ${answer.kind}`);
      if (
        answer.status >= 500 &&
        !files['mocks.yaml'].includes(answer.status)
      ) {
        const text = new TextDecoder().decode(answer.body);
        throw new Error(`${what}: ${answer.status} ${text}`);
      }
      const pieces = answers.length > 2 ? `, ${answers.length - 2} pieces` : '';
      said.push(`${answer.status}${pieces}`);
      if (process.argv.includes('--show')) {
        const body = answers.map(
          (one) => one.body ?? one.piece ?? new Uint8Array(),
        );
        const text = body
          .map((part) => new TextDecoder().decode(part))
          .join('');
        console.log(`--- ${what}\n${text.slice(0, 700)}`);
      }
    }
    console.log(`ok    ${name}: ${said.join(', ')}`);
  } catch (error) {
    failed++;
    console.log(`FAIL  ${name}: ${error.message}`);
  }
  engine.close();
}
process.exit(failed ? 1 : 0);
