# What's New

What the last releases add, by topic. [Upgrading](/upgrading) has everything that changed for existing setups, with what to do about it.

## New in 0.15

**One format.** A mock file, JavaScript and the records say the same with the same words, and there is one way to write each thing. `serve: Order` in a file is `serve(Order, …)` in code. A misspelled key is an error at once. [The Mock File](/guide/yaml-grammar), and [what to change](/upgrading#one-format)

**An API from its traffic.** `ferrimock learn https://api.example.com -o mocks` stands in front of a server while you use an application, and then writes the TypeScript that you would have written: the records, how they belong together, what is done to them, and where their states lead. What a client creates is in the next list. The recording is replayed against the result, and a second time adds what is new to what you have changed since. [Learn an API From Its Traffic](/concepts/learn)

**Records in a few words.** `Order: { id: integer, status: [open, paid], customer: "Customer(id, name)" }` is a backend with lists, filters, pages and links, and with `states` and `actions` one that refuses to pay twice. The answers can be shaped like those of any API. [Records](/concepts/records)

**Uploads that go wrong.** `serve: uploads` takes files as S3 does, presigned, in parts or from a form, with tus, with the resumable uploads of the IETF and those of Google Cloud Storage. It can break each of them off once, so that you see whether your client goes on. [A place for uploads](/concepts/files#a-place-for-uploads)

**Checks that know more.** `ferrimock check` tries out mocks for forms and uploads, and tells you of a template expression under `json` or `text`, which would be sent as it is written. `ferrimock new /orders --kind records` writes a backend to begin with. [Codes](/verify/codes)

**State machines in JavaScript**, the same in Node, in the browser and in mock files: `machine.define("order", { open: { pay: "paid" }, paid: {} })`. [State Machines](/concepts/state-machines#javascript)

**Bodies in pieces** with `stream`, in a mock file and from a `ReadableStream`. [Bodies in pieces](/concepts/files#bodies-in-pieces)

**Fake data that agrees with itself.** An email is of the name beside it, a ZIP code of its state, QR codes scan, and there is one table of [generators](/concepts/generators) for templates, scripts, the command line and Node, in several languages.

**Files of every kind.** `ferrimock fake file invoice.docx`, or `orders.xlsx`, `invoice.eml`, `clip.mp4` and 39 other formats, made of your data if you give it some, and of an exact size to test the limit of an upload. Images are drawn as what they stand for, in 38 kinds and seven formats, and PDFs come in 31 kinds, scanned or with a password. [Images, Documents & Files](/concepts/files)

**Files and uploads, properly.** `response: { file }` serves with types, ranges and `ETag`s, and takes a whole folder. `match.files` and `match.form` tell uploads by their fields, types and sizes, without a script. [Files of your own](/concepts/files#files-of-your-own), [Uploads](/concepts/files#uploads)

**Examples you can run.** The [playground](/playground) and many samples in these pages have the engine behind them. Change a mock, send a request, and see the answer, streams and files included.

**Recordings that can be trusted.** What was recorded is answered again byte for byte, in its order, and without its passwords. [Proxy, VCR, HAR & Diff](/concepts/proxy-vcr-har)

## New in 0.13

## Prove your backend

**Test a real server against your workflow.** `ferrimock check conform URL orders.yaml` works out, from the state machine in your mock file, the requests that tell a right server from a wrong one, and sends them. It finds transitions the server allows and should not, simultaneous requests that both succeed, fields that change when they must not, and timers that do not fire. When it passes, it says exactly what that covers. The server can be written in anything. The repository has [examples](https://github.com/salamaashoush/ferrimock/tree/main/examples/conformance) in Python, Go and Node, with bugs to switch on.

**Get the state machine of a server you already have.** `ferrimock check learn` asks the server and writes the machine down, ready to be read, changed and proved.

Both are explained in [Checking an Implementation](/verify/conformance), and both are in the Node package, as `services.checkConformance` and `services.learnMachine`.

## Results you can rely on

- **A proof needs evidence.** What `check` calls proved carries evidence that is checked a second time. What was only tried on samples says so, and what could not be decided is listed, with the reason. `--strict` fails on it.
- **A run that checked nothing fails**, and so does one that could not read a file.
- **A misspelled key fails** as `V007`, with its line and the key you probably meant.
- **The verifier is verified.** Its verdicts are compared with the running engine on generated inputs, the reasoning behind its certificates is proved in Lean, and Kani checks the Rust code of the one that routing proofs rest on, for small automata.

[Overview](/verify/overview), [every code](/verify/codes)

## Mock inside the browser

`setupWorker` from `ferrimock/browser` answers a page's requests in the page. It is the same engine, as WebAssembly, so YAML mocks, OpenAPI and GraphQL backends, records, streams and WebSockets work there too. `ferrimock init public` writes the worker script.

[Mocking in the Browser](/guide/browser)

## Backends without writing mocks

**From an API description.** `ferrimock serve api.yaml` or `schema.graphql` needs no mock file, and neither do `list`, `test` and `check`. Requests the description does not allow get a `400`. Answers keep to what it declares: serving the public descriptions of Stripe, Spotify, Asana and Petstore and checking the result used to report 7,673 errors, and now reports 43.

**From your own types**, written in a few words or with Zod, ArkType or Valibot.

[Specifications](/concepts/serve-and-world), [Records](/concepts/records)

## MCP `2026-07-28`

The new version of the protocol has no handshake and no sessions. An endpoint answers its clients and those of earlier versions at the same URL. Tools can ask the user for input during a call. `mcp introspect` and `check mcp` speak it, and `mcp.arguments` and the other `mcp.*` names work in templates. Requests from web pages of unknown origins are refused, see `allowed_origins`.

[MCP](/protocols/mcp)

## The API of MSW 3

- `ferrimock/http`, `/graphql`, `/ws`, `/sse` and `/utils/*`, where MSW 3 has them. Handlers for MSW 2 keep working
- GraphQL subscriptions over WebSocket: `graphql.link(url).subscription()`
- Typed documents from a code generator in place of operation names
- `onUnhandledFrame`, and the `websocket:connection` event
- `http.get<{ id: string }>()` and the other type parameters of MSW

[Migrating from MSW](/guide/from-msw)

## In CI, in your editor, beside an agent

- The `salamaashoush/ferrimock` action, and `--format github` elsewhere, show each finding [at its line in the pull request](/verify/overview#in-ci)
- `ferrimock schema`, also [published](https://salamaashoush.github.io/ferrimock/mock.schema.json), gives an editor [completion and errors](/guide/writing-mocks#in-your-editor) for mock files
- `npx skills add salamaashoush/ferrimock` teaches [coding agents](/guide/agents) to mock an API, and to prove the backend they wrote

## A consistent command line

`serve`, `test`, `list`, `new`, `import` and the others are at the top level, the mocks are always the argument, and a flag means the same everywhere. `ferrimock test URL --explain` says why a request does not match. The [table of old and new commands](/upgrading) is in the upgrade notes.

[CLI Reference](/cli/reference)

## Smaller things that matter

- **URLs are decoded.** `/users/a%20b` gives `captures.id == "a b"` in templates, guards and handlers alike.
- **A `url` takes `~regex`**, like every other field.
- **`query`, `headers` and `captures` always exist** in templates, so `default()` works.
- **YAML 1.2**, with an error for a key that is given twice.
- **`proxy --watch` watches, `--record` keeps the first requests**, and stopping with `SIGTERM` finishes the recording.
- **Playwright WebSockets work again**, and so does type checking of `import "ferrimock"`.
- **The engine is smaller for Rust projects:** about 100 crates instead of 145. HAR files and consolidation are [features](/guide/installation#feature-flags-reference).
- **These docs** were rewritten. New are [Writing Mocks](/guide/writing-mocks), the [catalogue of generators](/concepts/generators), the [HTTP control API](/concepts/http-api) and the [codes](/verify/codes). Every sample in them is run or compiled by a test.
