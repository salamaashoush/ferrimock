/** The WebAssembly engine, which has to be fetched before anything can use it. */

import init, * as wasm from "../../wasm/ferrimock_wasm.js";

export type WasmSource = string | URL | Request | Response | BufferSource | WebAssembly.Module;

let loading: Promise<void> | undefined;
let loaded = false;
let waiting: Array<() => void> = [];

/** Run now, or as the first thing once the engine is there. */
export function onceLoaded(run: () => void): void {
  if (loaded) run();
  else waiting.push(run);
}

/** Files handed over by the page, by the URL they would have. */
const files = new Map<string, () => Promise<Uint8Array>>();

const whole = (path: string) => new URL(path, document.baseURI).href;

export function provideFile(
  path: string,
  content: string | Uint8Array | (() => Promise<string | Uint8Array>)
): void {
  files.set(whole(path), async () => {
    const held = typeof content === "function" ? await content() : content;
    return typeof held === "string" ? new TextEncoder().encode(held) : held;
  });
}

async function readFile(path: string): Promise<Uint8Array> {
  const provided = files.get(whole(path));
  if (provided) return provided();
  // Not one for a mock to answer.
  const response = await fetch(whole(path), {
    headers: { "x-ferrimock-bypass": "1" },
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  // A development server answers every unknown path with the app itself.
  if (response.headers.get("content-type")?.startsWith("text/html") && !/\.html?$/.test(path)) {
    throw new Error("the server has no such file and sent a page instead");
  }
  return new Uint8Array(await response.arrayBuffer());
}

export function load(source?: WasmSource): Promise<void> {
  loading ??= (async () => {
    await init({ module_or_path: source ?? new URL("../../wasm/ferrimock_wasm_bg.wasm", import.meta.url) });
    wasm.readFilesWith(readFile);
    loaded = true;
    const ran = waiting;
    waiting = [];
    for (const run of ran) run();
  })().catch((error) => {
    loading = undefined;
    throw error;
  });
  return loading;
}

export function engine(): typeof wasm {
  if (!loaded) {
    throw new Error("ferrimock is not loaded yet: use this inside a handler, or after `await worker.start()`");
  }
  return wasm;
}
