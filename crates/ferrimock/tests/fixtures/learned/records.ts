import { world } from "ferrimock";
import records from "./seed.json" with { type: "json" };

export const { Customer, Order } = world.define({
  types: {
    Customer: { id: "integer", name: "string", email: "email", role: "string" },
    Order: {
      id: "integer",
      status: "string",
      total: "number",
      customer: "Customer(id, name)",
      created_at: "datetime",
      shipped_at: "datetime | null",
    },
  },
  records,
  cascadeDelete: "required",
});
