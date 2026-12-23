/**
 * Hands the requests of a page to ferrimock, which answers in the page.
 *
 * Serve this file from the root of your site. `ferrimock init <DIR>` writes it
 * there, and has to be run again when the page says that it is out of date.
 */
const PROTOCOL = 1;

/** Pages that answer. Kept fresh by their pings: a browser stops an idle worker and forgets this. */
const pages = new Map();

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

self.addEventListener("message", (event) => {
  const id = event.source?.id;
  if (!id) return;
  switch (event.data?.ferrimock) {
    case "start":
      pages.set(id, event.source);
      event.source.postMessage({ ferrimock: "started", protocol: PROTOCOL });
      break;
    case "alive":
      pages.set(id, event.source);
      break;
    case "stop":
      pages.delete(id);
      event.waitUntil(leave(id));
  }
});

/** Without a page left to answer, the worker is only in the way. */
async function leave(id) {
  const open = await self.clients.matchAll({ type: "window" });
  if (open.every((client) => client.id === id)) await self.registration.unregister();
}

self.addEventListener("fetch", (event) => {
  const { request } = event;
  // Opening a page is not something the page itself can answer, and the
  // developer tools ask for cached files in a way no worker may repeat.
  if (request.mode === "navigate") return;
  if (request.cache === "only-if-cached" && request.mode !== "same-origin") return;
  if (pages.size === 0) return;
  event.respondWith(answer(event));
});

async function answer(event) {
  const { request } = event;
  const page = await answering(event);
  if (!page) return fetch(request);

  // Firefox does not say whether a request has a body.
  const bodiless = request.method === "GET" || request.method === "HEAD";
  const body = bodiless ? undefined : await request.clone().arrayBuffer();
  const { port1: port, port2: theirs } = new MessageChannel();
  const first = new Promise((resolve) => {
    port.onmessage = ({ data }) => resolve(data);
  });
  page.postMessage(
    {
      ferrimock: "request",
      url: request.url,
      method: request.method,
      headers: [...request.headers],
      mode: request.mode,
      credentials: request.credentials,
      redirect: request.redirect,
      referrer: request.referrer,
      destination: request.destination,
      body,
    },
    body ? [theirs, body] : [theirs]
  );

  const reply = await first;
  if (reply.kind === "error") return Response.error();
  if (reply.kind !== "response") return fetch(unmarked(request));
  const { status, statusText, headers } = reply;
  const content = reply.streams ? streamed(port) : reply.body;
  return new Response(content, { status, statusText, headers });
}

/** The page that sent the request, or for an iframe or a worker, one that answers. */
async function answering(event) {
  const own = pages.get(event.clientId);
  if (own) return own;
  const open = await self.clients.matchAll({ type: "window" });
  const ours = open.filter((client) => pages.has(client.id));
  return ours.find((client) => client.visibilityState === "visible") ?? ours[0];
}

/** `bypass()` marks a request with a header the real server should not see. */
function unmarked(request) {
  if (!request.headers.has("x-ferrimock-bypass")) return request;
  const headers = new Headers(request.headers);
  headers.delete("x-ferrimock-bypass");
  return new Request(request, { headers });
}

/** The body, piece by piece. A stream itself cannot be sent in every browser. */
function streamed(port) {
  return new ReadableStream({
    start(controller) {
      port.onmessage = ({ data }) => {
        if (data.chunk) controller.enqueue(data.chunk);
        else if (data.failed) controller.error(new TypeError("Failed to fetch"));
        else controller.close();
        if (!data.chunk) port.close();
      };
      port.postMessage("ready");
    },
    cancel() {
      port.postMessage("cancel");
      port.close();
    },
  });
}
