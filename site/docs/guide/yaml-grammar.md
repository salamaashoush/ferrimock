# The Mock File

This page lists every key. For an introduction, read [Writing Mocks](/guide/writing-mocks) first.

A mock file is YAML or JSON. It has the same words as the [JavaScript API](/sdk/node): what is `max_size` here is `maxSize` there, and `serve: Order` is `serve(Order, …)`. A key that no mock file has is an error, wherever it is, so a slip of the pen never goes unnoticed.

## The file

| Key | What it says |
|---|---|
| `mocks` | The [mocks](#a-mock) |
| `world` | The [records](#world) that `serve`, templates and handlers share |
| `machines` | [State machines](#machines), by name |
| `vars` | Values for templates, as `{{ vars.key }}`. Those of a mock win over these |
| `chaos` | [Faults and latency](/concepts/chaos-and-times) for every mock of the file |
| `invariants` | Rules that `ferrimock check` [proves or refutes](/verify/model-checking) |
| `conformance` | How a machine shows on a [real API](/verify/conformance) |
| `name`, `description` | What the file is for |
| `enabled` | `false` leaves all of it out |

## A mock

A mock does one of three things: it **answers**, it **changes** what a real server says, or it **serves** something with many routes.

```yaml
machines:
  order: { states: { open: { pay: paid }, paid: {} } }

world:
  types: { Order: { id: integer, total: number } }

mocks:
  # It answers.
  - id: health
    match: GET /health
    response: { json: { status: ok } }

  # It answers by a state, and moves it.
  - id: pay
    match: POST /orders/:id/pay
    machine: { name: order, key: "{{ captures.id }}", fire: pay }
    response: { json: { paid: true } }
    refused: { status: 409, json: { error: already_paid } }

  # It changes the request to a real server, and its answer.
  - id: real
    match: GET /products/*
    request: { forward_to: "https://api.example.com" }
    patch: { jsonpath: { "$.beta": true } }

  # It serves.
  - id: orders
    serve: Order
    at: /orders
```

| Key | What it says |
|---|---|
| `id` | Its name, in logs, coverage and `verify()`. Needed, and only once in all files. Where a second file has the same, as recordings do, its mocks get the name of the file before theirs: `checkout-recorded-1` |
| `match` | [Which requests](#match) it is for |
| `response` | [What it answers](#response) |
| `machine`, `responses`, `refused` | [By a state](#by-a-state) |
| `request`, `patch` | [What a real server](#a-real-server) is asked and says |
| `serve`, `at` and more | [Many routes](#serve) at once |
| `delay` | How long it takes: `200ms`, `1.5s`. Without a `response`, the real server is that much slower |
| `times` | How many requests it answers. After that the next mock does |
| `priority` | The higher one answers where two could. `100`, and `50` for `serve` |
| `chaos` | Faults of its own, in place of those of the file |
| `vars` | Values for its templates |
| `scope` | Who it is for, where tests share a server |
| `enabled`, `description` | |

A time always has a unit: `us`, `ms`, `s`, `m` or `h`.

## match

`GET /orders/:id` is the short form. The long one has more to say, and all of it has to hold:

```yaml
mocks:
  - id: search
    match:
      method: GET                    # one, or a list
      url: /orders/:id               # one, or a list
      host: "*.example.com"
      headers: { authorization: "~^Bearer .+", x-debug: "!" }
      query: { status: paid, page: "~^[0-9]+$", cursor: "?" }
    response: { json: [] }

  - id: express
    match:
      method: POST
      url: /orders
      body:
        "$.items[0].sku": WIDGET-1   # a JSONPath, compared exactly
        "~priority": true            # a regular expression over the text
        "@express": true             # text that it contains
    response: { status: 202 }

  - id: avatar
    match:
      method: POST
      url: /avatar
      files: { avatar: { type: "image/*", max_size: 5MB } }
      form: { public: "yes" }
    response: { status: 201 }
```

| A URL | Matches |
|---|---|
| `/orders` | Exactly that path |
| `/orders/:id`, `/orders/{id}` | One segment, which is `captures.id` |
| `/files/*` | Everything below `/files/` |
| `~^/v[0-9]+/orders$` | A regular expression |
| `exact:/files/*` | Every character as it is written |
| `https://api.example.com/orders` | That host only |

| In `headers` and `query` | Means |
|---|---|
| `value` | Exactly this |
| `~regex` | It matches |
| `?` | It is there |
| `!` | It is not there |

`graphql`, `mcp` and `ai` look into requests of those protocols. The method is `POST` then, unless you say another:

```yaml
mocks:
  - id: get-order
    match: { url: /graphql, graphql: { query: GetOrder, variables: { id: "1" } } }
    response: { json: { data: { order: { id: "1" } } } }

  - id: deploy
    match: { url: /mcp, mcp: { tool: deploy, arguments: { env: production } } }
    response: { mcp: { text: Deployed } }

  - id: refund
    match: { url: /v1/messages, ai: { protocol: anthropic, model: "claude-*", prompt: refund } }
    response: { ai: { content: Refund started. } }
```

See [GraphQL](/protocols/graphql), [MCP](/protocols/mcp) and [AI](/protocols/ai-llm) for all that they can ask.

## response

It has a `status`, which is `200` unless you say another, `headers`, and one body at most:

| Body | What is sent |
|---|---|
| `json` | JSON as it is written here, with its `content-type` |
| `text` | Text as it is written here |
| `template` | What a [template](/concepts/templates-and-fake-data) makes of the request. `{ file: order.tera }` has it in a file |
| `file` | A [file](/concepts/files), or one of a folder. With its type, ranges and `ETag` |
| `stream` | [Pieces](/protocols/http#in-pieces) with time between them |
| `sse` | [Events](/protocols/http#server-sent-events) |
| `ws` | A [WebSocket](/protocols/http#websockets) that speaks by a script |
| `ai` | The answer of a [model](/protocols/ai-llm) |
| `mcp` | The result of a [tool, resource or prompt](/protocols/mcp) |
| `error` | `network`: no answer, the connection breaks |

```yaml
mocks:
  - id: order
    match: GET /orders/:id
    response:
      headers: { content-type: application/json }
      template: '{ "id": {{ captures.id | json_encode }}, "buyer": {{ fake_name() | json_encode }} }'

  - id: report
    match: GET /report
    response:
      headers: { content-type: application/x-ndjson }
      stream:
        - json: { row: 1 }
        - delay: 500ms
          json: { row: 2 }

  - id: prices
    match: GET /prices
    response:
      sse:
        repeat: forever
        events:
          - { event: price, delay: 1s, template: '{"eur": {{ fake_amount(min=10, max=20) }}}' }

  - id: down
    match: GET /unstable
    response: { error: network }
```

`{{ … }}` is read in `template` only. In `json` and `text` it is sent as it stands.

## By a state

`machine` names one of the [`machines`](#machines), and `key` which one of them it is: each order has its own.

| | |
|---|---|
| `machine.name` | The machine |
| `machine.key` | Which one. Without it there is one for all |
| `machine.fire` | An event that the request is. If it is not allowed now, `refused` is the answer |
| `response` | The answer, in whatever state it is after that |
| `responses` | Or an answer for each state: `{ open: { … }, paid: { … } }` |
| `refused` | A `409` with the reason, unless you say something else |

## A real server

`request` changes what a real server is asked, and `patch` what it says. They need `ferrimock proxy`, or an application that reaches the server when no mock answers.

| | |
|---|---|
| `request.forward_to` | Another server |
| `request.rewrite_path` | Another path. A template: `/v2/users/{{ captures.id }}` |
| `request.timeout` | How long to wait |
| `request.headers`, `request.query` | `{ add: { … }, remove: [ … ] }` |
| `request.body` | `jsonpath: { "$.a": 1 }`, `operations` of a JSON Patch, or `regex` |
| `patch` | The same for the answer, and `headers` |

## serve

| `serve` | Answers |
|---|---|
| A type of the world, such as `Order` | A list, and each record: [the routes of an API](#a-type) |
| `rest` | Every operation of an [OpenAPI document](/concepts/serve-and-world), or all types without one |
| `graphql` | A [GraphQL schema](/protocols/graphql) |
| `mcp` | An [MCP server](/protocols/mcp) |
| `uploads` | A place to [send files to](/concepts/files#a-place-for-uploads) |

`at` is the path or the URL that it is at, and always needed. A mock for one of its paths wins, since `serve` has priority `50`.

| With | |
|---|---|
| `schema` | Which document, where the world has several |
| `behaviour` | What a real server [does besides](/concepts/serve-and-world#behaviour-of-a-real-service): `conditional`, `idempotency`, `problem_json`, `replica_lag`, `soft_delete`, `validate` |
| `mcp` | The server, its tools, resources and prompts |
| `uploads` | Which files are taken, and what goes wrong |

### A type

```yaml
world:
  types:
    Customer: { id: integer, name: string, email: email }
    Order: { id: integer, status: [open, paid], total: number, customer: "Customer(id, name)" }
  states:
    Order.status: { open: { pay: paid }, paid: {} }

mocks:
  - id: orders
    serve: Order
    at: /v1/orders
    only: [list, get, create]
    list:
      answer: { data: "Order(id, status, total)[]", total: integer, has_more: boolean }
      query: { status: string, page: integer, limit: { type: integer, default: 20 } }
    actions: [pay]
    errors: { 404: { error: not_found }, 409: { error: not_now } }

  - id: orders-of-a-customer
    serve: Order
    at: /v1/customers/:customer_id/orders
    only: [list]

  - id: me
    serve: Customer
    at: /v1/me
    record: 7
    only: [get, update]
```

| | |
|---|---|
| `only` | Some of `list`, `get`, `create`, `update`, `replace` and `delete`. All of them, unless you say so |
| `list`, `get`, … | How one of them is not as usual: `answer`, `status`, `query`, `body`, `method`, and `merges` for a `PUT` that keeps what it is not sent |
| `actions` | What is done to a record besides: `POST /v1/orders/7/pay` here. `{ ship: { set: { status: shipped } } }` says what changes, where no event of `states` does |
| `by` | The field that a path has of a record, if that is not its key |
| `record` | The one record that `at` is about |
| `errors` | How errors look, by status |

An `answer` is written as a [field](#types) is, with what is around the records. `null` is no body. Totals, page numbers and cursors in it are filled in by their names.

## world

| Key | What it says |
|---|---|
| `types` | The [types](#types) of records |
| `relations` | Which fields refer to which type, where a name does not say so: `{ Order.approved_by: User, Cart.items: "Product[]" }` |
| `records` | [Records of your own](/concepts/records#records-of-your-own), here or in a file |
| `counts`, `count`, `scale` | How many there are of a type, of any type, and times what |
| `states` | Where a [field may lead](/concepts/records#states): `{ Order.status: { open: { pay: paid }, paid: {} } }`, or the name of a machine |
| `fields`, `scalars` | [How values are made up](/concepts/serve-and-world#how-values-are-made-up) |
| `schemas` | OpenAPI, GraphQL and MCP files, beside the types or in place of them |
| `seed` | Another one gives other values |
| `cascade_delete` | What becomes of what belongs to a record that is deleted: `true`, `false` or `required` |
| `viewer` | The type of whoever asks, for `me` and `viewer` |
| `persistence` | A file that keeps what clients changed |
| `lenient` | `true` repairs schemas that are not quite right |

### types

```yaml
world:
  types:
    Album: { id: integer, name: string, released: date }
    Track:
      isrc: string key                 # what identifies one, if that is not `id`
      slug: string alias               # another field that a path may have for it
      title: string
      seconds: { type: integer, minimum: 30, maximum: 900 }
      genre: [rock, jazz, folk]        # one of these
      lyrics: string | null            # it may be null
      note: string?                    # it may be missing
      album: Album                     # the album itself
      covers: "Album(id, name)[]"      # albums, with these fields only
      extra: any
```

The words are `string`, `integer`, `number`, `boolean`, `date`, `datetime`, `email`, `url`, `uuid`, `any`, and your types. A mapping with a `type` is JSON Schema.

## machines

```yaml
machines:
  order:
    states:
      - name: draft
        empty: [paid_at]                      # fields that it does not have yet
        on: { pay: { target: paid, guard: positive } }
      - name: paid
        on: { ship: shipped }
        after: { 24h: expired }               # by itself
      - { name: shipped }
      - { name: expired, weight: 0.1 }        # how many of the made-up ones are in it
      - { name: cancelled }
    on: { cancel: cancelled }                 # from every state
    guards: { positive: "body_json.amount > 0" }

  door: { states: { open: { shut: closed }, closed: { open: open } } }
```

The first state is where one starts. Where a state has nothing but its events, a mapping is enough, as for `door`. More in [State Machines](/concepts/state-machines).
