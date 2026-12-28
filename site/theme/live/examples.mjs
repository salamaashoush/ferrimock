/** What the playground opens with. `scripts/check-live.mjs` runs every request. */
export const EXAMPLES = [
  {
    slug: 'openapi',
    opens: 'api.yaml',
    group: 'Backends',
    name: 'OpenAPI file',
    about:
      'Nobody wrote a mock here. The routes, the records and the checks come from the document. What you create is in the list afterwards.',
    files: {
      'mocks.yaml': `world:
  schemas: [api.yaml]
  counts: { Book: 24 }

mocks:
  - id: library
    serve: rest
    at: /`,
      'api.yaml': `openapi: 3.1.0
info: { title: Library, version: "1" }
paths:
  /books:
    get:
      parameters:
        - { name: limit, in: query, schema: { type: integer, default: 5 } }
        - { name: offset, in: query, schema: { type: integer } }
      responses:
        "200":
          description: Books
          content:
            application/json:
              schema:
                type: array
                items: { $ref: "#/components/schemas/Book" }
    post:
      requestBody:
        required: true
        content:
          application/json:
            schema: { $ref: "#/components/schemas/NewBook" }
      responses:
        "201":
          description: Made
          content:
            application/json:
              schema: { $ref: "#/components/schemas/Book" }
  /books/{id}:
    get:
      parameters:
        - { name: id, in: path, required: true, schema: { type: integer } }
      responses:
        "200":
          description: One
          content:
            application/json:
              schema: { $ref: "#/components/schemas/Book" }
components:
  schemas:
    NewBook:
      type: object
      required: [title, author]
      properties:
        title: { type: string }
        author: { type: string }
        pages: { type: integer, minimum: 1, maximum: 900 }
    Book:
      type: object
      required: [id, title, author, pages]
      properties:
        id: { type: integer }
        title: { type: string }
        author: { type: string }
        pages: { type: integer, minimum: 1, maximum: 900 }`,
    },
    requests: `### List books
GET /books?limit=3

### Add one
POST /books

{ "title": "The Bridge", "author": "Ada Example", "pages": 212 }

### The new one
GET /books/25

### Without a title
POST /books

{ "author": "Ada Example" }`,
  },
  {
    slug: 'types',
    group: 'Backends',
    name: 'Your own types',
    about:
      'Two types, and the routes of an API for each. An order belongs to a customer who is there, and is paid once.',
    files: {
      'mocks.yaml': `world:
  types:
    Customer: { id: integer, name: string, email: email }
    Order:
      id: integer
      status: [open, paid]
      total: { type: number, minimum: 5, maximum: 400 }
      customer: "Customer(id, name)"
  counts: { Customer: 3, Order: 8 }
  states:
    Order.status: { open: { pay: paid }, paid: {} }

mocks:
  - id: customers
    serve: Customer
    at: /customers

  - id: orders
    serve: Order
    at: /orders
    list:
      answer: { data: "Order[]", total: integer }
    actions: [pay]`,
    },
    requests: `### Orders
GET /orders?limit=3

### Order something
POST /orders

{ "total": 12.5, "customer": 2 }

### Pay it
POST /orders/9/pay

### Pay it again
POST /orders/9/pay

### Of a customer
GET /customers/2`,
  },
  {
    slug: 'workflow',
    group: 'Behavior',
    name: 'Order workflow',
    about:
      'The machine says what may happen when. Ship before you pay, or pay twice, and the answer is 409.',
    files: {
      'mocks.yaml': `machines:
  order:
    states:
      - name: draft
        on:
          pay: { target: paid, guard: positive_amount }
      - name: paid
        on: { ship: shipped }
      - name: shipped
    guards:
      positive_amount: "body_json.amount > 0"

mocks:
  - id: get-order
    match: "GET /orders/:id"
    machine: { name: order, key: "{{ captures.id }}" }
    responses:
      draft: { json: { status: draft } }
      paid: { json: { status: paid } }
      shipped: { json: { status: shipped } }

  - id: pay
    match: "POST /orders/:id/pay"
    machine: { name: order, key: "{{ captures.id }}", fire: pay }
    response: { json: { status: paid } }

  - id: ship
    match: "POST /orders/:id/ship"
    machine: { name: order, key: "{{ captures.id }}", fire: ship }
    response: { json: { status: shipped } }`,
    },
    requests: `### Status
GET /orders/42

### Pay
POST /orders/42/pay

{ "amount": 20 }

### Ship
POST /orders/42/ship`,
  },
  {
    slug: 'llm',
    group: 'Streams',
    name: 'LLM answer',
    about:
      'The answer comes word by word, in the events that the OpenAI client reads. No key, no bill.',
    files: {
      'mocks.yaml': `mocks:
  - id: weather
    priority: 120
    match:
      url: /v1/chat/completions
      ai: { protocol: openai_chat, prompt: weather }
    response:
      ai:
        tool_calls:
          - { name: get_weather, arguments: { city: Lisbon } }

  - id: chat
    match:
      url: /v1/chat/completions
      ai: { protocol: openai_chat }
    response:
      ai:
        content: "Hello! I am a mock, and I say the same thing every time."
        cadence: { ttft: 300ms, tokens_per_sec: 12, seed: 7 }`,
    },
    requests: `### Stream an answer
POST /v1/chat/completions

{ "model": "gpt-4o", "stream": true, "messages": [{ "role": "user", "content": "Hi" }] }

### Call a tool
POST /v1/chat/completions

{ "model": "gpt-4o", "messages": [{ "role": "user", "content": "How is the weather?" }] }`,
  },
  {
    slug: 'retries',
    group: 'Behavior',
    name: 'Fails, then recovers',
    about:
      'Two failures, then a success. Send it three times, as a client that retries would.',
    files: {
      'mocks.yaml': `mocks:
  - id: busy
    priority: 120
    times: 2
    match: "POST /checkout"
    response:
      status: 503
      headers: { retry-after: "1" }
      json: { error: temporarily_unavailable }

  - id: checkout
    match: "POST /checkout"
    delay: 300ms
    response:
      template: '{ "order": {{ fake_uuid() | json_encode }}, "status": "confirmed" }'`,
    },
    requests: `POST /checkout

{ "items": [1, 2] }`,
  },
  {
    slug: 'uploads',
    group: 'Files',
    name: 'Uploads',
    about:
      'A form is told by its files: their field, type and size. Make the limit smaller, or send another type.',
    files: {
      'mocks.yaml': `mocks:
  - id: too-large
    priority: 120
    match:
      method: POST
      url: /avatar
      files: { avatar: { min_size: 5MB } }
    response: { status: 413, json: { error: too large } }

  - id: avatar
    match:
      method: POST
      url: /avatar
      files: { avatar: { type: "image/*" } }
    response:
      status: 201
      template: |
        { "stored": {{ files[0].name | json_encode }},
          "size": {{ files[0].size }},
          "note": {{ form.note | default(value="none") | json_encode }} }

  - id: not-an-image
    priority: 50
    match: "POST /avatar"
    response: { status: 415, json: { error: an image is needed } }`,
    },
    requests: `### An image
POST /avatar
Content-Type: multipart/form-data; boundary=x

--x
Content-Disposition: form-data; name="note"

hello
--x
Content-Disposition: form-data; name="avatar"; filename="me.svg"
Content-Type: image/svg+xml

<svg xmlns="http://www.w3.org/2000/svg"/>
--x--

### Some text
POST /avatar
Content-Type: multipart/form-data; boundary=x

--x
Content-Disposition: form-data; name="avatar"; filename="notes.txt"
Content-Type: text/plain

not an image
--x--
`,
  },
  {
    slug: 'files',
    group: 'Files',
    name: 'PDFs and images',
    about:
      'An invoice of what you send, as a PDF, and pictures by their kind. Change the items, or invoice.pdf to invoice.docx.',
    files: {
      'mocks.yaml': `mocks:
  - id: invoice
    match: "POST /invoice"
    response:
      template: '{{ fake_file(name="invoice.pdf", data=body_json) }}'

  - id: picture
    match: "GET /pictures/:kind"
    response:
      template: '{{ fake_image(kind=captures.kind, width=640, height=400) }}'

  - id: chart
    match: "GET /chart"
    response:
      template: |
        {{ fake_image_chart(style="donut", title="Orders", format="svg",
             data={"Lisbon": 30, "Porto": 12, "Faro": 7}) }}`,
    },
    requests: `### Invoice
POST /invoice

{
  "id": "A-1007",
  "customer": { "name": "Ada Example" },
  "currency": "EUR",
  "items": [
    { "name": "Coffee beans, 1 kg", "quantity": 2, "price": 18.5 },
    { "name": "Mug", "quantity": 4, "price": 7.25 }
  ]
}

### A photo
GET /pictures/photo

### A product
GET /pictures/product

### A chart
GET /chart`,
  },
  {
    slug: 'graphql',
    group: 'Backends',
    name: 'GraphQL schema',
    about:
      'The schema is the backend. Ask for any fields, follow links, or change something.',
    files: {
      'mocks.yaml': `world:
  schemas: [shop.graphql]
  counts: { Author: 3, Post: 9 }

mocks:
  - id: graphql
    serve: graphql
    at: /graphql`,
      'shop.graphql': `type Author {
  id: ID!
  name: String!
  posts: [Post!]!
}

type Post {
  id: ID!
  title: String!
  author: Author!
}

type Query {
  authors: [Author!]!
  post(id: ID!): Post
}`,
    },
    requests: `POST /graphql

{ "query": "{ authors { id name posts { title } } }" }`,
  },
  {
    slug: 'events',
    group: 'Streams',
    name: 'Server-sent events',
    about: 'A stream of server-sent events, with pauses between them.',
    files: {
      'mocks.yaml': `mocks:
  - id: job
    match: "GET /jobs/:id/events"
    response:
      sse:
        close_after: true
        events:
          - event: started
            template: '{ "job": {{ captures.id | json_encode }} }'
          - event: progress
            delay: 600ms
            data: { percent: 50 }
          - event: done
            delay: 600ms
            data: { percent: 100 }`,
    },
    requests: `GET /jobs/7/events`,
  },
];
