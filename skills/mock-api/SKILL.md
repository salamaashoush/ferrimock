---
name: mock-api
description: Stand up a mock of an HTTP, GraphQL, MCP or LLM API with ferrimock. Use when code or tests need an API that is not built, not reachable, slow, paid for, or has to fail on demand, and when a mock has to keep to an OpenAPI or GraphQL file.
---

# Mock an API

Pick the first source that exists. Each is closer to the real API than the next:

1. **A recording is possible** (the API runs somewhere): `ferrimock learn URL -o mocks/`, make the calls you need through it, create, change and delete something, and stop it with Ctrl-C. A HAR file works too: `ferrimock learn session.har -o mocks/`. The result is `records.ts` and `handlers.ts`, which remember what a client does; `report.md` says what is guessed. Edit them as you like: learning again keeps your changes. Look through `seed.json` and `recordings/` for personal data before they are committed.
2. **There is a description**: `ferrimock serve api.yaml`, or `schema.graphql`. That is a working backend with linked, repeatable data. `POST` creates a record that `GET` then finds, and requests the description does not allow get a 400.
3. **The code has types** of the records (Zod, ArkType, Valibot): `const { User } = world.define({ types: { User, Order } })` makes linked records of them, and `serve(User, { at: "/users" })` gives them routes. In a mock file: `world: { types: { User: { id: string, email: email } } }`, and a mock with `serve: User` and `at: /users`. Do this too when the API is only described in words: types are a few words each.
4. **None of these**: write the mocks.

## Writing mocks

```yaml
# mocks/api.yaml
mocks:
  - id: get-user
    match: GET /api/users/:id
    response:
      template: |
        { "id": {{ captures.id | json_encode }}, "name": {{ fake_name() | json_encode }} }

  - id: checkout-fails-once
    priority: 200
    times: 1
    match: POST /api/checkout
    response: { status: 503, json: { error: busy } }
```

- `{{ ... }}` is rendered in `template` only. In `json` and `text` it is sent as written.
- A higher `priority` wins, and the default is 100. What comes from an API description is at 50, so a mock of your own overrides one operation of it.
- `delay: 2s`, `response: { error: network }` and `chaos:` are for testing timeouts, dropped connections and flaky servers.
- For an endpoint that answers with a file, use `fake_file(name="invoice.docx", data=body_json)`: PDF, Word, Excel, images, calendars, e-mail, archives and more. `ferrimock fake list --category file` has the formats.
- To serve a description and override parts of it, name it under `world: { schemas: [api.yaml] }` and mount it with `serve: rest` and `at: /`.
- For uploads by presigned URL, in parts, or with tus: `serve: uploads`, `at: /files`.

Every key and value: `ferrimock schema` prints the JSON schema of a mock file.

## Before you call it done

```bash
ferrimock check mocks/                      # exits 0: no dead mocks, no misspelled keys
ferrimock test /api/users/7 --render -m mocks/   # which mock answers, and with what
```

Run `test` for every request your code makes. A request that matches nothing is explained, with the nearest mock and the criterion that failed.

With an API description at hand, add `--openapi api.yaml` to `check`. It proves that the bodies you wrote fit the description.

## In tests

JavaScript has the API of MSW: `setupServer` from `ferrimock/node`, `http` and `HttpResponse` from `ferrimock`, and `await server.loadMocks("./mocks")` for the YAML. In a page, for development without a backend: `ferrimock init public`, then `setupWorker` from `ferrimock/browser` in the same way. Playwright: `@ferrimock/playwright`. Anything else: start `ferrimock serve mocks/ --port 3006` in the background and point the base URL there.

`ferrimock` missing: `npm install -g @ferrimock/cli`. MCP servers and LLM streams: https://salamaashoush.github.io/ferrimock/protocols/mcp and https://salamaashoush.github.io/ferrimock/protocols/ai-llm.
