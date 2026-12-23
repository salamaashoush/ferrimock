import { world as native } from "@ferrimock/node";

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

export interface DefineOptions<T extends EntityTypes = EntityTypes> {
  /** How many of each there are. */
  counts?: { [Name in keyof T]?: number };
  /**
   * Which fields refer to another type: `{ "Order.customerId": "User" }` for a
   * key, `{ "Order.products": "Product[]" }` for the records themselves.
   * `customerId` finds a `Customer` without being told.
   */
  relations?: Record<string, string>;
}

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

function define<const T extends EntityTypes>(types: T, options?: DefineOptions<T>): Entities<T> {
  const names = Object.keys(types);
  native.defineTypes(
    Object.fromEntries(names.map((name) => [name, jsonSchema(name, types[name]!)])),
    options as Parameters<typeof native.defineTypes>[1]
  );
  return Object.fromEntries(names.map((name) => [name, collection(name)])) as unknown as Entities<T>;
}

const collection = (name: string): EntityCollection<any> => ({
  get: (key) => native.get(name, String(key)),
  list: (query) => native.list(name, query),
  count: () => native.count(name),
  create: (values) => native.create(name, values),
  update: (key, values) => native.update(name, String(key), values),
  replace: (key, values) => native.replace(name, String(key), values),
  delete: (key) => native.delete(name, String(key)),
  related: (key, field, query) => native.related(name, String(key), field, query),
});

export const world: Omit<typeof native, "defineTypes"> & {
  /**
   * Describe the records your API has, and get a store full of them.
   *
   * ```ts
   * const db = world.define({
   *   User: z.object({ id: z.string(), email: z.email() }),
   *   Order: z.object({ id: z.string(), userId: z.string(), total: z.number() }),
   * });
   *
   * http.get("/orders/:id", ({ params }) => HttpResponse.json(db.Order.get(params.id)));
   * ```
   */
  define: typeof define;
} = { ...native, define };
