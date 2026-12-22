/**
 * Typed event emitter for MSW-compatible lifecycle events.
 */

import type { WebSocketConnectionEventData } from "@mswjs/interceptors/WebSocket";

export interface LifecycleEventMap {
  "request:start": { request: Request; requestId: string };
  "request:match": { request: Request; requestId: string };
  "request:unhandled": { request: Request; requestId: string };
  "request:end": { request: Request; requestId: string };
  "response:mocked": { request: Request; requestId: string; response: Response };
  "response:bypass": { request: Request; requestId: string; response: Response };
  "websocket:connection": { url: URL; connection: WebSocketConnectionEventData };
  unhandledException: { request: Request; requestId: string; error: Error };
}

type EventListener<T> = (data: T) => void;

export class LifecycleEvents {
  private listeners = new Map<string, Set<EventListener<any>>>();
  private listenerCount = 0;

  /** O(1) check whether any lifecycle listener is currently attached. */
  get hasListeners(): boolean {
    return this.listenerCount > 0;
  }

  on<K extends keyof LifecycleEventMap>(
    event: K,
    listener: EventListener<LifecycleEventMap[K]>
  ): void {
    let set = this.listeners.get(event);
    if (!set) {
      set = new Set();
      this.listeners.set(event, set);
    }
    const before = set.size;
    set.add(listener);
    if (set.size > before) {
      this.listenerCount++;
    }
  }

  removeListener<K extends keyof LifecycleEventMap>(
    event: K,
    listener: EventListener<LifecycleEventMap[K]>
  ): void {
    const set = this.listeners.get(event);
    if (set && set.delete(listener)) {
      this.listenerCount--;
    }
  }

  removeAllListeners(event?: keyof LifecycleEventMap): void {
    if (event) {
      const set = this.listeners.get(event);
      if (set) {
        this.listenerCount -= set.size;
        this.listeners.delete(event);
      }
    } else {
      this.listeners.clear();
      this.listenerCount = 0;
    }
  }

  emit<K extends keyof LifecycleEventMap>(
    event: K,
    data: LifecycleEventMap[K]
  ): void {
    const set = this.listeners.get(event);
    if (set) {
      for (const listener of set) {
        try {
          listener(data);
        } catch {
          // lifecycle listeners should not throw
        }
      }
    }
  }
}
