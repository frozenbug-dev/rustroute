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

## Graph updates

Single-file serving keeps using the file it opened at startup. To let a server follow new graphs, publish to a **dedicated, initially empty directory** and pass the directory to `serve --graph-store`. Keep graph and live stores separate. The store owns numbered graph and journal files, managed `source-<digest>.idx` indexes and all names starting with `.rr-pending-`. Never edit, truncate or replace the numbered files yourself. The example uses a local source label and illustrative sequence numbers.

```sh
store=data/out/romania-store
reroute graph --store "$store" publish data/out/romania.rr --source romania --sequence 100
reroute serve --graph-store "$store" --graph-refresh-ms 1000 --live data/out/romania.live
```

For whole-file swaps, omit both `--source` and `--sequence` and repeat `publish` with a newly built file. A server needs the manifest and the graphs it names. Only the updater needs the base PBF and source journals. Run one writer per store. A writer takes an exclusive lock, verifies the candidate, syncs its files and atomically replaces `CURRENT`. A successful publication can precede activation on a server.

### Apply OSM changes

Start from an ordinary RR build made with this version of rustroute. Keep the original PBF unchanged until the next full publication. Choose the extract provider's matching replication stream and the sequence represented by **that extract**. Use complete replacement objects in OSM change format 0.6. A global diff applied to a regional graph can introduce out-of-region data or incomplete roads. The tool does no geographic clipping. The source label and sequence on a local batch are supplied by the operator.

```sh
store=data/out/romania-store
reroute graph --store "$store" --max-mib 1600 --reserve-mib 512 update 101.osc.gz \
  --source romania --sequence 101 --base data/in/romania.osm.pbf --sort-mib 128
reroute graph --store "$store" status
curl -s localhost:8091/health
```

The updater accepts plain or gzip-compressed XML. It checks the source label, next sequence, original PBF digest and journal identity. Repeating the current sequence with identical input bytes does nothing. Gaps, conflicting duplicates, malformed documents and missing node references on recut roads fail before publication. `--strict` also rejects nonzero import diagnostics, including existing unresolved restrictions. A previously incomplete base can retain its original missing-reference count. Start with complete extracts where possible.

For a shared graph and tile replica, use the [15-minute publisher](reroute-engine.md#publish-every-15-minutes). It checks consecutive minute states and advances both consumers to the last sequence in each batch.

For automatic graph-only catch-up, use the replication root URL itself as the source label at publication. [The catch-up example](../examples/updates/catch_up.py) reads a standard numbered HTTPS or local `file://` mirror, checks state files and downloads one batch at a time. It stops at the observed head or the requested limit. Run it again to resume. The first update builds a [reroute osm index](reroute-engine.md) with groups of 16 node IDs. Later batches reuse it automatically. Both the CLI and the script accept `--index PATH` to use a prebuilt index or `--scan` to skip indexing. The same guide covers sharing replication state between consumers.

```sh
python3 examples/updates/catch_up.py "$store" data/in/romania.osm.pbf "$REPLICATION_URL" --limit 24
```

### Activation and recovery

The server polls every second by default. It opens the revision on the blocking pool, reuses the verified file identity on Linux when available, builds policies for the new graph and recompiles the current live feed by OSM identity. Check the live report for quarantined observations. A request pins one graph and live snapshot before reading its body. The server waits for users of the retired graph to finish before loading another and may skip intermediate publications.

Check `graph_revision`, `desired_graph_revision`, `source_sequence` and `graph_reload_error` on `/health`. Route, matrix, trip and read responses carry `X-Graph-Revision`. Single-file mode uses zero. A failed reload keeps the last snapshot. On restart with a readable manifest and a damaged active graph, the server tries the previous graph. If the manifest itself is lost, restore a consistent backup. Back up the entire store between writes and keep the original PBF.

```sh
reroute graph --store "$store" rollback
reroute graph --store "$store" gc
```

Rollback publishes the previous graph and its source checkpoint under a new publication number. The live feed remains current. Resume with the sequence after the restored checkpoint. Publication retains one rollback generation and removes obsolete files when no server has a shared lock on them. Run `gc` after old requests drain or after a failed update to reclaim remaining files. After a forced stop, the next writer removes abandoned staging files inside the store. Check a separately supplied scratch directory for leftover temporary files. For an interrupted first publication with no manifest, start in a fresh directory.

### Disk and memory

`--max-mib` caps logical store files during this invocation, including the candidate, rollback, pinned graphs, managed indexes, update summaries, journals and manifest. Shared extents still count in full. `--reserve-mib` checks free space on the graph volume at staging and publication. It budgets for a complete output even on a reflink filesystem. Neither option limits external downloads, the original PBF, external indexes, concurrent writers on the volume or temporary build tables and index staging files. Allow room for scratch or put it on another volume with `update --tmp-dir DIR`. `--sort-mib` controls the sort buffers only. Plan for three logical graph files during an update and extra files for pinned readers.

A publication with `--source` also creates a disposable [update cache](reroute-engine.md#graph-publication) named `graph-N.summary` when space permits. The server can load the revision without it. Keep the cache with its matching graph for fast updates and allow the store to collect old copies. The planet cache in the replay was about 495 MiB per revision before filesystem sharing.

The compressed journal keeps the latest replacement or deletion for each object edited since bootstrap. It grows with distinct edits and is loaded in memory. Periodically publish a fresh full build with its matching checkpoint to reset the journal. If the source goes out of sync, stop replay and do the same. Full builds produce RR v4. Ordinary patches start at RR v5. Older updates used v6 for retired segments and v7 for retired junctions. New updates that retire slots or store changed outgoing rows use v8. Later updates keep at least that version. Upgrade servers and other readers before deploying the new updater. The current CLI reads RR v4 through v8. For an update, `source_sha256` identifies the original digest plus the canonical cumulative changes.

### Stable arc IDs

Along one continuous update chain, a segment keeps its slot when its OSM way ID and starting node-reference index match. Its forward and reverse arc IDs remain twice the slot and twice the slot plus one, even across repartitioning. A recut can change the end of the span, geometry or access. Always check the current graph before using a cached arc. A junction keeps its vertex ID as long as its OSM node remains a junction, even if its coordinates or pass rules change.

RR v8 keeps the OSM key in each newly retired slot. This preserves the order of the node and way indexes. Use `junction`, `way_segments`, `active_vertices` and `active_segments` for current objects. The raw tables include retired slots and may contain several generations of the same OSM ID.

The graph stores replacement lists of outgoing arcs for changed junctions in a single section. Each update merges these lists with the previous edits. The updater rebuilds adjacency if the section would exceed 1 MiB or if the number of changed segment slots, appended vertices or replacement rows exceeds 16,384. Each graph remains self-contained. For each travel mode, the updater reuses connected components when a local search proves that surviving endpoints remain connected and new roads keep existing components separate. If the search exceeds 32,768 outgoing arcs or cannot establish connectivity, the updater recomputes that mode's labels.

New junctions append to the vertex table. A junction that disappears leaves a retired 24-byte vertex row plus its slots in the lookup, adjacency offsets and component tables. A later junction at the same OSM node receives a new ID. Routes cannot start or finish at a retired vertex.

New segments append to the table. Deleting a segment retires both arc IDs. Recreating the road in a later revision assigns a new slot. Each retired slot retains a 48-byte segment row and an entry in the way lookup when present. A full rebuild reclaims these slots and can renumber everything. Treat a rollback followed by different edits as a separate history. Keep the graph revision with any cached IDs.

In the Rust library, `Graph::vertices()` and `Graph::segments()` expose physical slots for direct indexing. Use `Graph::active_vertices()` and `Graph::active_segments()` to iterate over current rows with their IDs. CSV exports and the vertex and segment counts in `rustroute validate` exclude retired rows. The capacity figures include them.

## API documentation

`GET /openapi.json` returns the OpenAPI document, generated from the code with utoipa: every endpoint, its request and response schemas, status codes and the API key scheme. `reroute openapi` prints the same document without starting a server. The viewer renders it with Scalar at <http://127.0.0.1:8090/docs>, where "Test" sends requests to the servers in `RUSTROUTE_SERVE` (or to `http://127.0.0.1:8091`). The JSON Schemas in `schemas/` remain the reference contracts for the request files.

## Endpoints

| Request | Answer |
|---|---|
| `GET /health` | `status` (`ok` or `draining`), the graph's name (its file name without `.rr`), digest and format, the live report, requests in flight |
| `POST /route` | The body and response of `reroute route --request`, including `steps`, `lanes` and `explain`, in any mode: `car`, `bike` or `walk` |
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

`rustroute build` cuts the road network into nested cells with few roads between them, of at most 512, 8,192, 131,072 and 2,097,152 junctions. For every road into a cell and every road out of it, the graph file holds the exact weight, duration and distance of the best way between the two, for each mode's built-in rules, turn restrictions and turn times included. A search that enters a cell without a destination or via point in it goes straight to the roads that leave it. The winning route's leaps are then expanded into the roads they stand for.

The answer costs exactly what a search along every road finds. That holds for routes, via points and matrices, and a stop that cannot be reached no longer makes the search visit every road. When two routes cost exactly the same, either may be returned.

| Request | Leaps |
|---|---|
| No `profile`, no `context`, no `depart_at` | Yes |
| With live data | Yes, except over the cells it changes |
| With a `profile`, a `context` or `depart_at` | No: these change what roads cost, so the search follows every road |
| `--search dijkstra` on `rustroute route` | No, to check the results |

A graph built by a version with other built-in rules still works, but takes longer to open and does not leap until it is rebuilt; the log says so.

### A*

Routes search towards the destination with an admissible potential: the straight-line distance (shrunk by 2 % for coordinate rounding) divided by the fastest speed any arc of the policy allows, times the profile's largest speed factor, and weighted by its smallest weight factor. Delays, penalties and live data only add cost, so the estimate never overstates the remaining weight, and A* returns exactly the Dijkstra cost. Matrices use no estimate because one search serves many targets. `--search dijkstra` on `rustroute route` switches both A* and leaping off.

[`bench/astar_check.py`](../bench/astar_check.py) compares a plain Dijkstra search with A* and leaping on random pairs. On Romania (local Bucharest and Cluj pairs in all modes, plus long car trips between cities) every cost was identical, with a median of 1.7 % of the states settled. `mise run smoke:monaco` runs the check on Monaco.

## The viewer

The viewer never runs the CLI: routes, the live layer and the API document all come from `reroute serve`. It also ships as a Docker image, `quay.io/frozenbug/reroute-viewer`, configured with environment variables when it starts (see the README). It asks `http://127.0.0.1:8091` by default; `RUSTROUTE_SERVE=URL,URL,... mise run viewer` uses other servers, one graph each, named by their `/health` (write `NAME=URL` to rename one). Routes always use the server's live snapshot; the viewer's live toggle only draws it. Departure times need a server started with `--typical`. A live Bucharest route with steps and lanes takes about 0.1 s.
