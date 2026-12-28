# CLI Reference

`ferrimock` is one binary. [Install it](/guide/installation), then:

```bash
ferrimock new "/api/users/:id" --template   # write a mock
ferrimock serve --watch                     # answer requests, reload on save
ferrimock check                             # prove things about your mocks
```

The same things look the same in every command:

- **Mocks are the positional argument**, a file or a directory. Without it, commands use `collections_dir` of the [configuration](/guide/installation), then `mocks/collections`, then `mocks`. The `MOCKS_DIR` variable goes before all of them.
- **`-m, --mocks`** is that path where the command is about something else, such as `ferrimock test URL`.
- **`-o`** is a file to write, **`-f`** how to print.
- **`-X`, `-H` and `-d`** are what they are in curl. `-d @FILE` reads the body from a file.
- **Times have a unit**: `500ms`, `5s`, `2m`.

`ferrimock help <command>` prints this page for one command.

## Options of every command

| | |
|---|---|
| `--seed <N>` | Make fake data repeatable |
| `--config <FILE>` | Configuration file (default: ./ferrimock.toml) |
| `-q, --quiet` | Only print results and errors |
| `-v, --verbose` | Print debug logs; `--log-level` has more steps |
| `--log-level <LEVEL>` | How much to log: `error`, `warn`, `info`, `debug`, `trace` (default: `warn`) |
| `--color <WHEN>` | Color the output: `auto`, `always`, `never` (default: `auto`) |

Exit codes: `0` when all is well, `1` when a check failed or something went wrong, `2` when the command line is not understood.

## Mocks

### `ferrimock new`

Writes a mock. Without a URL it asks for everything.

```bash
ferrimock new "/api/users/:id" --id get-user -d '{"name": "Ada"}'
ferrimock new /api/orders -X POST --status 201 --template
ferrimock new
```

| | |
|---|---|
| `[URL]` | URL to match, such as `/api/users/:id` |
| `-X, --method <METHOD>` | Method to match (default: `GET`) |
| `--status <CODE>` | Status to answer with (default: `200`) |
| `-d, --data <BODY>` | Body to answer with, or `@FILE` |
| `--template` | Answer with a template full of fake data |
| `--id <ID>` | Name of the mock (default: made from the URL) |
| `--priority <N>` | Higher wins when several mocks match (default: `100`) |
| `--collection <NAME>` | Collection it belongs to |
| `--kind <KIND>` | What to begin with: `http`, `records`, `sse`, `ws` (default: `http`) |
| `-i, --interactive` | Ask, starting from the flags given |
| `-o, --output <FILE>` | File to write (default: named after the mock, among your mocks) |

### `ferrimock serve`

Answers requests from mocks: HTTP, GraphQL, SSE, WebSocket, LLM and MCP on one port. A request nothing matches gets a 404 that says which mocks were close.

```bash
ferrimock serve --watch --log
ferrimock serve mocks/orders.yaml --port 8080 --cors
ferrimock serve api.openapi.yaml            # an API description works as it is
ferrimock serve mocks/ops-mcp.yaml --stdio
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `-p, --port <PORT>` | Port to listen on (default: 3006) |
| `--host <HOST>` | Address to listen on (default: 127.0.0.1) |
| `-w, --watch` | Reload mocks when their files change |
| `--cors` | Let web pages of other origins call it |
| `--log` | Print a line for every request, with the mock that answered |
| `--open` | Open it in the browser |
| `--no-explain` | Leave the reason out of 404 answers |
| `--render-endpoint` | Also render templates sent to `POST /__mock/render` |
| `--stdio` | Speak MCP over stdin and stdout instead of listening |
| `--endpoint <PATH>` | Path of the MCP endpoint to serve with --stdio (default: `/mcp`) |

### `ferrimock test`

Shows which mock would answer a request, without a server.

```bash
ferrimock test /api/users/42 --render
ferrimock test /api/orders -X POST -H "Content-Type: application/json" -d @order.json --explain
```

| | |
|---|---|
| `<URL>` | Path to request, with its query |
| `-X, --method <METHOD>` | Method to request with (default: `GET`) |
| `-H, --header <HEADER>` | Header to send, as `Name: Value` (repeatable) |
| `-d, --data <BODY>` | Body to send, or `@FILE` |
| `-m, --mocks <PATH>` | Mock file or directory (default: ./mocks) |
| `--explain` | Go through every mock and what it failed on |
| `--render` | Print the response it would send |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json` (default: `text`) |

### `ferrimock list`

```bash
ferrimock list --long
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--id <TEXT>` | Only mocks with this in their name |
| `-l, --long` | Add what each one matches and answers |

### `ferrimock show`

```bash
ferrimock show get-user
```

| | |
|---|---|
| `<ID>` | Name of the mock |
| `[PATH]` | Mock file or directory (default: ./mocks) |

### `ferrimock format`

```bash
ferrimock format                  # every file of the directory
ferrimock format --check          # for CI
ferrimock format - < users.yaml   # to stdout, for editors
```

| | |
|---|---|
| `[PATH]` | Mock file or directory, or `-` for stdin (default: ./mocks) |
| `--check` | Change nothing, and fail if a file would change |

## Verification

[Verification](/verify/overview) explains what is proved and what is only tested. [Codes](/verify/codes) lists every finding.

### Report options

All `check` commands but `check learn` take these.

| | |
|---|---|
| `-f, --format <FORMAT>` | How to print the report: `text`, `json`, `sarif`, `junit`, `github` (default: `text`) |
| `-o, --output <FILE>` | Write the report to this file |
| `--repro <FILE>` | Write something that reproduces the findings: `.sh`, `.test.ts`, `.rs` or `.har` |
| `--accept <RULE>` | Do not fail because of this code or rule (repeatable) |
| `--lenient` | Do not fail because of warnings |
| `--strict` | Also fail when something could not be decided |

### `ferrimock check`

Checks files, without a network. Files that do not load are reported first, with the line.

```bash
ferrimock check
ferrimock check ./mocks --openapi api.yaml --strict
ferrimock check mocks/orders.yaml --repro repro.test.ts
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--openapi <FILE>` | OpenAPI document (repeatable) |
| `--graphql <FILE>` | GraphQL schema (repeatable) |
| `--mcp <FILE>` | MCP manifest (repeatable) |
| `--only <KIND>` | Only these kinds of check: routing, contract, world, machine, invariant, mcp |
| `--max-depth <N>` | Steps to follow a state machine before giving up (default: `12`) |
| `--max-states <N>` | States to look at before giving up (default: `16384`) |

### `ferrimock check conform`

Tests a server against the `machines:` of your mocks. See [Conformance](/verify/conformance).

```bash
ferrimock check conform http://localhost:8080 mocks/orders.yaml --openapi api.yaml
```

| | |
|---|---|
| `<URL>` | Address of the API |
| `[PATH]` | Mock file or directory with `machines:` and `conformance:` |
| `--openapi <FILE>` | OpenAPI document to take requests from (repeatable) |
| `--machine <NAME>` | Only this state machine |
| `--auth <VALUE>` | `Authorization` header to send. Left out of reports |
| `--extra-states <N>` | Hidden states of the server to rule out, beyond those of the machine (default: `1`) |
| `--max-tests <N>` | Most tests to run; `--extra-states` is lowered to fit (default: `5000`) |
| `--workers <N>` | Tests to run at once (default: `8`) |
| `--timeout <TIME>` | Time to wait for an answer (default: `5s`) |
| `--races <N>` | Times to send each pair of events at once, in each state; 0 for never (default: `5`) |
| `--walks <N>` | Random walks to take (default: `50`) |
| `--walk-length <N>` | Steps of each walk (default: `25`) |

### `ferrimock check learn`

```bash
ferrimock check learn http://localhost:8080 --machine order --openapi api.yaml -o learned.yaml
```

| | |
|---|---|
| `<URL>` | Address of the API |
| `[PATH]` | Mock file or directory with `machines:` and `conformance:` |
| `--openapi <FILE>` | OpenAPI document to take requests from (repeatable) |
| `--machine <NAME>` | Only this state machine |
| `--auth <VALUE>` | `Authorization` header to send. Left out of reports |
| `--extra-states <N>` | Hidden states of the server to rule out, beyond those of the machine (default: `1`) |
| `--max-tests <N>` | Most tests to run; `--extra-states` is lowered to fit (default: `5000`) |
| `--workers <N>` | Tests to run at once (default: `8`) |
| `--timeout <TIME>` | Time to wait for an answer (default: `5s`) |
| `-o, --output <FILE>` | File to write (default: stdout) |

### `ferrimock check live`

Sends only `GET` unless you add `--sandbox`. See [Recordings and live servers](/verify/trace-and-live).

```bash
ferrimock check live http://localhost:8080 --openapi api.yaml
ferrimock check live http://localhost:8080 --openapi api.yaml --sandbox --concurrency 8
```

| | |
|---|---|
| `<URL>` | Address of the API |
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--openapi <FILE>` | OpenAPI document (repeatable) |
| `--graphql <FILE>` | GraphQL schema (repeatable) |
| `--mcp <FILE>` | MCP manifest (repeatable) |
| `--sandbox` | Also create, change and delete data. Use a test environment |
| `--concurrency <N>` | Requests to send at once, to look for lost updates and duplicates |
| `--max-sequences <N>` | Sequences of requests to try (default: `16`) |
| `--no-shrink` | Report the first sequence that failed, without looking for a shorter one |
| `--auth <VALUE>` | `Authorization` header to send |
| `--other-auth <VALUE>` | `Authorization` header of somebody who must not see the data of `--auth` |
| `--timeout <TIME>` | Time to wait for an answer (default: `5s`) |

### `ferrimock check trace`

```bash
ferrimock check trace session.har ./mocks --openapi api.yaml
```

| | |
|---|---|
| `<HAR>` | HAR recording |
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--openapi <FILE>` | OpenAPI document (repeatable) |
| `--graphql <FILE>` | GraphQL schema (repeatable) |
| `--mcp <FILE>` | MCP manifest (repeatable) |

### `ferrimock check spec`

```bash
ferrimock check spec api.v1.yaml api.v2.yaml
```

| | |
|---|---|
| `<OLD>` | Document clients were written for |
| `<NEW>` | Document that replaces it |

### `ferrimock check mcp`

See [MCP servers and LLM streams](/verify/mcp-ai-oracles) for this and the next.

```bash
ferrimock check mcp http://localhost:3006/mcp --manifest ops.mcp.json
ferrimock check mcp --stdio "ferrimock serve mocks/ops.yaml --stdio"
```

| | |
|---|---|
| `[URL]` | Address of the MCP endpoint |
| `--stdio <COMMAND>` | Start this command and talk to it over stdin and stdout |
| `--manifest <FILE>` | Manifest the server has to agree with |
| `--sandbox` | Also call tools that may change something. Use a test environment |
| `--pedantic` | Treat broken recommendations of the protocol as errors |
| `-H, --header <HEADER>` | Header to send, as `Name: Value` (repeatable) |
| `--timeout <TIME>` | Time to wait for an answer (default: `5s`) |

### `ferrimock check ai`

```bash
ferrimock check ai http://localhost:3006/v1/chat/completions --protocol openai_chat
```

| | |
|---|---|
| `<URL>` | Address of the endpoint |
| `--protocol <PROTOCOL>` | Protocol it speaks: `openai_chat`, `openai_responses`, `anthropic`, `gemini` |
| `-d, --data <BODY>` | Body to send, or `@FILE` (default: a short prompt) |
| `--tools <FILE>` | JSON file with a schema for each tool (default: taken from the body) |
| `-H, --header <HEADER>` | Header to send, as `Name: Value` (repeatable) |
| `--timeout <TIME>` | Time to wait for the answer (default: `30s`) |

## Traffic

[Proxy, VCR and HAR](/concepts/proxy-vcr-har) has the details of these.

### `ferrimock proxy`

```bash
ferrimock proxy http://localhost:8080
ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 --watch
ferrimock proxy http://localhost:8080 --record ./recordings --record-format har
ferrimock proxy --forward --mitm all --vcr replay-strict --cassette cassettes/checkout.yaml
```

| | |
|---|---|
| `[URL]` | Server to forward to |
| `-r, --route <PATH=URL>` | Forward a path to its own server, as `/api=http://localhost:8080` (repeatable) |
| `-p, --port <PORT>` | Port to listen on (default: `3010`) |
| `--host <HOST>` | Address to listen on (default: `127.0.0.1`) |
| `--log` | Print a line for every request |
| `-m, --mocks <PATH>` | Mock file or directory (default: ./mocks) |
| `-w, --watch` | Reload mocks when their files change |
| `--no-mocks` | Use no mocks, only forward |
| `--record <DIR>` | Write forwarded traffic into this directory |
| `--learn <DIR>` | Record, and learn the API into this directory when stopped |
| `--learn-as <LANGUAGE>` | What `--learn` writes its files in: `ts`, `yaml` (default: `ts`) |
| `--record-format <FORMAT>` | Format of what is recorded: `json`, `yaml`, `har` (default: `json`) |
| `--record-secrets` | Write passwords, tokens and cookies as they are, instead of `[REDACTED]` |
| `--cassette <PATH>` | Recording to answer from, and to add to |
| `--vcr <MODE>` | How to use the cassette: `passthrough`, `replay-strict`, `record-new`, `record-all` (default: `passthrough`) |
| `--strip-prefix` | Take the matched path of a route off before forwarding |
| `--preserve-host` | Forward the `Host` the browser sent |
| `--insecure` | Accept certificates that do not validate |
| `--no-http2` | Only speak HTTP/1.1 to servers |
| `--timeout <TIME>` | Time to wait for response headers; `0s` for no limit (default: `60s`) |
| `--tls` | Serve HTTPS, with a certificate made for it |
| `--tls-name <NAME>` | Name in that certificate (repeatable) |
| `--tls-cert <FILE>` | Certificate of your own to serve HTTPS with |
| `--tls-key <FILE>` | Private key of `--tls-cert` |
| `--forward` | Be the `HTTP_PROXY` and `HTTPS_PROXY` of other programs |
| `--mitm <WHICH>` | Which HTTPS connections to open: those with mocks, all, or none: `selective`, `all`, `off` (default: `selective`) |
| `--bypass <HOST>` | Never open connections to this host (repeatable) |
| `--ca-dir <DIR>` | Directory of the certificate authority that opens them |
| `--print-ca` | Print that authority's certificate and exit |

### `ferrimock learn`

Reads recordings, and writes an OpenAPI document, records and a mock file that [remember what a client does](/concepts/learn).

```bash
ferrimock learn session.har -o mocks
ferrimock learn mocks/recordings --domain example.com --dry-run
ferrimock proxy http://localhost:8080 --learn mocks
```

| | |
|---|---|
| `<URL|RECORDING>` | The URL of a server, or recordings: sessions, HAR files, or directories with them |
| `-o, --output <DIR>` | Directory to write into (default: ./mocks) |
| `--as <LANGUAGE>` | What to write the files in: `ts`, `yaml` (default: `ts`) |
| `-p, --port <PORT>` | Port to listen on in front of a server (default: `3010`) |
| `--name <NAME>` | Name of the files, instead of one made from the host |
| `--domain <HOST>` | Only requests to this host and its subdomains (repeatable) |
| `--force` | Write over what you changed |
| `--dry-run` | Only say what would be learned |
| `--fail-under <RATIO>` | Fail when less than this share of the replay is right, such as 0.95 |
| `-f, --format <FORMAT>` | How to print the report: `text`, `json` (default: `text`) |

### `ferrimock import`

```bash
ferrimock import session.har -o mocks/session.yaml --domain api.example.com --no-delays
```

| | |
|---|---|
| `<HAR>` | Recording to read |
| `-o, --output <FILE>` | File to write, `.yaml` or `.json` |
| `--domain <HOST>` | Only requests to this host and its subdomains (repeatable) |
| `--keep <WHAT>` | What to keep that is usually left out (repeatable): `assets`, `preflight`, `redirects`, `absolute-urls`, `browser-headers`, `infra-headers`, `secret-headers` |
| `--no-delays` | Answer at once instead of after the recorded time |
| `--flatten-repeats` | Always give a repeated request its first answer, instead of the recorded ones in order |
| `--extract-bodies <KB>` | Put response bodies larger than this many KB into files of their own |
| `-i, --interactive` | Go through the URL patterns before writing |

### `ferrimock export`

```bash
ferrimock export -o mocks.har
ferrimock export mocks/orders.yaml -o orders.qnt
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `-o, --output <FILE>` | File to write: `.har`, or `.qnt` for the state machines and invariants |
| `--id <TEXT>` | Only mocks with this in their name |

### `ferrimock consolidate`

```bash
ferrimock consolidate session.har -o mocks/api.yaml --verify session.har --fail-under 0.95
```

| | |
|---|---|
| `<FILE>` | Recording or mock collection to read |
| `-o, --output <FILE>` | File to write, `.yaml` or `.json` |
| `--profile <FILE>` | What to know about this API: version segments, ids, cursors, secrets |
| `--min-pattern <N>` | Similar requests it takes to make a pattern (default: `3`) |
| `--generalize` | Make patterns of requests recorded only once, too |
| `--no-templates` | Keep recorded values instead of writing templates |
| `--verify <RECORDING>` | Replay this recording through the result |
| `--fail-under <RATIO>` | Fail when less than this share of the replay is right, such as 0.95 |
| `--stats` | Print how the patterns came about |

### `ferrimock diff`

```bash
ferrimock diff before.har after.har --ignore-volatile --fail-on-breaking
```

| | |
|---|---|
| `<OLD>` | Recording, mock file or directory to compare with |
| `<NEW>` | Recording, mock file or directory that replaces it |
| `--fail-on-breaking` | Fail when a change would break clients |
| `--ignore-volatile` | Ignore values that differ every time: ids, times, tokens |
| `--ignore-header <NAME>` | Ignore this response header (repeatable) |
| `--latency-threshold <PERCENT>` | Report answers that got slower by this many percent (default: `50`) |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json` (default: `text`) |

## Data and Protocols

### `ferrimock fake data`

[Templates and fake data](/concepts/templates-and-fake-data) lists what there is.

```bash
ferrimock fake data email -n 5
ferrimock --seed 42 fake data name -n 3 -f csv   # the same every time
```

| | |
|---|---|
| `<GENERATOR>` | Generator, such as `email`; `ferrimock fake list` has them all |
| `-n, --count <N>` | Values to print (default: `1`) |
| `--min <N>` | Smallest number |
| `--max <N>` | Largest number |
| `--words <N>` | Words in a text |
| `--length <N>` | Characters in a token |
| `--with <NAME=VALUE>` | Any other argument of the generator, such as `locale=de-DE` |
| `--copy` | Copy it to the clipboard as well |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json`, `csv` (default: `text`) |

### `ferrimock fake image`

```bash
ferrimock fake image photo --style sea --size 1600x900 -o hero.jpg
ferrimock fake image avatar --initials AL --size 128 -o ada.png
ferrimock fake image identicon --for ada -o ada.png
```

| | |
|---|---|
| `[KIND]` | photo, person, product, logo, screenshot, chart, map, qr and more; `ferrimock fake list --category image` (default: `placeholder`) |
| `--size <WxH>` | Size in pixels, as `800x600` or `256` (default: what suits the kind) |
| `-f, --format <FORMAT>` | Format (default: from the file name, then png): `png`, `jpeg`, `webp`, `gif`, `bmp`, `ico`, `svg` |
| `--quality <N>` | JPEG quality, 1 to 100 (default: `85`) |
| `--style <NAME>` | Which one of its kind, such as `sea` of a photo; an unknown one lists them |
| `--title <TEXT>` | Heading: chart, screenshot, banner, diagram |
| `--data <JSON>` | Numbers of a chart, or what a document is about: JSON, `@FILE`, or `-` for stdin |
| `--text <TEXT>` | Text on it, or the name of whom or what it is of; what a qr or barcode says |
| `--initials <LETTERS>` | Letters: avatar |
| `--background <COLOR>` | Background, as `#1e293b` |
| `--text-color <COLOR>` | Color of the text, or the leading color of what is drawn |
| `--from <COLOR>` | First color: gradient |
| `--to <COLOR>` | Last color: gradient |
| `--direction <WAY>` | Direction: gradient, stripes: `horizontal`, `vertical`, `diagonal` (default: `horizontal`) |
| `--points <N>` | Points of a chart, digits of a barcode |
| `--cells <N>` | Cells: qr, heatmap, identicon, scan |
| `--rows <N>` | Rows: heatmap |
| `--octaves <N>` | Detail: plasma |
| `--for <NAME>` | What it stands for, so that the same name gives the same picture: identicon |
| `--dark` | Dark: screenshot, chart, map, logo |
| `--colored` | In color: noise |
| `-o, --output <FILE>` | File to write; with `-n`, put `%n` where the number goes |
| `-n, --count <N>` | Files to write (default: `1`) |
| `--base64` | Print it as base64 instead |
| `--data-uri` | Print it as a `data:` URI instead |
| `--open` | Open it when done |

### `ferrimock fake file`

```bash
ferrimock fake file orders.xlsx --rows 500
ferrimock fake file invoice.eml --data @order.json
ferrimock fake file photo.jpg --bytes 5MB
```

The name says the format and what the file is about. See [Images, Documents & Files](/concepts/files).

| | |
|---|---|
| `<NAME>` | Name with its extension; `ferrimock fake list --category file` has the formats |
| `--about <WHAT>` | What it is about where the name does not say, such as `invoice`, `customers` or `sea` |
| `--title <TEXT>` | Heading |
| `--text <TEXT>` | Text of your own |
| `--data <JSON>` | What it is made of, such as an order or a list of records: JSON, `@FILE`, or `-` for stdin |
| `--locale <LOCALE>` | Whose names, money and dates it has, such as `de-DE` |
| `--rows <N>` | Rows of a table, events, contacts, points or lines |
| `--seconds <N>` | Length of a recording |
| `--size <WxH>` | Size of an image or a film in pixels, as `800x600` or `256` |
| `--contains <NAME>` | Name of a file in the archive, or that the message brings (repeatable) |
| `--bytes <SIZE>` | Exact size of the file, which still opens, such as `5MB` or `10KiB` |
| `--fault <WHAT>` | What is wrong with it: `truncated`, `corrupt`, `empty` |
| `-o, --output <FILE>` | File to write; with `-n`, put `%n` where the number goes |
| `-n, --count <N>` | Files to write (default: `1`) |
| `--base64` | Print it as base64 instead |
| `--data-uri` | Print it as a `data:` URI instead |
| `--open` | Open it when done |

### `ferrimock fake pdf`

```bash
ferrimock fake pdf invoice -o invoice.pdf
ferrimock fake pdf report --pages 4 --chart bar:8 --watermark DRAFT -o report.pdf
```

| | |
|---|---|
| `[KIND]` | invoice, contract, report, resume and more; `ferrimock fake list --category pdf` (default: `plain`) |
| `--pages <N>` | Pages it has at least (default: `1`) |
| `--repeat` | Repeat the content to fill them, instead of adding empty ones |
| `--title <TEXT>` | Heading |
| `--data <JSON>` | What it is about, such as an order of your API: JSON, `@FILE`, or `-` for stdin |
| `--locale <LOCALE>` | Whose names, money and dates it has, such as `de-DE` |
| `--text <TEXT>` | Text of your own |
| `--paragraphs <N>` | Paragraphs to add (default: `0`) |
| `--table <ROWSxCOLS>` | Table to add (repeatable) |
| `--chart <SHAPE:POINTS>` | Chart to add, such as `bar:8` (repeatable) |
| `--image <WxH>` | Image to add (repeatable) |
| `--list <N>` | List to add, by number of items (repeatable) |
| `--fields <N>` | Labels with values to add, by number (repeatable) |
| `--callouts <N>` | Callouts to add (default: `0`) |
| `--columns <COLSxPARAGRAPHS>` | Text in columns to add |
| `--paper <SIZE>` | Paper: `a3`, `a4`, `a5`, `letter`, `legal`, `tabloid` (default: `a4`) |
| `--orientation <WAY>` | Which way the paper lies (default: what suits the kind): `portrait`, `landscape` |
| `--font <NAME>` | Font: `helvetica`, `times`, `courier` |
| `--accent <COLOR>` | Color of headings and lines |
| `--margin <N>` | Margin in points |
| `--watermark <TEXT>` | Text across every page |
| `--header <TEXT>` | Line at the top of every page; empty for none |
| `--footer <TEXT>` | Line at the bottom of every page; empty for none |
| `--scanned` | Pictures of the pages instead of text, as a scanner makes them |
| `--no-page-numbers` | Leave page numbers out |
| `--password <TEXT>` | Password that opens it |
| `--author <NAME>` | Author in the document information |
| `--subject <TEXT>` | Subject in the document information |
| `--keywords <WORDS>` | Keywords in the document information |
| `-o, --output <FILE>` | File to write; with `-n`, put `%n` where the number goes |
| `-n, --count <N>` | Files to write (default: `1`) |
| `--base64` | Print it as base64 instead |
| `--data-uri` | Print it as a `data:` URI instead |
| `--open` | Open it when done |

### `ferrimock fake render`

```bash
ferrimock fake render '{"id": "{{ fake_uuid() }}"}' -n 5
ferrimock fake render @user.json.tera --context '{"name": "Ada"}'
```

| | |
|---|---|
| `<TEMPLATE>` | Template, or `@FILE` |
| `--context <JSON>` | What the template can use, as JSON |
| `-n, --count <N>` | Times to render it (default: `1`) |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json` (default: `text`) |

### `ferrimock fake list`

```bash
ferrimock fake list email
ferrimock fake list --category image --long
```

| | |
|---|---|
| `[SEARCH]` | Only generators with this in their name |
| `--category <NAME>` | Only this category |
| `-l, --long` | Add descriptions and examples |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json` (default: `text`) |

### `ferrimock fake serve`

```bash
ferrimock fake serve --port 3005 --cors
```

| | |
|---|---|
| `-p, --port <PORT>` | Port to listen on (default: `3005`) |
| `--host <HOST>` | Address to listen on (default: `127.0.0.1`) |
| `--cors` | Let web pages of other origins call it |
| `--log` | Print a line for every request |
| `--open` | Open it in the browser |

### `ferrimock world explain`

The data behind [`serve:` mocks](/concepts/serve-and-world).

```bash
ferrimock world explain --long
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `-l, --long` | Add the fields of every entity |

### `ferrimock world doctor`

```bash
ferrimock world doctor --lenient
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--accept <CHECK>` | Do not fail because of this check (repeatable) |
| `--lenient` | Only fail for data no real service would return |

### `ferrimock world fit`

```bash
ferrimock world fit session.har -o mocks/world.yaml
```

| | |
|---|---|
| `<RECORDING>` | Recordings to measure, sessions or HAR files |
| `-m, --mocks <PATH>` | Mock file or directory with the spec (default: ./mocks) |
| `-o, --output <FILE>` | File to write (default: stdout) |

### `ferrimock mcp introspect`

Writes a manifest that [`serve: mcp`](/protocols/mcp) and `check mcp --manifest` read.

```bash
ferrimock mcp introspect https://mcp.example.com/mcp -H "Authorization: Bearer $TOKEN" -o ops.mcp.json
```

| | |
|---|---|
| `<URL>` | Address of the MCP endpoint |
| `-o, --output <FILE>` | File to write, `.json` or `.yaml` (default: JSON on stdout) |
| `-H, --header <HEADER>` | Header to send, as `Name: Value` (repeatable) |
| `--protocol-version <VERSION>` | Newest protocol version to ask for (default: `2026-07-28`) |
| `--timeout <TIME>` | Time to wait for an answer (default: `30s`) |

### `ferrimock mcp list`

```bash
ferrimock mcp list mocks/ops-mcp.yaml
```

| | |
|---|---|
| `[PATH]` | Mock file or directory (default: ./mocks) |
| `--endpoint <PATH>` | Only the endpoint at this path |
| `-f, --format <FORMAT>` | How to print the result: `text`, `json` (default: `text`) |

## Tool

### `ferrimock init`

Writes `ferrimockServiceWorker.js`, which [mocking in the browser](/guide/browser) needs.

```bash
ferrimock init public
```

| | |
|---|---|
| `<DIR>` | Directory your site is served from |

### `ferrimock schema`

Prints the JSON Schema of mock files. Editors use the [published one](/guide/writing-mocks#in-your-editor).

### `ferrimock completions`

```bash
ferrimock completions zsh > ~/.zfunc/_ferrimock
```

| | |
|---|---|
| `<SHELL>` | Shell to write it for: `bash`, `elvish`, `fish`, `powershell`, `zsh` |

### `ferrimock man`

Prints the manual page: `ferrimock man > ferrimock.1`.

### `ferrimock update`

| | |
|---|---|
| `--check` | Only say whether there is a newer one |
