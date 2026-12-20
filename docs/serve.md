# Serving and acceleration

`rustroute serve` keeps one graph in memory and answers the same schema 1 route, matrix and trip requests as the CLI over HTTP. It runs on axum and tokio, and describes itself as an OpenAPI 3.1 document. Routes use A* by default. Both are measured on Romania below.

```sh
export RUSTROUTE_API_KEY=$(openssl rand -hex 24)   # optional: enables publishing live feeds over HTTP
target/release/rustroute serve data/out/romania.rr --listen 127.0.0.1:8091 \
  --live data/out/romania.live
curl -s localhost:8091/route -d '{"schema":1,"mode":"car","locations":[[26.0963,44.4378],[26.1180,44.4268]]}'
```

`mise run serve:romania` (or `serve:monaco`) builds the graph if it is missing and starts the server on `:8091` with a live store in `data/out/<name>.live`; set `RUSTROUTE_API_KEY` first to enable live writes. `mise run viewer` then starts the viewer, which answers everything from it.

On start the server prints `{"listening": "<address>"}` on stdout (`--listen 127.0.0.1:0` picks a free port), then logs with `tracing`.

## API documentation

`GET /openapi.json` returns the OpenAPI document, generated from the code with utoipa: every endpoint, its request and response schemas, status codes and the API key scheme. `rustroute openapi` prints the same document without starting a server. The viewer renders it with Scalar at <http://127.0.0.1:8090/docs>, where "Test" sends requests to the servers in `RUSTROUTE_SERVE` (or to `http://127.0.0.1:8091`). The JSON Schemas in `schemas/` remain the reference contracts for the request files.

## Endpoints

| Request | Answer |
|---|---|
| `GET /health` | `status` (`ok` or `draining`), the graph's name (its file name without `.rr`), digest and format, the live report, requests in flight |
| `POST /route` | The body and response of `rustroute route --request`, including `steps`, `lanes` and `explain`, in any mode: `car`, `bike` or `walk` |
| `POST /matrix` | The body and response of `rustroute matrix --request`, in any mode |
| `POST /trip` | The body and response of `rustroute trip --request`: drive or ride to a transfer point, then continue in a second mode, e.g. `["car", "walk"]` or `["bike", "walk"]` |
| `GET /live` | The live store's revisions and the snapshot in use |
| `GET /live/features` | The arcs the snapshot closes or slows, as a GeoJSON `FeatureCollection` (the output of `rustroute live show`) |
| `POST /live/feeds` | Publish a live feed (schema 1, as for `rustroute live publish`); needs the API key |
| `POST /live/rollback` | Make an earlier revision current: `{"revision": 3}`; needs the API key |
| `GET /openapi.json` | The OpenAPI document |
| `OPTIONS *` | 204, for CORS preflight. Every response allows any origin |

Errors use the schema 1 error body. Status codes:

| Status | When |
|---|---|
| 400 `invalid_request` | Malformed JSON, unknown fields, a bad profile, context or feed |
| 401 `unauthorized` | A live write without `Authorization: Bearer <key>`, or with the wrong key |
| 403 `forbidden` | A live write when the server has no `RUSTROUTE_API_KEY` |
| 404 `not_found` | Unknown path |
| 408 `invalid_request` | The body did not arrive within `--read-timeout-ms` (5 s) |
| 409 `rebuild_required` | The request needs a newer graph format |
| 409 `live_disabled` | A live endpoint when the server was started without `--live` |
| 413 `invalid_request` | The body exceeds `--max-body` (1 MiB) |
| 422 | A routing failure such as `no_path` or `no_origin_snap` |
| 503 `overloaded` | Too many requests in flight. Comes back at once, with `Retry-After: 1` |
| 504 `cancelled` | The search passed its deadline or the server is stopping |

## Live updates over HTTP

Set `RUSTROUTE_API_KEY` in the server's environment to enable `POST /live/feeds` and `POST /live/rollback`; without it they answer 403. Clients send the key as `Authorization: Bearer <key>`. The comparison takes the same time wherever the keys differ. Use a long random key and TLS in front of the server when it is reachable from other machines.

```sh
curl -s localhost:8091/live/feeds -H "Authorization: Bearer $RUSTROUTE_API_KEY" \
  --data-binary @examples/live/bucharest.json
```

A published feed is merged into the current revision exactly as `rustroute live publish` does it, written to the store, and compiled before the call returns, so the next request already uses it. The server needs `--live DIR`; the directory may start empty. Publishing with the CLI into the same store still works: the background refresh picks those revisions up.

## Limits and shutdown

- Every request except CORS preflights and `/openapi.json` takes one of `--workers` + `--queue` slots (by default the available parallelism plus 32) from the moment its headers arrive until it is answered. When none is free the server answers 503 at once rather than letting latency grow.
- At most `--workers` searches run at once, on tokio's blocking pool; the other admitted requests wait for one to finish.
- Every route and matrix search runs under `--timeout-ms` (10 s), counted from when the request arrived. A request may ask for less with `?timeout_ms=`. The search checks its deadline at the first settled state and then every 4,096, so a cancelled search stops within a few milliseconds. Trip searches do not check the deadline yet.
- A client has `--read-timeout-ms` (5 s) to send its body. Connections are kept alive between requests.
- SIGTERM or SIGINT stops accepting and closes the listener. In-flight requests finish, and the process exits 0. After `--grace-s` (30 s), or on a second signal, running searches are cancelled with 504; a second later the server stops waiting for connections still open.

## Live data

With `--live DIR` the server compiles the store's current revision for the present instant every `--live-refresh-ms` (5 s), and right after a feed is published or rolled back over HTTP. Each request pins one snapshot for its whole lifetime, so concurrent requests never mix revisions, and a new revision or an observation that starts or expires reaches requests that arrive after the next refresh. A failed refresh keeps the last snapshot and logs a warning. Publish revisions with `rustroute live publish` or `POST /live/feeds`.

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

The viewer never runs the CLI: routes, the live layer and the API document all come from `rustroute serve`. It also ships as a Docker image, `quay.io/frozenbug/rustroute-viewer`, configured with environment variables when it starts (see the README). It asks `http://127.0.0.1:8091` by default; `RUSTROUTE_SERVE=URL,URL,... mise run viewer` uses other servers, one graph each, named by their `/health` (write `NAME=URL` to rename one). Routes always use the server's live snapshot; the viewer's live toggle only draws it. Departure times need a server started with `--typical`. A live Bucharest route with steps and lanes takes about 0.1 s.
