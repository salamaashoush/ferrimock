/** What no handler answered: a request, or a WebSocket connection. */

import type { WebSocketConnectionEventData } from "@mswjs/interceptors/WebSocket";

export class HttpNetworkFrame {
  readonly protocol = "http" as const;
  constructor(readonly data: { request: Request }) {}
}

export class WebSocketNetworkFrame {
  readonly protocol = "ws" as const;
  constructor(readonly data: { connection: WebSocketConnectionEventData }) {}
}

export type NetworkFrame = HttpNetworkFrame | WebSocketNetworkFrame;

export type UnhandledFrameStrategy =
  | "bypass"
  | "warn"
  | "error"
  | ((unhandled: {
      frame: NetworkFrame;
      defaults: { warn(): void; error(): void };
    }) => void);
