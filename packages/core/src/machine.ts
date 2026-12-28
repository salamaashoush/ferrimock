import { machine as native } from "@ferrimock/node";

/** A state with all there is to say of it, as in a mock file. */
export interface StateOptions {
  name: string;
  /** How much of the made-up records is in it. */
  weight?: number;
  /** Fields that a record in it does not have. */
  empty?: string[];
  on?: Record<string, string | { target: string; guard?: string }>;
  /** Where it goes by itself: `{ "30s": "expired" }`. */
  after?: Record<string, string>;
}

/**
 * The states of a machine, the first of which is where one starts: a list, or
 * only where each leads, `{ open: { pay: "paid" }, paid: {} }`.
 */
export type States =
  | readonly StateOptions[]
  | Record<string, Record<string, string | { target: string; guard?: string }>>;

export interface MachineOptions {
  states: States;
  /** Events that lead out of every state. */
  on?: Record<string, string>;
  /** Conditions by name, as expressions: `{ hasAmount: "body_json.amount > 0" }`. */
  guards?: Record<string, string>;
}

/** What firing an event did. */
export type Fired =
  | { ok: true; status: "moved"; from: string; to: string }
  | { ok: false; status: "no_edge"; from: string; allowed: string[] }
  | { ok: false; status: "refused"; from: string; guard: string };

export interface MachineCoverage {
  reachedStates: string[];
  unreachedStates: string[];
  takenEdges: string[];
  untakenEdges: string[];
}

type Guard = (key: string) => unknown;

/** Guards that are functions, which the engine asks for by name. */
const guards = new Map<string, Guard>();

const asks = (name: string, key: string) => (guard: string) => {
  const known = guards.get(`${name}#${guard}`);
  return known ? Boolean(known(key)) : null;
};

/**
 * State machines, the same in handlers, mock files and templates.
 *
 * ```ts
 * machine.define("order", { open: { pay: "paid" }, paid: { ship: "shipped" }, shipped: {} });
 *
 * http.post("/orders/:id/pay", ({ params }) => {
 *   const moved = machine.fire("order", "pay", params.id);
 *   return HttpResponse.json(moved, { status: moved.ok ? 200 : 409 });
 * });
 * ```
 *
 * A `key` says which one: each order has a state of its own. Without it there is
 * one for all.
 */
export const machine = {
  define: (name: string, machine: States | MachineOptions): void => native.define(name, machine),
  /** The state it is in, or `undefined` where there is no such machine. */
  state: (name: string, key?: string | number): string | undefined =>
    native.state(name, String(key ?? "")) ?? undefined,
  /** Whether `fire` would move it. */
  can: (name: string, event: string, key?: string | number): boolean =>
    native.can(name, event, String(key ?? ""), asks(name, String(key ?? ""))),
  fire: (name: string, event: string, key?: string | number): Fired =>
    native.fire(name, event, String(key ?? ""), asks(name, String(key ?? ""))) as Fired,
  /** Put it in a state, whatever leads there: `set("order", 7, "paid")`, or `set("breaker", "open")`. */
  set: (name: string, keyOrState: string | number, state?: string): void =>
    state === undefined
      ? native.set(name, "", String(keyOrState))
      : native.set(name, String(keyOrState), state),
  /** A condition of a transition: an expression over the request, or a function of the key. */
  guard(name: string, guard: string, holds: string | Guard): void {
    if (typeof holds === "string") {
      guards.delete(`${name}#${guard}`);
      native.guard(name, guard, holds);
    } else {
      guards.set(`${name}#${guard}`, holds);
    }
  },
  coverage: (): MachineCoverage => native.coverage() as MachineCoverage,
  /** Put every one back where it started, which belongs between tests. */
  reset: (): void => native.reset(),
};
