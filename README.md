# rustroute

A Rust library and CLI for routing on OpenStreetMap extracts. Build one graph and query it by car, bicycle or on foot. The returned GeoJSON line can be drawn over tiles made by [rustile](https://github.com/frozenbug-dev/rustile).

**Prototype.** The router evaluates a snapshot of user costs, live observations and a subset of OSM rules. Check the graph diagnostics before using a route. Unresolved restrictions can leave prohibited turns available. Departure-time routes use hand-written typical speeds; calibrated historical speeds are not included.

## Try Monaco

```sh
mise install
mise run data:monaco
cargo build --release --locked
target/release/rustroute inspect data/in/monaco.osm.pbf
target/release/rustroute build data/in/monaco.osm.pbf -o data/out/monaco.rr
target/release/rustroute validate data/out/monaco.rr
target/release/rustroute route data/out/monaco.rr \
  --mode bike --from 7.4212,43.7379 --to 7.4281,43.7412 --connected \
  -o data/out/route.json
```

Coordinates are **longitude,latitude** in WGS84 degrees. Use `--mode car` (default), `bike` or `walk`. Without `-o`, a route is written as JSON to stdout. Log messages go to stderr and follow `RUST_LOG`.

You can pass the same trip as `--request trip.json` in place of the route flags. The JSON reader requires schema 1, exactly two locations and a mode. Optional fields control snapping, preferences, trip context and explanations. Unsupported fields are rejected.

```json
{
  "schema": 1,
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "mode": "bike",
  "radius_m": 100,
  "connected": true
}
```

### Customize a trip

[The Monaco bike request](examples/monaco-bike.json) penalizes primary and secondary roads, slows travel on rough surfaces, adds four seconds per left turn and forbids steps. Run it on a newly built graph.

```sh
target/release/rustroute route data/out/monaco.rr \
  --request examples/monaco-bike.json -o data/out/monaco-policies.json
```

Open the output in the viewer or inspect `trace[].explanation` to see which rules applied. The router minimizes `weight`. Use `duration_ms` for the estimated travel time. See [routing policies](docs/policies.md) for rule syntax, zones, conditional access, limits and examples. The schema 1 [request](schemas/route-request-v1.json) and [error](schemas/route-error-v1.json) contracts are available as JSON Schema.

### Matrices and exports for optimizers

```sh
target/release/rustroute matrix data/out/monaco.rr --request examples/monaco-stops.json
target/release/rustroute export data/out/monaco.rr --view evaluated --mode car -o data/out/monaco-car-states
mise run example:ortools   # two vans, time windows, OR-Tools, every leg replayed
```

Matrix cells give weight, duration and distance of one path, with `ok`, `unreachable` or `no_snap` status. Exports are CSV tables of the raw graph (`base`) or of the legal states and transitions for one profile (`evaluated`). See [optimizer interfaces](docs/optimizer.md).

### Turn-by-turn directions

```sh
target/release/rustroute route data/out/monaco.rr --from 7.4212,43.7379 --to 7.4281,43.7412 --mode car --steps
```

`--lanes` picks a lane or strip for every traversal (driving lanes for cars, cycle lanes and tracks for bikes, sidewalks on foot) and returns the route drawn in it, using the same cross-section rules as rustile's street strips. See [lanes and strips](docs/lanes.md). `--steps` (or `"steps": true` in a request) adds legs with maneuvers, roundabout exits, intersections and lane guidance from `turn:lanes`. Lane tags only guide: turn restrictions decide the route, and a lane tag that contradicts it is reported as a conflict. See [directions](docs/directions.md).

### Combined trips

```sh
target/release/rustroute trip data/out/romania.rr --request examples/trip/old-town.json
```

Drive to the best of several car parks, taking parking time, fees and availability into account, then walk. The result names the transfer and where the car was left. The built-in bike, or a bike profile with `"push": {}`, dismounts and pushes where only walking is allowed. See [combined trips](docs/trips.md).

### Live traffic, closures and weather

```sh
target/release/rustroute live publish examples/live/bucharest.json --store data/out/romania.live --graph data/out/romania.rr
target/release/rustroute route data/out/romania.rr --from 26.0975,44.435 --to 26.0874,44.446 --mode car \
  --live data/out/romania.live --live-at 2026-12-19T08:00:00Z
```

Feeds of speeds, closures, turn delays and rain are merged into numbered revisions that are published atomically and can be rolled back. A route, matrix or export pins one revision and one instant. Live data never grants access, and observations that do not match the graph are quarantined. See [live costs](docs/live.md).

### Leave at a given time

```sh
target/release/rustroute route data/out/romania.rr --from 26.0418,44.4475 --to 26.1520,44.4120 --mode car \
  --depart-at 2026-12-16T06:15:00Z --typical examples/predict/bucharest-typical.json --live data/out/romania.live
```

With `depart_at` the route is the earliest arrival for that departure: typical speeds by local time of week and live observations count at the moment each road is reached. Closures that start during the trip apply, and live data stops counting after a forecast horizon. The same trip takes 13.7 min at 03:00 and 26.4 min on another road at 08:15. Matrices take `depart_at` too. See [departure-time routes](docs/prediction.md), and [scale](docs/scale.md) for Germany measurements and Europe and planet projections.

### Serve over HTTP

```sh
target/release/rustroute serve data/out/romania.rr --live data/out/romania.live
curl -s localhost:8091/route -d '{"schema":1,"mode":"car","locations":[[26.0963,44.4378],[26.1180,44.4268]]}'
```

One graph stays in memory and `POST /route`, `POST /matrix` and `POST /trip` take the same requests as the CLI, by car, bike or on foot, in 5–12 ms for a warm Bucharest route. With `RUSTROUTE_API_KEY` set, `POST /live/feeds` publishes live traffic over HTTP. A bounded queue answers 503 when full, every search has a deadline (504), live revisions are picked up in the background and SIGTERM drains in-flight requests. Routes use an exact A* (`--search dijkstra` on the CLI to compare). `GET /openapi.json` (or `rustroute openapi`) describes the API, and the viewer renders it at `/docs`. See [serving and acceleration](docs/serve.md).

### See it on a map

```sh
mise run viewer          # builds the release binary, then serves http://127.0.0.1:8090/ (needs Node)
```

The [route viewer](viewer/) is a TanStack Start app. It lists the graphs in `data/out/`. Click to place A and B, drag the pins to reroute, and switch between car, bike and walk. It shows the snaps, distance, duration, graph diagnostics and the OSM ways on the route. You can also drop a JSON file written by `rustroute route -o` onto the map. The panel lists the turn-by-turn steps; click one to zoom to it and see its lanes. From z16 the route is drawn in its selected lane. **Review route** (or `R`) lets you click pieces of the route to flag them, drop points next to it and write notes per issue; **Export report** saves the report and a map snapshot to `data/out/reports/`. The base map is OpenFreeMap. Pass `?style=<url>` to use another MapLibre style. The `rustile` base draws [rustile](https://github.com/frozenbug-dev/rustile)'s street detail with lanes underneath the route: `mise run tiles:build` builds `data/out/streets.mbtiles` with the rustile Docker image (`TILES_REGION`, default `romania`), and `mise run tiles` serves it through Martin on :3001 with the style and sprites in `tiles/`. Open `?base=rustile` (the default). `/out/<file>` serves JSON from `data/out/`, and `?overlay=<file>` draws it as GeoJSON. The viewer's server runs the CLI once per request, so every route reopens the graph (about a second for Romania). Set `RUSTROUTE_SERVE=romania=http://127.0.0.1:8091` to route that graph through a running `rustroute serve` instead.

### How points are matched

The router projects each point onto the nearest eligible segment within `--radius-m` (default 100). A disconnected path, one-way road or barrier can make that pair unreachable. With `--connected`, the router chooses the pair with the smallest total snap distance on a shared weakly connected component. It keeps exact contacts fixed. Component membership ignores direction and barriers, so a legal route may still be impossible. Check both reported snaps, especially around bridges, tunnels and parallel streets. Heading and level disambiguation are not implemented.

The result includes the following fields.

| Field | Meaning |
|---|---|
| `geometry` | GeoJSON LineString between the snapped locations, including intermediate shape points |
| `distance_mm`, `duration_ms`, `weight` | On-network length, elapsed time and objective. Weight defaults to duration. Snap distances are excluded. |
| `snaps` | Projected coordinates, distance from input in metres, segment ID and station in millimetres |
| `trace` | Directed arcs in order, OSM way and inclusive source reference indices, start and end stations in way order and each traversal’s duration, weight and optional explanation |
| `source_sha256`, `diagnostics` | Input PBF fingerprint and graph-wide import diagnostics. Internal IDs are scoped to one graph. |
| `context`, `time_model`, `profile_sha256`, `graph_format` | Effective trip context, snapshot model, normalized profile digest and RR version |
| `coverage` | Unresolved road classes, nodes and turn sequences for this mode and context, with example source IDs |
| `settled` | Number of search states settled before the goal |

### Inspect and build

```sh
target/release/rustroute inspect data/in/monaco.osm.pbf --survey
target/release/rustroute inspect data/out/monaco.rr --way 4227277
```

Plain PBF inspection logs element counts. The survey counts tag presence, including negative values. Graph inspection returns graph counts, with optional per-way geometry, retained facts and directional speed rows in km/h. RR v2 rows describe potential adjacency for the importer. Conditional or purpose-dependent values are placeholders until evaluated. Use the route explanation for effective speeds. Each speed array holds car, bike and walk, in that order. The first array follows OSM way direction, the second is reversed. Zero indicates unavailable travel.

The importer sorts node occurrences and resolved way references, spilling to private files under the output directory or `--tmp-dir`. Use `--sort-mib` (default 256) to budget the sort buffers. The final graph, PBF block, merge buffers and restrictions need additional memory. Allow disk space for temporary runs. Complete graphs replace the destination by rename.

RR v2 stores a dictionary of shared road attributes, contextual nodes and turn conditions. RR v1 graphs still support their original static routes. Rebuild them from the PBF to use profiles or trip context. The versioned graph uses a checked, buffered reader. Opening it verifies the checksum and rebuilds adjacency and turn tables. The spatial index is built on first use. Both graph and query state live in memory. Regional extracts are the current target. The format is experimental and may require rebuilding from the PBF after upgrades.

### Routing coverage

- Base speed estimates depend on road class, mode and numeric car speed limits, including directional limits and mph. A profile can add delays. There is no automatic traffic, elevation or signal model.
- Access checks cover common mode, direction, one-way, roundabout, contraflow and barrier tags. Kerbs (`barrier=kerb`) never stop a pedestrian; a bike rolls over all but `kerb=raised`, a car only over `flush` or `lowered`. Walking prefers sidewalks and footways over the road beside them. Private access stays closed. Delivery access requires a delivery purpose. Destination-only streets can serve the start and end of a route. The built-in bike pushes where only walking is allowed (a profile file opts in) and crosses roads at pedestrian crossings. Regional laws and vehicle dimensions are not modeled.
- Routing follows mapped lines and shared OSM nodes. It retains partial edges, disconnected networks, repeated refs and original way geometry. It does not infer a junction from a geometric crossing or route across open areas.
- Turn-aware Dijkstra tracks the arrival arc and active restriction prefixes. It handles supported `no_*` and `only_*` relations with a via node or ordered via ways, including mode exceptions. Generic vehicle restrictions do not apply to walking. The importer does not infer legal turns from lane markings.
- `missing_refs` counts omitted node references. The importer never draws a line across a missing reference. `conditional_objects` counts encountered conditional tags by object on nodes, highway ways and restriction relations. The router supports wet and basic weekday and time conditions. It excludes unresolved access, direction and speed movements, and keeps unresolved supported turn bans or obligations active. See [conditional coverage](docs/policies.md#trip-context).
- `unresolved_restrictions` and `unsupported_restrictions` count incomplete or unrecognized relations. Only resolved sequences are enforced. Use `build --strict` to fail on any nonzero diagnostic. `validate` checks file integrity and structural consistency. It cannot certify completeness of the source data.

## Development

```sh
mise run check           # formatting, clippy, dependency checks and offline fixtures
mise run smoke:monaco    # survey, compare two builds, route in all modes, check exports and A*
mise run bench:romania   # measure a larger build and three Bucharest routes
```

The extract tasks need Python 3 on Linux or macOS and download missing data. The [benchmark harness](bench/measure.py) measures separate release CLI processes, including graph loading and index construction. It checks pinned survey counts when the source digest matches. To reuse an existing extract directly, run the following command.

```sh
python3 bench/measure.py data/in/romania.osm.pbf 26.0975,44.435 26.0874,44.446 --compare
```

The [fixture generator](crates/rustroute-cli/tests/fixtures/generate.py) produces the synthetic PBF used by the integration tests. See [AGENTS.md](AGENTS.md) for the workspace layout.

## License and data

The software is MIT licensed. Example extracts are from [Geofabrik](https://download.geofabrik.de/) and contain © OpenStreetMap contributors data under the [ODbL](https://www.openstreetmap.org/copyright). Preserve the required attribution when sharing maps or graph data.
