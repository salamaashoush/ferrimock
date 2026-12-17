/**
 * Side channel carrying handler Response objects past the engine.
 *
 * When the interceptor is active, a handler's Response never needs its
 * body to cross the NAPI boundary: the engine gets status/headers for
 * matching and events, and the original Response (including a live
 * ReadableStream body) is delivered to the caller from here, keyed by a
 * token in the marker header. Keyed on globalThis so jiti's second
 * module graph shares the same stash.
 */

const STASH_SLOT = Symbol.for("ferrimock.streamStash");
const ACTIVE_SLOT = Symbol.for("ferrimock.interceptorActive");
const SEQ_SLOT = Symbol.for("ferrimock.streamStashSeq");

interface StashEntry {
  response: Response;
  at: number;
}

const STASH_TTL_MS = 60_000;
const PRUNE_INTERVAL = 256;

function stash(): Map<string, StashEntry> {
  const g = globalThis as Record<PropertyKey, unknown>;
  let map = g[STASH_SLOT] as Map<string, StashEntry> | undefined;
  if (!map) {
    map = new Map<string, StashEntry>();
    g[STASH_SLOT] = map;
  }
  return map;
}

export function stashResponse(response: Response): string {
  const map = stash();
  const g = globalThis as Record<PropertyKey, unknown>;
  const seq = (((g[SEQ_SLOT] as number | undefined) ?? 0) + 1) | 0;
  g[SEQ_SLOT] = seq;

  // Amortize expired-entry pruning instead of iterating the map on every stash.
  if ((seq & (PRUNE_INTERVAL - 1)) === 0 && map.size > 0) {
    const now = Date.now();
    for (const [key, entry] of map) {
      if (now - entry.at > STASH_TTL_MS) {
        map.delete(key);
      }
    }
  }

  const token = `s${seq}`;
  map.set(token, { response, at: map.size > 64 ? Date.now() : 0 });
  return token;
}

export function takeResponse(token: string | undefined): Response | undefined {
  if (!token) return undefined;
  const map = stash();
  const entry = map.get(token);
  if (entry) {
    map.delete(token);
    return entry.response;
  }
  return undefined;
}

export function setInterceptorActive(active: boolean): void {
  (globalThis as Record<PropertyKey, unknown>)[ACTIVE_SLOT] = active;
}

export function isInterceptorActive(): boolean {
  return (globalThis as Record<PropertyKey, unknown>)[ACTIVE_SLOT] === true;
}
