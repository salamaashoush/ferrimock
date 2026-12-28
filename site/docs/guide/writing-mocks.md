# Writing Mocks

This page goes from a fixed answer to a mock that behaves like the real API. Every example is complete: save it as `mocks/example.yaml`, run `ferrimock serve ./mocks --watch`, and call it.

## The shape of a mock

```yaml
mocks:
  - id: health
    match: "GET /health"
    response:
      json: { status: ok }
```

Every mock has an `id`, says what it answers (`match`) and what it answers with (`response`). The `id` turns up in logs, coverage and `verify()`, so make it a name you would recognize.

## Matching requests

The short form covers most cases. Use the long form when the path is not enough:

```yaml
mocks:
  - id: list-paid-orders
    match:
      method: GET
      url: /api/orders
      query:
        status: paid           # exactly this
        page: "~^[0-9]+$"      # a regular expression
        cursor: "!"            # must not be there
      headers:
        authorization: "?"     # must be there
    response:
      json: { orders: [] }

  - id: create-express-order
    match:
      method: POST
      url: /api/orders
      body:
        "$.shipping": express  # JSONPath, compared exactly
    response:
      status: 201
      json: { accepted: true }
```

| In `headers` and `query` | Means |
|---|---|
| `"value"` | Exactly this |
| `"~regex"` | Matches the regular expression |
| `"?"` | Present, whatever the value |
| `"!"` | Absent |

All conditions of a mock have to hold. Under `body`, a key that starts with `$` is a JSONPath, `~` a regular expression over the raw body, and `@` a piece of text it has to contain.

URLs can be:

| Form | Example | Matches |
|---|---|---|
| Exact | `/api/orders` | That path |
| Parameters | `/api/orders/:id` | One segment each, available as `captures.id` |
| Wildcard | `/files/*` | Everything below `/files/` |
| Regular expression | `~^/v[0-9]+/orders$` | Whatever it describes |
| With a host | `https://api.example.com/orders` | That host only |

### Which mock wins

The highest `priority` wins (default `100`). Between equal priorities, the one loaded first wins, so give the specific mock the higher number:

```yaml
mocks:
  - id: get-order
    match: "GET /api/orders/:id"
    response: { json: { id: "1", status: draft } }

  - id: export-orders
    priority: 150              # or `:id` would swallow "export"
    match: "GET /api/orders/export"
    response: { text: "id,status" }
```

Without the priority, `export-orders` could never answer. `ferrimock check` finds this for you.

## In your editor

Start the file with this line, and editors with a YAML language server (VS Code with the YAML extension, Neovim, Zed, JetBrains) complete keys and mark mistakes:

```yaml
# yaml-language-server: $schema=https://salamaashoush.github.io/ferrimock/mock.schema.json
mocks:
  - id: hello
    match: "GET /hello"
    response: { json: { hello: world } }
```

A key that does not exist is an error when the file is loaded, and `ferrimock check` says which one you probably meant (`V007`).

## Answering

A `response` has a `status` (default `200`), `headers`, and one body:

| Key | Use it for |
|---|---|
| `json` | Fixed JSON. Sets `content-type` |
| `text` | Fixed text |
| `template` | Anything that depends on the request, or fake data |
| `template: { file: … }` | A template in a file of its own |
| `file` | [A file](/concepts/files), or one of a folder, relative to the mock file |
| `stream`, `sse`, `ws` | [Pieces, events and WebSockets](/protocols/http) |
| `ai`, `mcp` | The answers of [models](/protocols/ai-llm) and [tools](/protocols/mcp) |
| `error: network` | No answer at all |

:::warning
`{{ … }}` only works in `template`. In `json` and `text` it is sent to the client as it stands, braces included.
:::

### Dynamic responses

Templates use [Tera](https://keats.github.io/tera/), which looks like Jinja:

```yaml
mocks:
  - id: search
    match: "GET /api/search"
    response:
      headers: { content-type: application/json }
      template: |
        {
          "query": {{ query.q | default(value="") | json_encode }},
          "results": [
            {% for i in range(end=3) %}
            { "id": {{ i }}, "title": {{ fake_sentence() | json_encode }} }{% if not loop.last %},{% endif %}
            {% endfor %}
          ]
        }
```

You can read `captures`, `query`, `headers`, `body_json`, `body`, `method`, `path` and `vars`. There are over 150 `fake_*` functions; `ferrimock fake list` shows them, and [Templates & Fake Data](/concepts/templates-and-fake-data) explains them.

**Always write `{{ value | json_encode }}`, without quotes around it.** The filter adds them. `"{{ query.q }}"` breaks as soon as somebody searches for a `"`, which `ferrimock check` reports as `V012`.

### Errors and slow answers

```yaml
mocks:
  - id: payment-declined
    match:
      method: POST
      url: /api/payments
      body: { "$.card": "4000000000000002" }
    response:
      status: 402
      json: { error: card_declined }

  - id: slow-report
    match: "GET /api/report"
    delay: 2s
    response: { json: { rows: [] } }

  - id: connection-drops
    match: "GET /api/unstable"
    response: { error: network }
```

For errors at random but repeatable moments, see [Chaos](/concepts/chaos-and-times).

## Answers that change

### By number of calls

`times` retires a mock after that many answers. This fails twice and then works, which is what you need to test a retry:

```yaml
mocks:
  - id: checkout-fails
    priority: 150
    times: 2
    match: "POST /api/checkout"
    response: { status: 503, json: { error: try again } }

  - id: checkout-works
    match: "POST /api/checkout"
    response: { json: { status: confirmed } }
```

### By what happened before

If what a client creates is to be there afterwards, let [records](/concepts/records) do that. Where only the state of something counts, describe the states once, and let requests move between them:

```yaml
machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped } }
      - { name: shipped }

mocks:
  - id: get-order
    match: "GET /api/orders/:id"
    response:
      headers: { content-type: application/json }
      template: |
        {
          "id": {{ captures.id | json_encode }},
          "status": {{ machine_state(machine="order", key=captures.id) | json_encode }}
        }

  - id: pay-order
    match: "POST /api/orders/:id/pay"
    machine: { name: order, key: "{{ captures.id }}", fire: pay }
    response: { json: { ok: true } }

  - id: ship-order
    match: "POST /api/orders/:id/ship"
    machine: { name: order, key: "{{ captures.id }}", fire: ship }
    response: { json: { ok: true } }
```

`fire` moves one order, chosen by `key`. An event the current state does not have is answered with `409`, so shipping an unpaid order fails here as it should in production.

[State Machines](/concepts/state-machines) adds guards and timers. And because the lifecycle is now written down, you can [prove rules about it](/verify/model-checking) and [test your real API against it](/verify/conformance).

## A backend that remembers

You do not have to write a mock for each route. Say what there is, and `serve` has the routes:

```yaml
world:
  types:
    Order: { id: integer, status: [open, paid], total: number }
  counts: { Order: 25 }

mocks:
  - { id: orders, serve: Order, at: /api/orders }
```

What you `POST` you can `GET`, lists are paged and filtered, and what you `DELETE` is gone. [Records](/concepts/records) has all of it, in JavaScript too. If you have no idea what the API looks like, [learn it from its traffic](/concepts/learn).

For an API that has a specification, that is all you need:

```yaml
world:
  schemas: [orders.openapi.yaml]
  seed: 42

mocks:
  - id: orders-api
    serve: rest
    at: /v1

  - id: orders-are-down
    match: "POST /v1/orders"
    response: { status: 503, json: { error: maintenance } }
```

`serve` has priority `50`, so any mock you write yourself wins over it. More in [Specifications](/concepts/serve-and-world).

## Finding out what is wrong

| Question | Command |
|---|---|
| Which mock answers this request? | `ferrimock test /api/orders/1` |
| Why does mine not match? | `ferrimock test /api/orders/1 --explain` |
| What would it send? | `ferrimock test /api/orders/1 --render` |
| Are the files right? Can every mock be reached? Does it fit the spec? | `ferrimock check ./mocks --openapi api.yaml` |

A running server also answers these:

| Request | Shows |
|---|---|
| `GET /__mock/coverage` | Which mocks were used, and which never |
| `GET /__mock/unmatched` | Requests no mock answered |
| `GET /__mock/calls` | How often each mock answered. `DELETE` resets it |

## Habits that pay off

- One file per resource, named after it: `mocks/orders.yaml`.
- `priority` only where two mocks overlap.
- `json` for fixed answers. A template is one more thing that can break.
- `ferrimock check ./mocks` in CI. It takes milliseconds and needs no server.
