# HTTP Control API

Read what a running server did, and change it from a test in any language.

## `ferrimock serve`

| Request | Answer |
|---|---|
| `GET /__mock/calls` | How often each mock answered. `DELETE` starts over |
| `GET /__mock/coverage` | Which mocks were used and which never, with their files |
| `GET /__mock/unmatched` | Requests no mock answered, most frequent first. `DELETE` forgets them |
| `GET /__mock/suggestions` | Which mocks to widen so that those requests match |
| `GET /__mock/world` | Entities behind `serve:` mocks. `DELETE` drops every write |
| `GET`, `POST` `/__mock/world/{entity}` | List or create. See [Serve & World](/concepts/serve-and-world) |
| `GET`, `PATCH`, `DELETE` `/__mock/world/{entity}/{key}` | Read, change or remove one |
| `POST /__mock/render` | Render a template. Only with `--render-endpoint` |
| `GET /__mock/list` | All mocks. Only with `--render-endpoint` |

```bash
curl http://127.0.0.1:3006/__mock/unmatched
```

```json
{
  "requests": [
    {
      "method": "GET",
      "path": "/api/userz/1",
      "count": 1,
      "firstSeen": "2026-12-22T19:08:11.245508Z",
      "lastSeen": "2026-12-22T19:08:11.245508Z"
    }
  ],
  "total": 1,
  "dropped": 0
}
```

The query is part of a request, since a changed query is a common reason for a miss. After 1000 different requests, more are counted in `dropped` and not listed.

### What suggestions cover

A mock recorded from `/api/users/123` does not answer `/api/users/456`. The suggestion is to change it to `/api/users/:id`, with the number of requests that would then match. Only changes that are safe on their own are suggested:

- Exactly one thing kept the request from matching.
- That thing is the URL or a query value. A mock for `GET` is never offered for `POST`, and headers and bodies are not recorded, so they are not judged.
- The path has the same shape. `/folders/0/items` needs a mock of its own.

## Embedded in a Rust server

The `api` feature has a router with more, below `/__ferrimock`:

```rust
use ferrimock::api::{MockApiState, create_mock_router_with_prefix};

fn control(state: MockApiState) -> axum::Router {
    create_mock_router_with_prefix("/__ferrimock").with_state(state)
}
```

| Path | Methods | |
|---|---|---|
| `/status` | `GET` | What is loaded |
| `/enable`, `/disable` | `POST` | Turn mocking on or off |
| `/reload` | `POST` | Read the files again |
| `/mocks` | `GET`, `POST`, `DELETE` | List, create, delete by `?scope=` or `?filter=` |
| `/mocks/{id}` | `GET`, `PUT`, `PATCH`, `DELETE` | One mock |
| `/bulk` | `POST` | Several changes, all or none |
| `/inspect` | `POST` | Why a request would match or not |
| `/calls`, `/coverage`, `/unmatched`, `/suggestions` | `GET` | As above |
| `/calls/{id}?times=2` | `GET` | `409` unless it answered that often. Also `at_least`, `at_most`, `never=true` |
| `/recording/start`, `/recording/stop` | `POST` | Record traffic |
| `/store`, `/store/{key}` | `GET`, `POST`, `DELETE` | Values of `store_*` functions |
| `/world`, `/machines`, `/chaos` | | See [Serve & World](/concepts/serve-and-world), [State Machines](/concepts/state-machines) and [Chaos](/concepts/chaos-and-times) |

## `ferrimock fake serve`

| Request | Answer |
|---|---|
| `GET /fake/{generator}?count=2` | Values of a [generator](/concepts/generators) as JSON |
| `GET /fake/image/{kind}?width=400&height=300` | An image |
| `GET /fake/pdf?pages=5` | A PDF |
| `POST /render` | A rendered template: `{"template": "...", "context": {"query": {"q": "x"}}}` |
