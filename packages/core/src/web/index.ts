/** What `ferrimock` is in a browser: everything that needs neither files nor a process. */
export * from "../browser.js";
export { fake } from "./native.js";
export { world } from "../world.js";
export type * from "../world.js";
export { graphql, http } from "../registration.js";
export { HttpResponse, type StrictResponse } from "../http-response.js";
export { sse } from "../sse.js";
export { ws } from "../ws.js";
export { bypass, delay, matchRequestUrl, passthrough } from "../msw-compat.js";
export { HttpNetworkFrame, WebSocketNetworkFrame } from "../frames.js";
