# Serving and acceleration

`reroute serve` opens one graph and answers the same schema 1 route, matrix and trip requests as the CLI over HTTP. It runs on axum and tokio, and describes itself as an OpenAPI 3.1 document. Long routes and matrices leap over whole pieces of the map; see [acceleration](#acceleration).

```sh
export RUSTROUTE_API_KEY=$(openssl rand -hex 24)   # optional: enables publishing live feeds over HTTP
target/release/reroute serve data/out/romania.rr --listen 127.0.0.1:8091 \
  --live data/out/romania.live
curl -s localhost:8091/route -d '{"schema":1,"mode":"car","locations":[[26.0963,44.4378],[26.1180,44.4268]]}'
```

`mise run serve:romania` (or `serve:monaco`) builds the graph if it is missing and starts the server on `:8091` with a live store in `data/out/<name>.live`; set `RUSTROUTE_API_KEY` first to enable live writes. `mise run viewer` then starts the viewer, which answers everything from it.

On start the server prints `{"listening": "<address>"}` on stdout (`--listen 127.0.0.1:0` picks a free port), then logs with `tracing`.

## Replace a graph

The server opens a single `.rr` file at startup. When OSM data or import rules change, build the new graph from a complete PBF. You can keep serving the previous graph while the build runs. Allow disk space for both files and the builder's [temporary data](scale.md).

```sh
target/release/reroute build data/in/romania.osm.pbf -o data/out/romania.rr
target/release/reroute validate data/out/romania.rr
```

Check the import diagnostics and validation result. Restart `reroute serve` to open the replacement and compare the `source_sha256` returned by `GET /health` with that from `validate`. The server keeps using the original mapping until it exits. For temporary closures and traffic changes, [publish a live feed](#live-updates-over-http) without rebuilding.

## API documentation

`GET /openapi.json` returns the OpenAPI document, generated from the code with utoipa: every endpoint, its request and response schemas, status codes and the API key scheme. `reroute openapi` prints the same document without starting a server. The viewer renders it with Scalar at <http://127.0.0.1:8090/docs>. Interactive requests use `RUSTROUTE_PUBLIC_API` when configured and otherwise default to the corresponding `RUSTROUTE_SERVE` URL. The JSON Schemas in `schemas/` remain the reference contracts for the request files.

## Endpoints

| Request | Answer |
|---|---|
| `GET /health` | `status` (`ok` or `draining`), the graph's name (its file name without `.rr`), digest and format, the live report, requests in flight |
| `POST /route` | The body and response of `reroute route --request`, including the optional [origin heading](content/routing.md#rerouting-while-moving), `steps`, `lanes` and `explain` for `car`, `bike` or `walk` |
| `POST /matrix` | The body and response of `reroute matrix --request`, in any mode |
| `POST /trip` | The body and response of `reroute trip --request`: drive or ride to a transfer point, then continue in a second mode, e.g. `["car", "walk"]` or `["bike", "walk"]` |
| `GET /live` | The live store's revisions and the snapshot in use |
| `GET /live/features` | The arcs the snapshot closes or slows, as a GeoJSON `FeatureCollection` (the output of `reroute live show`) |
| `POST /live/feeds` | Publish a live feed (schema 1, as for `reroute live publish`); needs the API key |
| `POST /live/rollback` | Make an earlier revision current: `{"revision": 3}`; needs the API key |
| `GET /openapi.json` | The OpenAPI document |
| `OPTIONS *` | 204, for CORS preflight. Every response allows any origin |

Errors use the schema 1 error body. Status codes:

| Status | When |
|---|---|
| 400 `invalid_request` | Malformed JSON, unknown fields, `heading_deg` outside [0, 360), a bad profile, context or feed |
| 401 `unauthorized` | A live write without `Authorization: Bearer <key>`, or with the wrong key |
| 403 `forbidden` | A live write when the server has no `RUSTROUTE_API_KEY` |
| 404 `not_found` | Unknown path |
| 408 `invalid_request` | The body did not arrive within `--read-timeout-ms` (5 s) |
| 409 `rebuild_required` | The request needs a newer graph format |
| 409 `live_disabled` | A live endpoint when the server was started without `--live` |
| 413 `invalid_request` | The body exceeds `--max-body` (1 MiB) |
| 422 | A routing failure such as `no_path` or `no_origin_snap` |
| 503 `overloaded` | Too many requests in flight. Comes back at once, with `Retry-After: 1` |
| 503 `search_too_large` | The searches running at this moment look at more roads than `--search-memory-mib` allows |
| 504 `cancelled` | The search passed its deadline or the server is stopping |

## Live updates over HTTP

Set `RUSTROUTE_API_KEY` in the server's environment to enable `POST /live/feeds` and `POST /live/rollback`; without it they answer 403. Clients send the key as `Authorization: Bearer <key>`. The comparison takes the same time wherever the keys differ. Use a long random key and TLS in front of the server when it is reachable from other machines.

```sh
curl -s localhost:8091/live/feeds -H "Authorization: Bearer $RUSTROUTE_API_KEY" \
  --data-binary @examples/live/bucharest.json
```

A published feed is merged into the current revision exactly as `reroute live publish` does it, written to the store, and compiled before the call returns, so the next request already uses it. The server needs `--live DIR`; the directory may start empty. Publishing with the CLI into the same store still works: the background refresh picks those revisions up.

## Limits and shutdown

- Every request except CORS preflights and `/openapi.json` takes one of `--workers` + `--queue` slots (by default the available parallelism plus 32) from the moment its headers arrive until it is answered. When none is free the server answers 503 at once rather than letting latency grow.
- At most `--workers` searches run at once on Tokio's blocking pool. A `/route` worker also encodes the response directly into JSON before releasing its slot. Other admitted requests wait for a free worker.
- Every route and matrix search runs under `--timeout-ms` (10 s), counted from when the request arrived. A request may ask for less with `?timeout_ms=`. The search checks its deadline at the first settled state and then every 4,096, so a cancelled search stops within a few milliseconds. Trip searches do not check the deadline yet.
- All running searches together may use `--search-memory-mib` (8,192 MiB) for the roads they have looked at. A search that needs more stops with 503 `search_too_large`, instead of taking the server down. Only requests with their own `profile`, `context` or `depart_at` come near the limit: they follow every road, and a stop that cannot be reached then makes them look at a whole continent.
- A client has `--read-timeout-ms` (5 s) to send its body. Connections are kept alive between requests.
- SIGTERM or SIGINT stops accepting and closes the listener. In-flight requests finish, and the process exits 0. After `--grace-s` (30 s), or on a second signal, running searches are cancelled with 504; a second later the server stops waiting for connections still open.

## Live data

With `--live DIR` the server compiles the store's current revision for the present instant every `--live-refresh-ms` (5 s), and right after a feed is published or rolled back over HTTP. Each request pins one snapshot for its whole lifetime, so concurrent requests never mix revisions, and a new revision or an observation that starts or expires reaches requests that arrive after the next refresh. A failed refresh keeps the last snapshot and logs a warning. Publish revisions with `reroute live publish` or `POST /live/feeds`.

Requests in the server cannot choose a revision or an instant. Use the CLI's `--live-revision` and `--live-at` for replays.

## Prebuilt policies

A policy compiles the profile's rules over every road class, and on Romania this takes tens of milliseconds. The server builds the three built-in policies (car, bike, walk with the default context) once per live snapshot and shares them. Requests without a `profile` and without a `context` use them. Other requests build their own policy, as the CLI does. 

| Romania, warm, one client | Time |
|---|---|
| Car route, 2–5 km | 1.1 ms |
| Car route, 80–150 km | 5.1 ms |
| Car route, 500–800 km | 9.5 ms |
| Car matrix, 10×10 / 30×30 / 100×100 stops in one city | 3 / 9 / 42 ms |
| Server ready | 0.05 s after start |

## Acceleration

### Route responses

When a request asks for both `steps` and `lanes`, car lane selection reuses the turn instructions for each leg, including fork directions and roundabout exits. Asking for lanes alone gives the same lane choices. The CLI and server serialize the route directly, so JSON object keys can appear in a different order than in older releases.

To measure requests like the viewer's, run `python3 bench/routing.py data/out/romania.rr --guidance --long 30 --repeat 5 --load 0`. Use the same options with `-o before.json` and then `--compare before.json`. The comparison times only requests that succeeded in both runs.

### Leaping over cells

`reroute build` cuts the road network into nested cells with few roads between them, of at most 512, 8,192, 131,072 and 2,097,152 junctions. For every road into a cell and every road out of it, the graph file holds the exact weight, duration and distance of the best way between the two, for each mode's built-in rules, turn restrictions and turn times included. A search that enters a cell without a destination or via point in it goes straight to the roads that leave it. The winning route's leaps are then expanded into the roads they stand for.

The answer costs exactly what a search along every road finds. That holds for routes, via points and matrices, and a stop that cannot be reached no longer makes the search visit every road. When two routes cost exactly the same, either may be returned.

| Request | Leaps |
|---|---|
| No `profile`, no `context`, no `depart_at` | Yes |
| With live data | Yes, except over the cells it changes |
| With a `profile`, a `context` or `depart_at` | No: these change what roads cost, so the search follows every road |
| `--search dijkstra` on `reroute route` | No, to check the results |

A graph built by a version with other built-in rules still works, but takes longer to open and does not leap until it is rebuilt; the log says so.

### A*

Routes search towards the destination with an admissible potential: the straight-line distance (shrunk by 2 % for coordinate rounding) divided by the fastest speed any arc of the policy allows, times the profile's largest speed factor, and weighted by its smallest weight factor. Delays, penalties and live data only add cost, so the estimate never overstates the remaining weight, and A* returns exactly the Dijkstra cost. Matrices use no estimate because one search serves many targets. `--search dijkstra` on `reroute route` switches both A* and leaping off.

[`bench/astar_check.py`](../bench/astar_check.py) compares a plain Dijkstra search with A* and leaping on random pairs. On Romania (local Bucharest and Cluj pairs in all modes, plus long car trips between cities) every cost was identical, with a median of 1.7 % of the states settled. `mise run smoke:monaco` runs the check on Monaco.

## The viewer

The viewer never runs the CLI: routes, the live layer and the API document all come from `reroute serve`. It also ships as a Docker image, `quay.io/frozenbug/reroute-viewer`, configured with environment variables when it starts (see the README). It asks `http://127.0.0.1:8091` by default; `RUSTROUTE_SERVE=URL,URL,... mise run viewer` uses other servers, one graph each, named by their `/health` (write `NAME=URL` to rename one). Routes always use the server's live snapshot; the viewer's live toggle only draws it. Departure times need a server started with `--typical`. A live Bucharest route with steps and lanes takes about 0.1 s.
