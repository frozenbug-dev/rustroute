# Serving and acceleration

`rustroute serve` keeps one graph in memory and answers the same schema 1 route and matrix requests as the CLI over HTTP. Routes use A* by default. Both are measured on Romania below.

```sh
target/release/rustroute serve data/out/romania.rr --listen 127.0.0.1:8091 \
  --live data/out/romania.live
curl -s localhost:8091/route -d '{"schema":1,"mode":"car","locations":[[26.0963,44.4378],[26.1180,44.4268]]}'
```

On start the server prints `{"listening": "<address>"}` on stdout (`--listen 127.0.0.1:0` picks a free port), then logs with `tracing`.

## Endpoints

| Request | Answer |
|---|---|
| `GET /health` | `status` (`ok` or `draining`), graph digest and format, the live report, requests in flight |
| `POST /route` | The body and response of `rustroute route --request`, including `steps`, `lanes` and `explain` |
| `POST /matrix` | The body and response of `rustroute matrix --request` |
| `OPTIONS *` | 204, for CORS preflight. Every response allows any origin |

Errors use the schema 1 error body. Status codes:

| Status | When |
|---|---|
| 400 `invalid_request` | Malformed JSON, unknown fields, a bad profile or context |
| 404 | Unknown path |
| 409 `rebuild_required` | The request needs a newer graph format |
| 413 | The body exceeds `--max-body` (1 MiB) |
| 422 | A routing failure such as `no_path` or `no_origin_snap` |
| 503 `overloaded` | The queue is full. Comes back at once, with `Retry-After: 1` |
| 504 `cancelled` | The search passed its deadline or the server is stopping |

## Limits and shutdown

- A fixed pool of `--workers` threads (default: available parallelism) takes connections from a queue of `--queue` (32). When the queue is full the acceptor answers 503 itself rather than letting latency grow.
- Every search runs under `--timeout-ms` (10 s). A request may ask for less with `?timeout_ms=`. The search checks its deadline at the first settled state and then every 4,096, so a cancelled search stops within a few milliseconds.
- A client has `--read-timeout-ms` (5 s) to send its request.
- SIGTERM or SIGINT stops accepting and closes the listener. In-flight requests finish, and the process exits 0. After `--grace-s` (30 s), or on a second signal, running searches are cancelled with 504.

## Live data

With `--live DIR` the server compiles the store's current revision for the present instant every `--live-refresh-ms` (5 s). Each request pins one snapshot for its whole lifetime, so concurrent requests never mix revisions, and a new revision or an observation that starts or expires reaches requests that arrive after the next refresh. A failed refresh keeps the last snapshot and logs a warning. Publish revisions with `rustroute live publish` as usual. The server only reads the store.

Requests in the server cannot choose a revision or an instant. Use the CLI's `--live-revision` and `--live-at` for replays.

## Prebuilt policies

A policy compiles the profile's rules over every road class, and on Romania this takes tens of milliseconds. The server builds the three built-in policies (car, bike, walk with the default context) once per live snapshot and shares them. Requests without a `profile` and without a `context` use them. Other requests build their own policy, as the CLI does. The spatial index is built at start.

| Romania, warm, one client | Time |
|---|---|
| Bucharest car route, built-in policy | 5–12 ms |
| Same route, rebuilding the policy for each request (before this cache) | 50–65 ms, 100 ms with live data |
| Bucharest to Cluj car route | 0.73–0.76 s |
| `?timeout_ms=50` on that route | 504 after 58 ms |
| Resident memory with live data | 710 MB |

## A*

Routes search towards the destination with an admissible potential: the straight-line distance (shrunk by 2 % for coordinate rounding) divided by the fastest speed any arc of the policy allows, times the profile's largest speed factor, and weighted by its smallest weight factor. Delays, penalties and live data only add cost, so the estimate never overstates the remaining weight, and A* returns exactly the Dijkstra cost. Matrices stay on Dijkstra because one search serves many targets. `--search dijkstra` on `rustroute route` switches A* off.

[`bench/astar_check.py`](../bench/astar_check.py) compares both on random pairs. On Romania (local Bucharest and Cluj pairs in all modes, plus long car trips between cities) every cost was identical. A* settled a median of 41–46 % of Dijkstra's states, and 61–76 % in the worst case. Long car trips gain least, because the fastest motorway speed bounds the potential. `mise run smoke:monaco` runs the check on Monaco.

Contraction hierarchies or landmarks (ALT) would cut long queries further. They stay open because live data, profiles and turn histories change the metric per request.

## The viewer

`RUSTROUTE_SERVE=romania=http://127.0.0.1:8091 mise run viewer` sends that graph's routes to a running server instead of starting the CLI for each one. It falls back to the CLI when the server's live setting differs from the viewer's toggle or when a fixed instant is asked for. A live Bucharest route with steps and lanes takes about 0.1 s that way instead of 1.4 s.
