# Proxy, VCR, HAR & Semantic Diff

`ferrimock` bridges live traffic and deterministic mocks through a streaming reverse & forward MITM proxy, VCR cassette modes, multi-origin HAR/HAR.zip loading, a linear `O(N)` consolidator with declarative profiles, high-fidelity HAR export, and semantic API diffing.

## Reverse & Forward Selective MITM Proxy

Run `ferrimock proxy` in front of a local dev server, staging API, or as a system `HTTP_PROXY` / `HTTPS_PROXY`:

```bash
# Reverse proxy in front of Vite + backend API (longest prefix wins; mocks answered first)
ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 -m ./mocks --watch

# Forward HTTP/HTTPS proxy with selective CONNECT MITM (only decrypts hosts matching loaded mocks!)
ferrimock proxy --forward --mitm selective --ca-dir ~/.ferrimock-ca -m ./mocks --port 3010

# Print the generated Root CA PEM certificate to trust in curl / NODE_EXTRA_CA_CERTS / browsers
ferrimock proxy --ca-dir ~/.ferrimock-ca --print-ca > ferrimock-ca.pem
```

### Key Properties

- **Zero-buffering streaming:** Forwarding never buffers full request/response bodies unless a mock matches on request bodies or applies a `patch:`. Large uploads, bundles, SSE streams, and WebSockets pass frame-by-frame.
- **Selective `CONNECT` MITM (`--mitm selective | all | off`):** In `selective` mode (default), `ferrimock` consults `MockRegistry::should_intercept_host` and only performs TLS termination for hosts that loaded mocks can match — everything else is blind-tunneled untouched. Use `--bypass <HOST>` (repeatable) to pin hosts to blind-tunnel always.
- **Live SSE Recording (`SseTeeBody`):** When recording `text/event-stream` upstream responses, `SseTeeBody` tees SSE frames incrementally as they flow downstream without blocking the client, preserving event boundaries, `id:`, `event:`, and inter-event timings.

### What a recording keeps

`--record DIR` writes a session as it goes. If the process is killed, a `.journal` file has what was recorded until then, and `learn`, `world fit` and `consolidate --verify` read it like any recording.

- Every status is recorded, and requests that were repeated answer in the order they did. Bodies that are not text are kept as base64 or in a file of their own, byte for byte.
- Passwords, tokens, cookies and `Authorization` are written as `[REDACTED]`. `--record-secrets` keeps them.
- With more than one server, a mock is for the host it was recorded from.

To get a backend that remembers what a client does, and not only its answers, [learn the API](/concepts/learn) with `--learn DIR`.

## VCR Cassette Modes (`--vcr` & `--cassette`)

| Mode (`--vcr`) | On Mock Hit | On Mock Miss |
|---|---|---|
| `passthrough` (default) | Serves local mock | Forwards to real upstream |
| `replay-strict` | Serves local mock | Returns a diagnostic error (`X-Ferrimock-Vcr` header); **never dials upstream** |
| `record-new` | Serves local mock | Forwards to upstream, records the exchange to `--cassette`, and hot-inserts it into the live registry |
| `record-all` | Forwards to upstream and re-records | Forwards to upstream and records to `--cassette` |

```bash
# Record a clean cassette once against staging
ferrimock proxy --forward --mitm all --vcr record-new --cassette ./cassettes/checkout.yaml

# Replay hermetically in CI (zero network egress)
ferrimock proxy --forward --mitm all --vcr replay-strict --cassette ./cassettes/checkout.yaml
```

## Loading HAR Archives (`.har`, `.har.gz`, Playwright `.har.zip`)

`ferrimock` natively loads plain `.har` (1.2/1.3), gzip-compressed `.har.gz`, and PKZIP `.har.zip` archives (including **Playwright `recordHar` `.har.zip` archives with `_file` sidecar bodies**) using a pure-Rust bounded reader:

- **Playwright `_file` sidecar resolution:** Automatically resolves `_file` references in both `response.content` and `request.postData` from sibling ZIP entries (Stored & Deflate, ZIP64), encoding binary payloads to base64 and keeping UTF-8 payloads inline.
- **Zip-bomb protection:** Decompression is strictly bounded (128 MiB max per entry, 256 MiB max cumulative per `.har.zip`).
- **Canonical SHA-256 GraphQL object/list variable matching:** Extracts `operationName` plus **all** GraphQL variables (scalars, nested objects, arrays, and nulls) with recursively sorted object keys and canonical SHA-256 hashing so distinct filter objects stay separate while key-order differences still match.
- **Automatic JSON request-body discrimination:** When multiple `POST` recordings share the same URL with different request bodies (e.g. `POST /v2/search`), `ferrimock` automatically pins the shallowest discriminating JSON field (`$.query`) instead of collapsing them into fragile call-order sequences. Truly identical repeated calls with changing answers are sequenced with `once: true`.

### Full `HarLoadOptions` Reference

Pass options via `HarLoadOptions` in Rust (`snake_case`), JS/TS (`camelCase` in `server.loadMocks` / `server.loadMockFile`), or CLI flags on `ferrimock import`:

| JS/TS Option (Aliases) | Rust Field | Default | Purpose |
|---|---|---|---|
| `preserveLatency` | `preserve_latency` | `true` | Keep recorded response time as `delay:` (`false` / `--no-delays` for fast test suites) |
| `skipStaticAssets` (`excludeStaticAssets`) | `exclude_static_assets` | `true` | Skip `.js`, `.css`, `.png`, `.woff2`, `.svg`, `.pdf`, etc. |
| `urlMatchingMode` (`urlMatching`) | `url_matching` | `PathOnly` (via `normalize_urls: true`) | `PathOnly` (relative path), `HostScoped` (`match.host` + path), or `FullOrigin` (exact `scheme://host[:port]` + path) |
| `normalizeUrls` | `normalize_urls` | `true` | Convert absolute URLs to relative paths when `urlMatchingMode` is unset |
| `domainFilter` (`allowedDomains`) | `domain_filter` | `None` | Restrict loaded entries to matching hostnames (exact host or subdomains) |
| `stripHeaders` | — (JS shorthand) | `true` | Toggle browser, sensitive, and infrastructure header stripping together |
| `stripBrowserHeaders` | `strip_browser_headers` | `true` | Strip browser-added headers (`sec-ch-*`, `sec-fetch-*`, etc.) |
| `stripSensitiveHeaders` | `strip_sensitive_headers` | `true` | Remove `Authorization`, `Cookie`, `Set-Cookie` |
| `stripInfrastructureHeaders` | `strip_infrastructure_headers` | `true` | Remove `date`, `server`, `x-envoy-*`, `x-amz-*`, `x-forwarded-*`, `alt-svc` |
| `extraInfrastructureHeaders` | `extra_infrastructure_headers` | `None` | Custom deployment gateway headers (exact or trailing-`*` prefix) to strip |
| `stripSensitiveQueryParams` | `strip_sensitive_query_params` | `true` | Strip `access_token`, `token`, `api_key`, `apikey`, `secret`, `password`, `session_id` |
| `sequenceDuplicates` (`sequenceRepeatedRequests`) | `sequence_repeated_requests` | `true` | Chain repeated identical requests with differing answers via `once: true` |
| `excludePreflight` | `exclude_preflight` | `true` | Skip `OPTIONS` CORS preflight requests |
| `excludeRedirects` | `exclude_redirects` | `true` | Skip `3xx` redirect responses |
| `bodyOutputDir` / `bodySizeThreshold` | `body_output_dir` / `body_size_threshold` | `None` / `102400` (100 KB) | Extract large or binary response bodies to sidecar files |

```ts
await server.loadMockFile("./recordings/checkout.har.zip", {
  preserveLatency: false,
  skipStaticAssets: true,
  urlMatchingMode: "hostScoped",
  domainFilter: ["api.example.com"],
  stripHeaders: true,
  sequenceDuplicates: true,
});
```

## Linear `O(N)` Consolidation & Declarative `ConsolidationProfile`

Large HAR recordings often contain hundreds of repetitive requests to `/api/users/1`, `/api/users/2`, `/api/users/3`. `ferrimock consolidate` collapses them into concise parameterized mocks with Tera templates and semantic fake generators in **linear `O(N)` time**:

| Input Size | Measured Consolidation Time | Throughput |
|---:|---:|---:|
| 500 HAR entries | **1.59 ms** | ~314k entries/s |
| 2,000 HAR entries | **4.08 ms** | ~490k entries/s |
| 5,000 HAR entries | **10.76 ms** | **465k entries/s** |

What a recording shows is kept:

- A value of the request that the answer repeated, from the path, the query, the headers or the body, is repeated for every request.
- Lists are as long as they were. A paginated list ends where it was seen to end, with the client's own names for page and limit, and no two of its elements have the same `id`.
- A field that was null in some answers is null as often.
- A name, an email and a username of one object are of one person, and a city, state and postal code of one address.
- A URL goes before a pattern that takes it as well: `/users/me` is not a `/users/{id}`.

The result passes `ferrimock check`.

### Declarative JSON / YAML `ConsolidationProfile` (`--profile`)

Teach the consolidator your API's domain conventions (version segments, custom IDs, download hosts, pagination fields, and secret redaction) with a portable YAML or JSON profile file — no compiled Rust plugin required (both `camelCase` and `snake_case` keys are accepted):

```yaml
# consolidate-profile.yaml
name: billing-api
literalSegments:
  - "2.0"                         # protect /2.0/ from collapsing into {id}
  - "v2"
placeholderRules:
  - afterSegment: files           # /files/<seg> -> /files/{file_id}
    placeholderName: file_id
    idPattern: "^[0-9]{5,}$"      # optional regex guard
fieldTypeOverrides:
  doc_ref: uuid                   # field name or dot path -> semantic type
  user.email: email
downloadHosts:
  - files.example.com             # exact host or subdomain match
paginationFields:
  - "next:continuation"           # bare name or role:name (total|offset|limit|next|prev|has_more)
  - "has_more:hasMoreItems"
redactFields:
  - api_secret                    # scrubbed before templates/output are written
  - auth.refresh_token
redactReplacement: "[REDACTED]"   # default: "[REDACTED]"
```

Run consolidation with `--profile` and verify behavioural fidelity against the original recording:

```bash
ferrimock consolidate recordings/session.har -o mocks/api.yaml \
  --profile consolidate-profile.yaml \
  --verify recordings/session.har \
  --fail-under 0.95
```

Pass the same profile object or file path in Node/Bun via `services.consolidate({ input, format: "yaml", profile })`, or implement the `ConsolidationProfile` trait (and stack profiles with `CompositeProfile`) when embedding in Rust.

## High-Fidelity HAR Export (`ferrimock export`)

Export any mock collection or `RecordedInteraction` slice back to standard HAR 1.2:
- Reconstructs full URLs from `HostMatcher` + path + exact `QueryMatcher` parameters (falling back to configurable `base_url`, default `https://example.com`).
- Preserves exact request headers, real `mimeType` detection (from `Content-Type` or byte-level sniffing), base64 encoding for binary payloads, and optional Tera template rendering (`ExportHarOptions { base_url, render_templates, include_disabled }`).

```bash
ferrimock export ./mocks -o snapshot.har
```

## Semantic API & HAR Diff (`ferrimock diff`)

Compare two HAR recordings, mock collections, or directories for breaking changes (removed endpoints, breaking status changes, removed/narrowed JSON fields, type regressions, header diffs, and latency regressions) while ignoring volatile UUID/timestamp/JWT churn:

```bash
ferrimock diff baseline.har candidate.har \
  --ignore-volatile \
  --ignore-header x-request-id \
  --latency-threshold 50.0 \
  --fail-on-breaking
```

Add `-f json` for machine-readable output.
