# Quick Start

A mock server that answers your first request, in about five minutes.

## 1. Install

```bash
npm install -g @ferrimock/cli
# or: cargo install ferrimock-cli --locked
```

:::tip
Have an OpenAPI or GraphQL file already? `ferrimock serve api.yaml` answers from it at once. The rest of this page is about writing mocks yourself.
:::

## 2. Write a mock

Create `mocks/users.yaml`. The one here runs in the page, so you can try it first:

```yaml live
mocks:
  - id: get-user
    match: "GET /api/users/:id"
    response:
      headers: { content-type: application/json }
      template: |
        {
          "id": {{ captures.id | json_encode }},
          "name": {{ fake_name() | json_encode }},
          "email": {{ fake_email() | json_encode }}
        }
```

```http
GET /api/users/42
```

`match` says which requests it answers, `response` says with what. `captures.id` is the `:id` from the URL.

## 3. Serve it

```bash
ferrimock serve ./mocks --port 3006 --watch
```

```bash
curl http://127.0.0.1:3006/api/users/42
```

```json
{
  "id": "42",
  "name": "Mitchel Beer",
  "email": "isaias@example.net"
}
```

`--watch` reloads the file when you save it. Fake data differs on every request. Add `--seed 42` to get the same sequence on every run.

## 4. When nothing matches

Ask for `/api/user/42`, without the `s`. The `404` names the closest mock and the reason it did not match:

```text
GET /api/user/42 matched no mock; closest: get-user (priority 100):
url expected /api/users/:id, got "/api/user/42"
```

`ferrimock test /api/user/42 --explain` shows the same for every mock, without a server.

## 5. Check your mocks

```bash
ferrimock check ./mocks
```

```text
PASS  2 proved  (9ms)
```

This finds mocks that can never answer, templates that produce broken JSON, and responses that disagree with your API spec. [Formal Verification](/verify/overview) explains what it proves and what it does not.

## Use it in tests

### Node and Bun

`ferrimock/node` has the same API as MSW's `setupServer`. Requests are intercepted inside the process, so there is no server to start.

```bash
npm install -D ferrimock
```

```ts
import { setupServer } from "ferrimock/node";
import { http, HttpResponse } from "ferrimock";

const server = setupServer(
  http.get("https://api.example.com/users/:id", ({ params }) =>
    HttpResponse.json({ id: params.id, name: "Ada Lovelace" })
  )
);

server.listen({ onUnhandledRequest: "error" });

const res = await fetch("https://api.example.com/users/42");
console.log(await res.json()); // { id: "42", name: "Ada Lovelace" }

server.close();
```

YAML files work here too: `await server.loadMocks("./mocks")`.

### Browser

```bash
ferrimock init public
```

```ts
import { http, HttpResponse, setupWorker } from "ferrimock/browser";

await setupWorker(
  http.get("/api/users/:id", ({ params }) => HttpResponse.json({ id: params.id }))
).start();
```

[Mocking in the Browser](/guide/browser) has the rest.

### Playwright

```bash
npm install -D ferrimock @ferrimock/playwright
```

```ts
import { test as base, expect } from "@playwright/test";
import { createFixtures } from "@ferrimock/playwright";

const test = base.extend(createFixtures({ mocksDir: "./mocks", url: "/api/**" }));

test("shows the user", async ({ page, mocks }) => {
  await page.goto("http://localhost:3000/users/42");
  await expect(page.getByText("42")).toBeVisible();
  mocks.verify("get-user", 1);
});
```

## Next

- [Writing Mocks](/guide/writing-mocks): matching, dynamic responses, errors, sequences and state, step by step
- [YAML Grammar](/guide/yaml-grammar): every key
- [From MSW & WireMock](/guide/from-msw): what changes when you switch
- [Formal Verification](/verify/overview): prove your design, then test your implementation against it
