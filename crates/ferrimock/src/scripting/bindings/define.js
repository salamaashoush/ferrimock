// `world.define`, as `packages/core/src/world.ts` has it for Node and browsers.
(world, defineBlock) => (block) => {
  const types = block.types ?? {};
  const names = Object.keys(types);
  const jsonSchema = (name) => {
    const standard = types[name]["~standard"];
    if (!standard) return types[name];
    if (!standard.jsonSchema) {
      const way = standard.vendor === "valibot" ? ": wrap it in toStandardJsonSchema() of @valibot/to-json-schema" : "";
      throw new Error(`the ${standard.vendor} schema of ${name} does not give its JSON Schema${way}`);
    }
    return standard.jsonSchema.output({ target: "draft-2020-12" });
  };
  const plain = (value) => JSON.parse(JSON.stringify(value));
  defineBlock(plain({ ...block, types: Object.fromEntries(names.map((name) => [name, jsonSchema(name)])) }));
  const collection = (name) => ({
    type: name,
    get: (key) => world.get(name, String(key)),
    list: (query) => world.list(name, query),
    count: () => world.count(name),
    create: (values) => world.create(name, values),
    update: (key, values) => world.update(name, String(key), values),
    replace: (key, values) => world.replace(name, String(key), values),
    delete: (key) => world.delete(name, String(key)),
    related: (key, field, query) => world.related(name, String(key), field, query),
  });
  return Object.fromEntries(names.map((name) => [name, collection(name)]));
};
