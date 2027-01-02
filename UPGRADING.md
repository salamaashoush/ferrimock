# Upgrading

Behaviour that changed between releases, and what to do about it. The
[CHANGELOG](CHANGELOG.md) lists every commit; this lists only the ones that can
break a working setup.

## 0.16.1 to 0.16.2

- **For Rust: `scripting` is built on ferrijs 0.17.** A host that shares its realms with the scripts of mocks needs the same version. What changed there is in its [UPGRADING](https://github.com/ferri-land/ferrijs/blob/main/docs/UPGRADING.md).

## 0.16.0 to 0.16.1

- **A query parameter without a value is there**, as `debug` in `?debug`. `debug: "?"` matches it now, and `debug: "!"` does not any more. In templates `query.debug` is empty text.
- **A mock for `HEAD` is used once for each request.** With `times: 2` it answered one.

## 0.15.1 to 0.16.0

- **The repository is [ferri-land/ferrimock](https://github.com/ferri-land/ferrimock)**, and the site is `https://ferri-land.github.io/ferrimock/`. The address of the site before that no longer answers, so change the `$schema` line of your mock files to `https://ferri-land.github.io/ferrimock/mock.schema.json`.
- **For Rust: `pdf::Block::Image` holds a `picture` of pixels**, an `Arc<RgbaImage>`, where it had `png_base64`. `png_to_jpeg` reads PNG and no other format.
- **For Rust: `ferrimock-ops` has the operations of the command line** without clap, and returns what `ferrimock_cli::ops` prints. The functions there are as they were.

## 0.15.0 to 0.15.1

- **A file keeps its mocks beside a file with the same ids.** Recordings and HAR files number their mocks from one, and of two in a folder the second replaced those of the first. Now the mocks of the second have the name of its file before theirs, such as `checkout-har-entry-1`. Mocks that were lost answer again.
- **A new recording has its name in its ids**, `checkout-1` where it was `recorded-1`. So `verify("recorded-1")` needs the new one after recording again. Files that are there stay as they are.

## 0.14.0 to 0.15.0

### One format

Mock files, JavaScript and the world now say the same thing with the same words. There was more than one way to write most of it, and one is left. A key that no mock file has is an error now, when the file is loaded and not only in `check`, so nothing that has to be changed goes unnoticed. `ferrimock check` names each of them, with its line.

| Was | Is |
|---|---|
| `return: …` | `response: …` |
| `response: { body: "text" }`, `response: "text"` | `response: { text: "text" }` |
| `response: { body: { … } }` | `response: { json: { … } }` |
| `response: { "201": "made" }` | `response: { status: 201, text: made }` |
| `template_file: a.tera` | `template: { file: a.tera }` |
| `network_error: true` | `response: { error: network }` |
| `sse:`, `ws:` beside `match` | `response: { sse: … }`, `response: { ws: … }` |
| `data_template`, `send_template`, `send_binary` | `template`, `template`, `binary` |
| `match: { GET: /a }` | `match: GET /a` |
| `methods: [ … ]`, `urls: [ … ]` | `method: [ … ]`, `url: [ … ]` |
| `once: true` | `times: 1` |
| `GET ^/a/\d+$`, `regex:^/a` | `GET ~^/a/\d+$`, `~^/a` |
| `prefix:/api/`, `glob:/api/**` | `/api/*` |
| `body: { contains: a, regex: b, json_path: { $.c: 1 } }` | `body: { "@a": true, "~b": true, $.c: 1 }` |
| `when: { machine, key }` with `states:` | `machine: { name, key }` with `responses:` |
| `fire: { machine, event, key }` | `machine: { name, key, fire }` |
| `on_conflict:` | `refused:` |
| `serve: { protocol: rest, … }` with `match: { url: /api }` | `serve: rest`, `at: /api`, `schema`, `behaviour` |
| `request: { delay }` | `delay` of the mock |
| `prompt_tokens`, `completion_tokens` | `input_tokens`, `output_tokens` |
| `maxSize` and other `camelCase` in a mock file | `max_size` |
| `max_size` and other `snake_case` in JavaScript | `maxSize` |
| `delay: 100` | `delay: 100ms`. A time has a unit |

- **`*` in a `url` is everything below**, also beside a parameter, as it is in JavaScript. In `/a/:id/*` it was one segment. A path starts with `/` or `*`, and what looks like a regular expression is one only after `~`, so `/wiki/Rust_(language)` is a path.
- **`json: "text"` sends a JSON string**, with its quotes. It sent the text without them.
- **`world.define({ types, records, … })`** takes one block, with the names of `world:` in a mock file. It took the types and then the options.
- **`world.get()` and the others return linked records**, as `serve` sends them, and not the keys of what a field links to.
- **A record that a client creates starts in the first state** of its `states`. It started in any of them.
- **`machine.define`, `fire`, `state` and more, exported by `ferrimock`,** are in place of `server.machineState()`, `machineCan()`, `machineFire()`, `machineSet()`, `machineCoverage()` and `resetMachines()`.
- **`services.fakeImage` takes `kind`, `style` and `format`**, and neither `type`, `imageType` nor `imageFormat`. Templates take `kind`, `text_color`, `bg_color`, `start_color`, `end_color`, `points` and `cells`, without other names for them.
- **HAR options have one name each**: `urlMatching`, `domains`, `excludeStaticAssets` and `sequenceRepeatedRequests`.
- **`check --accept` takes codes and names of rules.** `dead-mock`, `unsat-matcher` and `priority-tie` are `shadowed-mock`, `unsatisfiable-matcher` and `equal-priority-ambiguity`.
- **`AiResponse.*` takes the options of `response.ai`** of a mock file: `cadence: { ttft: "30ms", interToken, jitter }` and not `ttftMs`, `usage: { inputTokens, outputTokens }` and not `promptTokens`, and `thinkingSignature` for `signature`.
- **A consolidation profile in a file is written in `snake_case`**, and one in JavaScript in `camelCase`. Either took both.
- **A handler sees the query in `uri`** in templates and in Rust, as documented. It had the path only, so a GraphQL query sent with `GET` was not found by `serve: graphql`.
- **`ferrimock serve --cors` answers for each origin**, with credentials and with the headers that it may read, and leaves other `OPTIONS` requests to the mocks.
- **Rust: `MockConfig` has other fields**, as the table says. `ResponseConfig` has one `body: Body`. `StatesConfig` and `MachineConfig` hold `States`. `FakeImageRequest` has `kind` and `format`, and `FakeImageInput` is gone. `UpstreamOptions` and `MockAction::PatchUpstream` have no `pre_delay`. `MockDefinition` has `times` and no `once`, and `MatchConfig` makes its matcher itself, without a `RequestConfig`.

### Everything else

- **The newest `server.use()` wins**, as in MSW. Of two calls with a handler for the same route, the first one answered. Within one call the order is the one given, as before.
- **`restoreHandlers()` and `resetHandlers()` refill `times` as well as `{ once: true }`** in Node.
- **Templates serve generated files as files.** `{{ fake_png(...) }}`, `{{ fake_pdf(...) }}`, `{{ fake_jpeg(...) }}` and `{{ fake_image_*(...) }}` answered with base64 text. Other output is never decoded any more: a template that gave `pong` or `user1234` was taken for base64 and answered with the bytes it stands for.
- **A RegExp in `http.*` and `sse` matches the whole URL**, as in MSW, and still the bare path. One that names a host never matched.
- **Rust: `load_yaml_str` and `load_json_str` apply `world:`**, as loading a file does. It was skipped without a word.
- **Rust: `http.get()` and the other functions of a script return a handler.** Mock files need no change, and `drain_registered_mocks` still takes every handler that was made. A host whose scripts say which handlers to use passes those to `scripting::take_handlers` and `MockRegistry::add_runtime_mocks` and `reset_runtime_mocks` are `use()` and `resetHandlers()`.
- **Rust: an embedded realm takes `sse` and `ws.link` handlers**, and streams of `ai.*` and `mcp.*`. They were refused, or answered in one piece.
- **Rust: `WsConnection` gained `dial` and `ready`**, for hosts that connect to the real server themselves. Set them to `None` to keep what there was.
- **Scripts: an optional argument may be `undefined`**, as in `http.get(url, resolver, undefined)`, which threw. `request.url` is the URL as it was asked for where the host knows it, with repeated query parameters.
- **Scripts: `ws.link()` has `clients`, `broadcast` and `broadcastExcept`**, and the `ferrimock` module exports `machine`, `RequestHandler` and `isCommonAssetRequest`.
- **Scripts: `error.stack` begins with the name and the message**, as in Node, and a class of the runtime throws when it is called without `new`. They come with ferrijs 0.15, which compiles bytecode that 0.14 cached again.
- **Fake data is what it is named for.** Some generators gave what no client would take: a street address without a number, a longitude of 263, a ZIP code of three digits, `io` for a domain, a price with thirteen decimals, a JWT that did not decode, a credit card number of a length no issuer has used for years. They are valid now, a sentence is written as one, and telephone numbers, domains and IPv6 addresses are of those that are kept for examples. A seed gives other values than before for these.
- **One table of generators for templates, scripts, the command line and Node.** The command line had its own: `ferrimock fake data number` goes to 1000 from 1 and not from 0, `float` to 1 and not to 1000, and `timestamp` is a moment and not a number, which is `unix_timestamp`. `-f json` prints a ZIP code or a card number as the string it is.
- **A `user` and an `address` agree with themselves**: the email and the username are of the name, and the ZIP code is of the state. `address` has the fields of `fake_address()`.
- **`ferrimock import` and recordings write `json`** where that sends the same bytes, and consolidation reads both.
- **`ferrimock consolidate` keeps more of what it saw.** A request body is repeated where the answer repeated it, lists and pages are as many as they were, and money is no longer taken for a latitude. Consolidate a recording again to have it.
- **Rust: `FieldType` has `Generated` and `Nullable`, `Place` has `towns` instead of `cities`**, and `FakeDataInput` has `args`. `MockConfig` has `recorded_body`, which is `None` for a mock that is not from a recording.
- **A generator given `min` alone or `max` alone keeps to it.** `fake_number(min=5000)` ended the request, since the usual most is 1000. A size of more than 100,000 items or 10,000,000 characters is an error of the template.
- **`fake_array` takes any generator**, and an unknown `type` is an error where it was the text `[unknown type: ...]`.
- **`fake_avatar()`, `fake_placeholder()` and `fake_document()` answer with the file**, as the other images do. They answered with its base64.
- **`fake_image_qr` and `fake_image_barcode` make codes that scan**, of `text` where it is given. They drew what only looked like one. In Rust they take the text and return a `Result`.
- **Images and documents are drawn anew.** What a seed gave is another picture or text now. `ferrimock fake image` takes `--style` instead of `--shape`, and makes an image as large as suits its kind where it was 200 by 200. An avatar no longer has its size in the corner. In templates, an argument that an image does not have is an error.
- **A generated file has its `Content-Type`**, unless the mock names one. It had none.
- **Rust: `FakeImageRequest` has `style`, `title` and `data`**, `FakePdfRequest` and `PdfSpec` have `data`, `locale`, `scanned` and `password`, and `Block`, `Doc` and `Town` have more fields and variants. `ops::fake::Image` and `Pdf` have the same.
- **Records of `serve:` are what their fields are called.** `author`, `owner` and `created_by` are people, `publisher` is a company, a `year` is one of ours and a `rating` is from 1 to 5. They were phrases, and numbers of any size. The same seed gives other values for such fields.
- **`response.file` is served as by a file server**: with a `Content-Type`, an `ETag` and `Last-Modified`, `206` for a `Range` and `304` for what a client has. A path that is a folder serves what is in it.
- **`ferrimock serve` answers `HEAD` with the mock for `GET`**, where no mock is for `HEAD`. It answered `404`.
- **A body of more than 10 MB is read.** A mock that looks at bodies was given none. The most is 512 MB now, and more is answered with `413`.
- **A `ReadableStream` of a script handler is sent as it is written**, by the server and the proxy. It was read whole first, and could not go on for longer than a handler may run. In Rust, `DynamicResponse` has a `stream`, which `whole()` reads into `body`, and `MockMatcher::try_match_open` is for hosts that send bodies in pieces.
- **`json` has the type `application/json`** in a mock with a machine as well.
- **Rust: `BodySource::FileCached` holds a `StoredFile`**, there is a `BodySource::Folder`, and `BodyMatcher` has `Form`. `BodySource::fixed` gives the bytes of either kind that is in memory.
- **`sse:` mocks work in the browser build**, where they were refused.
- **Rust: `UrlPattern::Regex` and `HrefRegex` hold a `UrlRegex`**, which `UrlRegex::new` and `Regex::into` make. A route such as `/users/:id` is told by its segments and no longer compiled, which takes a third of the memory. `MockMatcher::explain_closest` is `explain` for the few mocks that came closest.
- **A recording leaves secrets out.** Passwords, tokens, cookies and `Authorization` are `[REDACTED]` in what `proxy --record` and a cassette write, and every status is recorded, not only `2xx`. `--record-secrets` keeps them. A cassette keeps the name you gave it, and a recording that is cut short is in a `.journal` file.
- **Lists of `serve: rest` say the truth about their pages.** `has_more`, `next_cursor`, `next` and `total_pages` were made up from their type, so a client that followed them did not stop. The `default` of a limit in the document is the length of a page. A list that has no parameter for pages answers with all records where `counts` or `records` says how many there are.
- **Errors of `serve: rest` look as the document says**, where it describes that status. They were `{ "error": { "status", "message" } }` always.
- **`GET` answers with the wrapper the document has**, such as `{ "data": { ... } }`. It was left out, with all fields that the wrapper does not have. A write that is answered with something else than the record, such as `{ "ok": true }`, is answered so.
- **A record made at `/users/7/posts` belongs to user 7.** It belonged to anybody.
- **The proxy reaches servers that speak HTTP/2.** Every request to one over HTTPS broke off, and small answers were missing from the recording.
- **Rust: `WorldConfig::cascade_delete` is a `CascadeDelete`**, `WorldSettings` has `records` and `keep_loose`, `Parameter` has `default`, and `Relation` has `shows`. `RecordInto` has `file` and `filters`, `RecordedRequest` has `origin` and `base64`, and `MockRecorder` takes an `Exchange`.
- **The server and the proxy listen on `::1` as well as on `127.0.0.1`**, on the same port, so `localhost` answers however it resolves.

## 0.13.0 to 0.14.0

- **Rust: scripts use the records and state machines of their registry.** `world` and `machine` in the script files of a `MockRegistry::with_world()` or `isolated()` registry worked on those of the process, unlike its templates and routes. `MockRegistry::new()` still shares them with the process. An embedder can bind a realm with `scripting::bind_world`, and give out a `scripting::world_object` and a `machine_object` for each of several registries. `clear_registered_mocks` also lets go of the world of the last registry.
- **`check trace` finds more leaked secrets.** `V062` knew `access_token` but not `accessToken`, and never a field called `token`. A recording that passed can fail now.
- **`check` reports events that no mock fires** as `U030 unfired-event`, because what is proved about a machine does not cover them. With `--strict` that fails the run.
- **More patterns are decided.** A pattern with ten or more alternatives, such as `/a|/b|...`, used to be `unchecked`. With the flags `(?mR)`, `^` and `$` were taken to match between `\r` and `\n`.
- **Script files get the real `Request`, `Response` and `Headers`.** They had others, which differed from Node's. Now, as in Node: `text()`, `json()`, `arrayBuffer()` and `formData()` return promises, so a missing `await` that used to work does not; a body is read once, so call `clone()` before reading it twice; an invalid header name or status throws; and `new HttpResponse('text')` has the content type `text/plain;charset=UTF-8`. `HttpResponse` extends `Response` and is no longer the same class. A handler can also return what `fetch` answered with, and listeners of `ws` and `sse` get real `MessageEvent`s and `CloseEvent`s. What `AiResponse.*` and `McpResponse.*` make is an `HttpResponse` too, so read it with `await response.json()` and `response.headers.get(name)` where it had a string in `body` and a plain object in `headers`.
- **Rust: the `scripting` feature needs Rust 1.101**, which ferrijs 0.14 asks for. Without it 1.99 is still enough.
- **Rust: `Proof::by_inductive_invariant` takes `Fn`** where it took `FnMut`, and `UncheckedReason` has a new variant, `ResultNotConfirmed`.

## 0.12.0 to 0.13.0

`ferrimock check` no longer passes when it did not check. Runs that were green can turn red:

- **Nothing decided is a failure (`E001`).** An empty directory, or a filter that leaves nothing to do, used to report `[PASS]`.
- **Input that does not load is a failure (`E002`).** A collection, schema or machine that failed to parse was logged and skipped. Fix it, or pass `--accept input-not-loaded`.
- **Unknown names in `invariants:` are errors.** A misspelled state used to make the invariant pass.
- **More dead mocks are found.** Requests now have to have a path that starts with `/`, so a mock behind `prefix:/` or `glob:/*` is reported.
- **`check --strict`** (`denyUnchecked` in JS) fails the run on anything that could not be decided. The default still only reports it.
- **Sampled results moved out of `provedCount`.** Traces, live servers, MCP, AI streams and sampled templates count in `sampledOkCount`. `provedCount` is the length of the new `proofs` list.
- **`serve: mcp` refuses unknown browser origins with 403.** Loopback origins, requests without `Origin`, and endpoints whose `match` names a host are unaffected. List other origins under `serve.mcp.allowed_origins`.
- **Overlapping parameter routes follow priority.** With `/a/:x/c` and `/a/b/:y` both loaded, `/a/b/c` always went to the second one, whatever the priorities said.
- **`:param` routes only match the path.** `/users/:id/profile` could match `/users/a?next=/profile`, depending on which other mocks were loaded.
- **`check mcp` calls fewer tools.** Following the MCP defaults, a tool is only called when it declares `readOnlyHint: true` or `destructiveHint: false`.
- **The command line is reorganized**, without the old names. Everyday commands are at the top level, a mock path is always the positional argument, and a flag means the same everywhere:

  | Before | Now |
  |---|---|
  | `mock serve -f FILE`, `mock serve --mocks DIR` | `serve [PATH]` |
  | `mcp serve --stdio -f FILE` | `serve FILE --stdio` |
  | `mock test -m POST --body BODY --debug` | `test URL -X POST -d BODY --explain` |
  | `mock validate` | `check` |
  | `mock create` | `new` |
  | `mock list`, `show`, `format`, `consolidate`, `export` | the same without `mock` |
  | `mock list --collection TEXT`, `mock export --collection TEXT` | `list --id TEXT`, `export --id TEXT` |
  | `mock convert IN OUT --static-assets` | `import IN -o OUT --keep assets` |
  | `check --against URL --mode sandbox` | `check live URL --sandbox` |
  | `check --trace HAR` | `check trace HAR` |
  | `check --openapi NEW --openapi-baseline OLD` | `check spec OLD NEW` |
  | `check conform PATH --against URL` | `check conform URL PATH` |
  | `check --export-quint FILE` | `export -o FILE.qnt` |
  | `check --export-repro curl --repro-out FILE` | `check --repro FILE.sh` |
  | `check --deny-unchecked`, `--rules` | `check --strict`, `--only` |
  | `check mcp --strict`, `--allow-destructive` | `check mcp --pedantic`, `--sandbox` |
  | `--timeout-ms 5000` | `--timeout 5s` |
  | `--json` | `-f json` |
  | `fake preview`, `fake pdf --preset KIND`, `fake image -W 800 -H 600` | `fake render`, `fake pdf KIND`, `fake image --size 800x600` |
  | `self-update`, `manpage` | `update`, `man` |

  `mock reload` and `mock recordings` are gone. The `ferrimock_cli::ops` functions are unchanged; the clap types moved to `ferrimock_cli::cli` and `commands`.
- **A misspelled key fails `check` (`V007`).** `delai: 2s` was ignored and passed. Serving still ignores it.
- **`serve: rest` refuses invalid requests with `400`**, as the real API would. Set `behaviour: { validate: off }` on the mount to accept anything, as before. In Rust, `Behaviour::default()` has the same default, and `Behaviour::none()` still turns everything off.
- **`serve`, `list`, `test` and `check` take an OpenAPI or GraphQL file** in place of a mock file. An OpenAPI file used to load as an empty collection.
- **MCP endpoints speak `2026-07-28` as well.** An endpoint without `protocol_version` answers both kinds of client. One that names an earlier version answers only clients that begin with `initialize`, as before. `mcp introspect` and `check mcp` ask for the new version first. In Rust, `McpEndpointPolicy::default().protocol_version` is now `None`.
- **`mcp.arguments`, `mcp.uri_params` and the other `mcp.*` names work in templates.** They were documented and rendered as written.
- **`serve: rest` answers with other values.** A number, boolean or numeric enum is one even where the field's name suggests text, integers that hold a time are seconds since 1970, and `currency`, `country`, `timezone`, `locale` and postal codes hold real ones. `oneOf: [X, null]` is read as `X`, `required` counts across `allOf`, links inside nested objects are filled in, and a record past the depth limit carries every field its schema requires instead of only its key. An entity reachable at `/subscriptions/{id}` is keyed by that alone. Seeds give other data than in 0.12.
- **`check live` and `strict` validation** accept `null` for `anyOf: [X], nullable: true`, and a discriminator value that is no schema name when the document has no `mapping`.
- **The CLI prints results and nothing else.** `test` exits with `1` when no mock answers, `new` does not overwrite a file, and `format` fails on a file it cannot read. Scripts that read the text of a report should use `-f json`: its first line is now `PASS  3 proved  (9ms)`. Routes are printed as written, `/users/:id`, also in the `404` explanation.
- **Mocks are looked for in `mocks/collections` and then `mocks`**, by every command.
- **Templates and guards read `captures` and `query` decoded.** `/users/a%20b` gives `captures.id == "a b"`, as JavaScript handlers always had it, and `+` in a query is a space. Remove `| urldecode` where you added it. `rewrite_path` still gets them as they were sent.
- **`serve: rest` finds keys that need encoding**, such as `/files/a%20b`.
- **`rewrite_path` is rendered by `ferrimock proxy`.** It was sent as written, braces included. `proxy --watch` now watches, and `port` and `host` of `ferrimock.toml` are used. A recording is also finished when the proxy is stopped with `SIGTERM`.
- **`delay:` waits once.** The standalone server waited twice for mocks with a fixed body, so `delay: 2s` took four seconds.
- **`match.url` takes `~regex`**, like every other field. A URL that started with `~` used to match nothing.
- **`query`, `headers` and `captures` always exist in templates.** `{{ query.page | default(value=1) }}` failed on a request without a query.
- **Overriding an operation of a `serve:` mount is no longer a `V002`.** It is reported as `V003` `overridden-operation`, for information.
- **The API of MSW 3** is there beside that of MSW 2: `ferrimock/http` and the other paths, `onUnhandledFrame`, `graphql.link(url).subscription()`, and generated documents as operation names.
- **TypeScript:** `import "ferrimock"` no longer brings syntax errors from the native module's types. `http` and `graphql` resolvers have their own types and take MSW's type parameters, so `http.get<{ id: string }>()` works.
- **`response:mocked` is emitted for `node:http` requests** that were mocked. They were reported as `response:bypass`.
- **`@ferrimock/playwright` handles WebSockets again.** Every connection threw.
- **`ferrimock` in script files of the command** also exports `world`, which was documented and missing, and the paths `ferrimock/http`, `ferrimock/graphql` and so on work there.
- **`server.addMock()` takes `serve:`**, like a mock file.
- **Rust:** `WorldConfig` gained `types`.
- **Rust: `engine` is smaller.** HAR files, recording and consolidation moved to the features `har` and `consolidator`, and `url` with them: about 100 crates instead of 145. Both are in the default features. With `default-features = false`, add the ones you use. The `patching` feature is gone, patches are always there.
- **YAML is read by `serde-saphyr`**, as YAML 1.2. A key given twice is an error with its line, and quoted text does not fill a number: write `status: 200`, not `status: "200"`. `0755` and `1_000` stay text. In Rust, `ferrimock::yaml` replaces `serde_yaml_ng`, also in `FerrimockError::Yaml`.
- **`proxy --record` keeps the first requests.** What arrived in the moment before the recording started was forwarded and not written. `proxy::start_recording_into` does the same in Rust.
- **`ferrimock import` fails when there is nothing to import.** It succeeded without writing the file.
- **Rust:** `CheckReport::from_parts` is replaced by `CheckReport::from_outcome(CheckOutcome { .. }, &config)`, the `proved_count` fields of the per-module outputs by `proofs: Vec<Proof>`, `CheckConfig` gained `deny_unchecked`, `MockCollectionConfig` gained `conformance`, `Counterexample` gained `script`, and `CheckCategory` gained `Conformance`.

## 0.11.0 to 0.12.0

- **`chrono` replaced by `jiff`:** Public timestamp fields and helpers now use `jiff::Timestamp` / `jiff::Zoned` rather than `chrono::DateTime`.
- **First-class `mcp` and `ai` grammar:** MCP has moved out of `ai` into its own top-level protocol (`match.mcp`, `response.mcp`, `serve: mcp`, `ferrimock::mcp`, `handler::mcp`, and `mcp.*` / `McpResponse` in JS/TS). AI/LLM mocking uses `match.ai`, `response.ai`, `handler::ai`, and `ai.*` / `AiResponse`.
- **`fake-media` feature split:** Procedural PNG/JPEG image and PDF generation moved behind the optional `fake-media` feature (still enabled in `default`, excluded from lean `default-features = false, features = ["engine"]` builds).
- **`MockCollectionConfig` gained `invariants`:** Rust callers constructing `MockCollectionConfig` literally should add `invariants: Vec::new()` or `..Default::default()`.
- **Unified generator category casing:** `services::fake_data::list_generators` (and Node `services.listGenerators`) now uses canonical lowercase category names (e.g. `"identity"`, `"internet"`, `"finance"`).

## 0.10.0 to 0.11.0

`MockMatcher::try_match_parts`, the entry point for a host that forwards unmatched
requests itself, now treats a handler's markers the way the standalone server does.
A handler that falls through hands the request to the next matching mock,
`passthrough()` returns `None` so the host forwards the request, and
`network_error: true` (or `HttpResponse.error()`) returns the new
`MockAction::NetworkError { mock_id }`. Before, all three came back as an ordinary
`FullMock` carrying a marker header.

`MockAction` is now `#[non_exhaustive]`, so a host needs an arm for `NetworkError`
and a wildcard arm, and later actions will not break its build again. Fail the
request in the wildcard arm rather than forwarding it: a mock matched, so forwarding
sends a request meant to stay local (a simulated outage, say) to the real upstream.
`ferrimock::services::serve::network_error_response(mock_id)` builds the response
that tears the connection down, which is what the server and the proxy send.

## 0.3.0 to 0.4.0

Six breaking changes, all of them in the state machines and the world doctor.
The short version: **nothing in the mock engine, the templates, the recorder or
the consolidator moved.** YAML mock files, HAR recordings and `setupServer`
handlers written against 0.3.0 all still work unchanged. What breaks is Rust
code that constructs the config structs field by field, or matches
exhaustively on the doctor's checks.

### Config structs gained fields

`MockConfig` gained `when`, `states` and `fire`; `MockCollectionConfig` gained
`machines`; `StateConfig` and `core::machine::State` gained `on` and `after`;
`CoverageReport` gained `unreached_states` and `untaken_edges`. Every one is
additive, and every one breaks a struct literal that listed all the fields.

```rust
// before
let config = MockConfig { id, priority, /* ... every field ... */ };

// after: let the defaults fill in what you did not set
let config = MockConfig { id, priority, ..MockConfig::default() };
```

`..Default::default()` is the fix, and it keeps working the next time a field
is added.

### `core::machine::Machine` no longer exposes its fields

`states` was public and is now private, and the new `on` is private too. A
machine is built by the config loader from a `machines:` block, which is how
every supported path already reached it; read its shape through the methods
rather than the fields.

### `doctor::Check` gained three variants

`UnreachableState`, `ShapeDisagreement` and `CrowdedDay`. A `match` over
`Check` needs a `_ => {}` arm, or arms for the three.

### `WorldConfig::field_rules` takes an argument

It now takes the collection's `machines`, because a field rule can name a
machine's state and resolving that needs the declarations. Pass `None` if you
declare no machines:

```rust
let rules = world_config.field_rules(None)?;
```

### Why the version jumped a minor rather than a patch

`cargo-semver-checks` reports these against the published 0.3.0, so the release
is 0.4.0 even though the surface most people use is unchanged. If you only load
mocks from files, nothing here applies to you.

## 0.2.0 to 0.3.0

Nine breaking changes, all of them in the entity world and the spec-derived
backends. The short version: **a world built from the same seed is not the same
world it was in 0.2.0.** Different instance counts, different ids, different
timestamps, and fields that used to always be present are now sometimes absent.

If you assert on generated values — golden files, recorded snapshots, hard-coded
ids — expect to re-record them once. Nothing here changes the shape of a
response, only the values in it and how many records there are.

### The world is a different size

`world.count` no longer applies one number to every entity. Counts derive from
each entity's place in the graph, so something at the root of a hierarchy gets
fewer instances than its children.

- Pin what you depend on with `world.counts: { User: 25 }` — a count stated per
  entity is taken literally and is unaffected.
- `world.scale` multiplies whatever the defaults resolve to, for a bigger or
  smaller world without naming every entity.
- `count: 0` now means zero. It previously produced one instance of everything,
  because the clamp that stops a scale factor rounding a real count away was
  also rounding an explicit zero up. An empty world you fill through the API is
  now reachable.

### Ids and timestamps changed, and now agree with each other

Records have a history. Creation times come from a monotone function of an
instance's ordinal, with weekly and daily structure, and ids sort in the same
order as the times beside them.

- Hard-coded ids in tests will not resolve. Read one from a list response
  instead of writing it down.
- The window is anchored relative to now rather than to a fixed range, so
  timestamps stay plausible as time passes instead of receding into the past.

### Optional fields are sometimes absent, and sometimes null

`required` and `nullable` were one flag and are now two, because they are two
facts. An optional property is now genuinely missing from some records; a
nullable one is genuinely null.

- A client that assumed every declared field is present on every record will
  see gaps. That is what the schema said all along.
- Filters treat an absent field as matching only `!=`, so a query filtering on
  a field some records omit returns fewer of them.

### Relations answer from one mechanism

`folder.parent`, `folder.children` and `folder.children_count` could each
answer from a different mechanism and disagree. They now agree.

- Any test that depended on the old disagreement — most likely a count that did
  not match the collection beside it — will change.
- Hierarchies have roots. A self-relation is laid out in levels, so a parent is
  always above its child and a breadcrumb walk terminates. Previously about a
  third of records in a hierarchy were their own parent.
- Deleting cascades to the bottom rather than one level down.

### `viewer`, `me` and `GET /me` need to be told who is asking

A root field returning a single entity with no argument used to answer with
record zero, for every caller, token or not.

- Name the entity a credential is an instance of: `world.viewer: User`.
- Which instance is derived from the credential, so one token is the same person
  on every request and across a restart, and two tokens are two people.
- Without `world.viewer`, these endpoints answer with an error rather than
  quietly handing back the first record.

### Writes actually write

Mutations whose key arrives inside an input object — `deleteUser(input: { id })`,
the Relay convention — used to classify as unclassified and answer with a
well-formed payload while changing nothing.

- Those mutations now apply. A test that passed because a delete did nothing
  will start failing, and it was passing for the wrong reason.
- The same is true of a mutation whose payload carries no entity at all
  (`DeleteUserResponse { errors }`): the entity comes from the mutation's name.
- `PUT`/replace really replaces. A replacement that omits a field no longer gets
  that field back from the derived layer on the next read.

### REST answers with the shape its own document declared

Where one entity is described by both a GraphQL schema and an OpenAPI document,
the store merges the fields but each surface now answers in its own contract.

- A REST response no longer carries properties its document never declared.
  If you were relying on a field that only the GraphQL schema mentions, declare
  it in the document too.
- GraphQL is unaffected: a selection set already projects.

### Non-null lookups that miss are errors

A non-null field whose record does not exist used to surface the executor's
`internal: non-null types require a return value`. It now answers with an error
naming the entity and the key. Nullable fields still answer null.

## New in 0.3.0, worth knowing about

- `world.persistence: state.json` keeps a world's writes across a restart. What
  is written is the delta — the writes laid over the seed — not the entities,
  and it is written when the process stops rather than on every mutation. A run
  killed outright starts from its seed again.
- `ferrimock world doctor` lints a generated world for the things that give a
  mock away: uniform enums, fields that are never absent, arrays of constant
  length, numbers whose support never moves, ids that do not order with time.
- `ferrimock world explain` reports the entities, the rule and confidence behind
  every inferred relation, and which operations are answered from the world.
