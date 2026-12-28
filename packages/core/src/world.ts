import { type RequestHandler, world as native } from "@ferrimock/node";
import type { States } from "./machine.js";
import { registerCollected } from "./registration.js";

/**
 * A schema of any library that implements Standard Schema, such as Zod, ArkType
 * or Valibot.
 */
export interface EntitySchema {
  readonly "~standard": {
    readonly vendor: string;
    readonly types?: { readonly output: unknown } | undefined;
    readonly jsonSchema?: {
      readonly output: (options: { target: "draft-2020-12" }) => Record<string, unknown>;
    };
  };
}

/**
 * A field without a schema library: a type (`"string"`, `"email"`, `"User"`,
 * `"Product[]"`, with `?` when it may be missing and ` key` when it identifies
 * the record), a list of the values it can have, an object of fields, or a JSON
 * Schema.
 */
export type EntityField = string | readonly unknown[] | { readonly [field: string]: unknown };

export type EntityTypes = Record<string, EntitySchema | { readonly [field: string]: EntityField }>;

type Known<T> = T extends EntitySchema
  ? NonNullable<T["~standard"]["types"]>["output"]
  : Record<string, any>;

/** What a `world:` block of a mock file has, with the same names. */
export interface WorldOptions<T extends EntityTypes = EntityTypes> {
  /** The types of the records, from a schema library or in words. */
  types?: T;
  /**
   * Which fields refer to another type, where the type cannot say so:
   * `{ "Order.approvedBy": "User" }` for a key, `{ "Order.products": "Product[]" }`
   * for the records themselves. `customerId` finds a `Customer` without being told.
   */
  relations?: Record<string, string>;
  /** The records there are. Where `counts` has more, the others are made up. */
  records?: { [Name in keyof T]?: readonly object[] };
  /** How many of each there are. */
  counts?: { [Name in keyof T]?: number };
  /** How many there are of what `counts` leaves out. */
  count?: number;
  /** The same seed gives the same records. */
  seed?: number;
  scale?: number;
  /** What a field holds: `{ "User.handle": "username", "Order.total": { float: { min: 1, max: 99 } } }`. */
  fields?: Record<string, unknown>;
  /** The same by the name of a GraphQL scalar or an OpenAPI format. */
  scalars?: Record<string, unknown>;
  /**
   * What a field may become, by the event that does it. Any other change is
   * refused with `409`:
   * `{ "Order.status": { open: { pay: "paid" }, paid: { ship: "shipped" }, shipped: {} } }`
   */
  states?: Record<string, States>;
  /** The type that `/me` and the like are one of, by who asks. */
  viewer?: string;
  /**
   * What becomes of the records that refer to one that is removed: they go too,
   * or with `"required"` only those that cannot be without it.
   */
  cascadeDelete?: boolean | "required";
  /** OpenAPI, GraphQL and MCP files with types. */
  schemas?: string[];
  /** Read schemas that have mistakes. */
  lenient?: boolean;
  /** A file that keeps what is written, for the next run. */
  persistence?: string;
}

export interface ServeBehaviour {
  /** `ETag`, `304` and `412`. */
  conditional?: boolean;
  /** A record that was removed is `410` and not `404`. */
  softDelete?: boolean;
  /** Errors as RFC 9457 has them. */
  problemJson?: boolean;
  /** How many writes it takes until a new record is in a list. */
  replicaLag?: number;
  /** An `Idempotency-Key` gets the answer it got before. */
  idempotency?: boolean;
  /** `"request"` refuses bodies that do not fit, and is usual. */
  validate?: "off" | "strict" | "warn" | "request" | "response";
}

/** What can be done to a type at its path. */
export type ServeOperation = "list" | "get" | "create" | "update" | "replace" | "delete";

export interface ServeOperationOptions {
  /**
   * What comes back, written as a field is: `{ data: "Order[]", total: "integer" }`,
   * or `"Order(id, status)[]"` for these fields only. `null` is no body.
   */
  answer?: EntityField | null;
  status?: number;
  /** What the query can have. Every field, where nothing is said. */
  query?: Record<string, EntityField>;
  /** What a client sends, where the record is in a field of it: `{ order: "Order" }`. */
  body?: EntityField;
  method?: string;
  /** Whether a `PUT` keeps what it is not sent. */
  merges?: boolean;
}

/** What a client does to one record that is no change it writes itself. */
export interface ServeActionOptions {
  /** What it changes. Not needed for an event of `states`, which says where it leads. */
  set?: Record<string, unknown>;
  /** What comes back: the record, unless this says otherwise. */
  answer?: EntityField | null;
  status?: number;
  /** `POST`, unless this says otherwise. */
  method?: string;
}

/** What `serve("uploads", …)` takes, and what goes wrong with it. */
export interface UploadsOptions {
  /** The largest file that is taken, such as `50MB`. */
  maxSize?: string | number;
  minSize?: string | number;
  /** The most that one request of a resumable upload may bring. */
  maxPartSize?: string | number;
  /** The least that one may bring, but for the last. S3 wants `5MiB`. */
  minPartSize?: string | number;
  /** How long an upload may take, such as `1h`. */
  maxAge?: string;
  /** Which media types are taken, such as `image/*`. */
  types?: string[];
  /** Break off each upload once, after so many bytes. */
  interrupt?: string | number;
  /** Refuse what is not signed. */
  signed?: boolean;
  /** Secrets by the name of their key, to check what others have signed. */
  keys?: Record<string, string>;
  /** The type of the world that a finished upload becomes a record of. */
  record?: string;
}

/** What a `serve` mock of a file has, with the same names. */
export type ServeOptions = {
  /** The path or URL that it is at. */
  at: string;
  /** What can be done. Everything, where nothing is said. */
  only?: ServeOperation[];
  /** The field that a path has of a record, where that is not its key. */
  by?: string;
  /** The key of the one record that `at` is about, as `/me` is about one user. */
  record?: string | number;
  /** `["pay"]` serves `POST /orders/7/pay`, where `pay` is an event of `states`. */
  actions?: string[] | Record<string, ServeActionOptions>;
  /** How errors look, by status: `{ 404: { error: "not_found" } }`. */
  errors?: Record<number, unknown>;
  /** With `rest`, `graphql` or `mcp`: which schema, where the world has several. */
  schema?: string;
  /** The server, its tools and its resources, with `mcp`. */
  mcp?: Record<string, unknown>;
  /** With `uploads`: which files are taken, and what goes wrong. */
  uploads?: UploadsOptions;
  /** How long an answer takes, such as `200ms`. */
  delay?: string;
  /** Headers of every answer. */
  response?: { headers?: Record<string, string> };
  /** What a real server does besides answering. */
  behaviour?: ServeBehaviour;
} & { [Name in ServeOperation]?: ServeOperationOptions };

export interface EntityQuery<T = Record<string, any>> {
  /** `{ status: "paid" }`, or with an operator, `{ total: { gt: 30 } }`. */
  filter?: { [Field in keyof T]?: unknown };
  /** A field, or several. `-total` is descending. */
  sort?: string | string[];
  skip?: number;
  limit?: number;
}

export interface EntityPage<T> {
  records: T[];
  total: number;
  hasNext: boolean;
  hasPrevious: boolean;
}

export interface EntityCollection<T> {
  /** The name of the type. */
  readonly type: string;
  get(key: string | number): T | undefined;
  list(query?: EntityQuery<T>): EntityPage<T>;
  count(): number;
  /** What is left out is made up. */
  create(values?: Partial<T>): T;
  update(key: string | number, values: Partial<T>): T;
  replace(key: string | number, values: Partial<T>): T;
  delete(key: string | number): void;
  /** The records a field of this one refers to. */
  related(key: string | number, field: keyof T & string, query?: EntityQuery): EntityPage<any>;
}

export type Entities<T extends EntityTypes> = { [Name in keyof T]: EntityCollection<Known<T[Name]>> };

function jsonSchema(name: string, type: EntityTypes[string]): unknown {
  const standard = (type as Partial<EntitySchema>)["~standard"];
  if (!standard) return type;
  if (!standard.jsonSchema) {
    const way = standard.vendor === "valibot" ? ": wrap it in toStandardJsonSchema() of @valibot/to-json-schema" : "";
    throw new Error(`the ${standard.vendor} schema of ${name} does not give its JSON Schema${way}`);
  }
  return standard.jsonSchema.output({ target: "draft-2020-12" });
}

function define<const T extends EntityTypes = {}>(block: WorldOptions<T>): Entities<T> {
  const types: EntityTypes = block.types ?? {};
  const names = Object.keys(types);
  native.define({
    ...block,
    types: Object.fromEntries(names.map((name) => [name, jsonSchema(name, types[name]!)])),
  });
  return Object.fromEntries(names.map((name) => [name, collection(name)])) as unknown as Entities<T>;
}

const collection = (name: string): EntityCollection<any> => ({
  type: name,
  get: (key) => native.get(name, String(key)),
  list: (query) => native.list(name, query),
  count: () => native.count(name),
  create: (values) => native.create(name, values),
  update: (key, values) => native.update(name, String(key), values),
  replace: (key, values) => native.replace(name, String(key), values),
  delete: (key) => native.delete(name, String(key)),
  related: (key, field, query) => native.related(name, String(key), field, query),
});

/**
 * Serve a type of the world: a list at `at`, each record below it, and what a
 * client creates there is there when it asks next. `rest`, `graphql` and `mcp`
 * serve a schema of the world, and `uploads` a place for files.
 *
 * ```ts
 * export const handlers = [
 *   ...serve(Order, { at: "/v1/orders", list: { answer: { data: "Order[]", total: "integer" } } }),
 * ];
 * ```
 *
 * A handler of your own for one of its paths wins.
 */
export function serve(
  what: EntityCollection<any> | "rest" | "graphql" | "mcp" | "uploads" | (string & {}),
  options: ServeOptions
): RequestHandler[] {
  const handlers = native.serve(typeof what === "string" ? what : what.type, options);
  for (const handler of handlers) registerCollected(handler);
  return handlers;
}

export const world: Omit<typeof native, "define" | "serve"> & {
  /**
   * Describe the records your API has, and get a store full of them. It takes
   * what the `world:` block of a mock file does.
   *
   * ```ts
   * const { User, Order } = world.define({
   *   types: {
   *     User: z.object({ id: z.string(), email: z.email() }),
   *     Order: z.object({ id: z.string(), userId: z.string(), total: z.number() }),
   *   },
   *   counts: { Order: 40 },
   * });
   *
   * http.get("/orders/:id", ({ params }) => HttpResponse.json(Order.get(params.id)));
   * ```
   */
  define: typeof define;
} = { ...native, define };

