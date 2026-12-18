# Proxy, VCR, HAR & Semantic Diff

`ferrimock` bridges live traffic and deterministic mocks through a streaming reverse & forward MITM proxy, VCR cassette modes, multi-origin HAR loading, a linear `O(N)` consolidator, and semantic API diffing.

## Reverse & Forward Selective MITM Proxy

Run `ferrimock proxy` in front of a local dev server, staging API, or as a system `HTTP_PROXY` / `HTTPS_PROXY`:

```bash
# Reverse proxy in front of Vite + backend API (longest prefix wins; mocks answered first)
ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 --mocks ./mocks --watch

# Forward HTTP/HTTPS proxy with selective CONNECT MITM (only decrypts hosts matching loaded mocks!)
ferrimock proxy --forward --mitm selective --ca-dir ~/.ferrimock-ca --mocks ./mocks --port 3010

# Print the generated Root CA PEM certificate to trust in curl / NODE_EXTRA_CA_CERTS / browsers
ferrimock proxy --ca-dir ~/.ferrimock-ca --ca-cert > ferrimock-ca.pem
```

### Key Properties
- **Zero-buffering streaming:** Forwarding never buffers full request/response bodies unless a mock matches on request bodies or applies a `patch:`. Large uploads, bundles, SSE streams, and WebSockets pass frame-by-frame.
- **Selective `CONNECT` MITM (`--mitm selective | all | off`):** In `selective` mode (default), `ferrimock` consults `MockRegistry::should_intercept_host` and only performs TLS termination for hosts that loaded mocks can match — everything else is blind-tunneled untouched. Use `--bypass-host <HOST>` to pin hosts to blind-tunnel always.
- **Live SSE Recording (`SseTeeBody`):** When recording `text/event-stream` upstream responses, `SseTeeBody` tees SSE frames incrementally as they flow downstream without blocking the client, preserving event boundaries, `id:`, `event:`, and inter-event timings.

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

## Loading HAR Files (`.har`, `.har.zip`, `.har.gz`)

`ferrimock` loads HAR 1.2/1.3 files directly (including compressed `.har.zip` and `.har.gz` archives), automatically extracting GraphQL operation names + scalar variables, sequencing repeated requests in recorded order, and sanitizing noisy browser recordings.

Configure conversion via `HarLoadOptions` (Rust/JS) or `ferrimock mock convert` flags:

| Option (`HarLoadOptions`) | Default | Purpose |
|---|---|---|
| `url_matching` (`UrlMatchingMode`) | `PathOnly` (via `normalize_urls: true`) | `PathOnly` (relative path), `HostScoped` (normalized `match.host` + path), or `FullOrigin` (exact `scheme://host[:port]` + path) |
| `exclude_static_assets` | `true` | Skips `.js`, `.css`, `.png`, `.woff2`, `.svg`, etc. |
| `strip_sensitive_headers` | `true` | Removes `Authorization`, `Cookie`, `Set-Cookie` |
| `strip_infrastructure_headers` | `true` | Removes `date`, `server`, `x-envoy-*`, `x-amz-*`, `x-forwarded-*`, `alt-svc` |
| `strip_sensitive_query_params` | `true` | Strips `access_token`, `token`, `api_key`, `secret`, `password`, `session_id` |
| `sequence_repeated_requests` | `true` | Emits chained `once: true` mocks so repeated calls replay differing responses in recorded order |
| `body_output_dir` / `body_size_threshold` | `None` / `100 KB` | Extracts large or binary payloads to sidecar files |
| `domain_filter` / `extra_infrastructure_headers` | `None` | Custom embedder filters |

## Linear `O(N)` Consolidation & `ConsolidationProfile`

Large HAR recordings often contain hundreds of repetitive requests to `/api/users/1`, `/api/users/2`, `/api/users/3`. `ferrimock mock consolidate` collapses them into concise parameterized mocks with Tera templates and semantic fake generators in **linear `O(N)` time**:

| Input Size | Measured Consolidation Time | Throughput |
|---:|---:|---:|
| 500 HAR entries | **1.59 ms** | ~314k entries/s |
| 2,000 HAR entries | **4.08 ms** | ~490k entries/s |
| 5,000 HAR entries | **10.76 ms** | **465k entries/s** |

```bash
# Consolidate and verify behavioural fidelity against the original recording
ferrimock mock consolidate recordings/session.har mocks/api.yaml \
  --format yaml \
  --verify recordings/session.har \
  --fail-under 0.95
```

When embedding in Rust, pass a custom `ConsolidationProfile` (implementing `normalize_segment`, `pagination_dialect`, `is_download_url`, etc.) to teach the consolidator domain-specific conventions (for example, protecting `/2.1/` API version segments from being generalized into `:id` placeholders).

## Semantic API & HAR Diff (`ferrimock diff`)

Compare two HAR recordings, mock collections, or directories for breaking changes (removed endpoints, breaking status changes, removed/narrowed JSON fields, type regressions, header diffs, and latency regressions) while optionally ignoring volatile UUID/timestamp/JWT churn:

```bash
ferrimock diff baseline.har candidate.har \
  --ignore-volatile \
  --ignore-header x-request-id \
  --latency-threshold 50.0 \
  --fail-on-breaking
```

Add `--json` for structured machine-readable CI output.
