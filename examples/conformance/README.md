# Conformance examples

Real servers, checked against the state machine their mocks follow. The guide is
[Checking an Implementation](https://salamaashoush.github.io/ferrimock/verify/conformance).

| File | What it is |
|---|---|
| `orders.yaml` | An order's lifecycle, its invariants, its mocks, and how to reach it on a real API |
| `server.py` | That API on Python's standard library and SQLite |
| `server.go` | The same API in Go, in memory |
| `orders.openapi.yaml` | Its OpenAPI document, enough to learn the machine from |
| `trial.yaml`, `server.mjs` | A subscription with timers, in Node, with a clock tests can move |
| `gitea-issue.yaml` | Bindings to learn how issues behave in [Gitea](https://about.gitea.com) |

## Try it

```bash
ferrimock check orders.yaml  # the design holds: 27 proofs

python3 server.py 8080 &
ferrimock check conform http://127.0.0.1:8080 orders.yaml
```

Then plant a mistake and run it again:

```bash
BUG=race python3 server.py 8081 &
ferrimock check conform http://127.0.0.1:8081 orders.yaml
```

| `BUG` | Found as |
|---|---|
| `ship-unpaid` | `V100`, breaks `pay-before-ship` |
| `refund-twice` | `V100` |
| `lost-cancel` | `V100`: the cancel is accepted and nothing happens |
| `second-cancel` | `V100`: a paid order gives in to the second cancel, state nobody can read |
| `over-refund` | `V102`, breaks the rule `refund-within-payment` |
| `total-changes` | `V102`, breaks the rule `total-never-changes` |
| `crash` | `V103` |
| `race` | `V101`: two payments at once are both accepted |

`server.go` takes `race` and `ship-unpaid`. `server.mjs` takes `late-expiry`, `early-expiry`, `zombie` and `no-dunning`, and goes with `trial.yaml`.

## The mock conforms too

```bash
ferrimock serve orders.yaml --port 8082 &
ferrimock check conform http://127.0.0.1:8082 orders.yaml
```

## Learn a machine instead of writing it

```bash
ferrimock check learn http://127.0.0.1:8080 --machine order --openapi orders.openapi.yaml
```

For Gitea, create a user `tester` with a repository `demo` on a local instance:

```bash
ferrimock check learn http://127.0.0.1:3000 gitea-issue.yaml \
  --auth "token $GITEA_TOKEN" --workers 1
```

It finds four states where the API shows two: an issue is open or closed, and its
stopwatch is running or not.
