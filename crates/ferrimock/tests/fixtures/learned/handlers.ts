import { http, HttpResponse, serve } from "ferrimock";
import { Customer, Order } from "./records.js";

/** Whether the query of a request has these. */
const asks = (request: Request, wanted: Record<string, string>) => {
  const query = new URL(request.url).searchParams;
  return Object.entries(wanted).every(([name, value]) => query.get(name) === value);
};

export const handlers = [
  ...serve(Customer, {
    at: "/v1/customers",
    only: ["get", "update"],
    get: { answer: "Customer(id, name, email)" },
    update: { answer: "Customer(id, name, email)" },
    behaviour: { validate: "off" },
  }),
  ...serve(Customer, { at: "/v1/me", record: 7, only: ["get"] }),
  ...serve(Order, {
    at: "/v1/orders",
    only: ["list", "get", "create", "delete"],
    list: {
      answer: { data: "Order(id, status, total)[]", total: "integer", next_cursor: "string | null" },
      query: { cursor: "string", limit: "integer", status: "string" },
    },
    errors: { 404: { error: "not_found" } },
    behaviour: { validate: "off" },
    actions: { ship: { set: { status: "shipped", shipped_at: "2026-11-20T10:00:00Z" } } },
  }),
  ...serve(Order, {
    at: "/v1/customers/:customer_id/orders",
    only: ["list"],
    list: { answer: "Order(id, status, total)[]" },
  }),
  http.get("/v1/search", ({ request }) => {
    if (!asks(request, { q: "ad" })) return;
    return HttpResponse.json({ hits: 1, took_ms: 4 });
  }),
];
