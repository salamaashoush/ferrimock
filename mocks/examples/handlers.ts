import { http, HttpResponse, serve, world } from "ferrimock";

let visits = 0;

const { Order } = world.define({ types: { Order: { id: "integer", total: "number" } } });

export default [
  http.get("/visits", () => HttpResponse.json({ visits: ++visits })),

  http.post("/orders", async ({ request }) => {
    const order = (await request.json()) as { total?: number };
    return order.total
      ? HttpResponse.json({ id: 1, ...order }, { status: 201 })
      : HttpResponse.json({ error: "a total is needed" }, { status: 422 });
  }),

  serve(Order, { at: "/orders", only: ["list", "get"] }),
];
