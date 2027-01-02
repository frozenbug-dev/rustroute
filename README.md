# Reroute Engine

Build routing graphs and vector tiles from one OpenStreetMap extract with a single executable. The graph and tile commands share PBF decoding and lane connectivity rules. Each can run independently.

```sh
mise run data:monaco
cargo build --release --locked
mkdir -p data/out
target/release/reroute graph build data/in/monaco.osm.pbf -o data/out/monaco.rr
target/release/reroute tile build --osm data/in/monaco.osm.pbf --streets --indoor -o data/out/monaco-all.mbtiles
target/release/reroute tile inspect data/out/monaco-all.mbtiles
```

Each build reads the PBF directly. To refresh OpenStreetMap data, build from a new extract. No OSM index, change history or publication service is required. [Live traffic](#live-traffic) can still change costs and closures while the server runs.

## Separate MBTiles archives

Use the same PBF for all three commands. Run them one at a time so they can reuse the same disk space for sorting.

```sh
osm=data/in/monaco.osm.pbf
target/release/reroute tile build --osm "$osm" -o data/out/monaco.mbtiles
target/release/reroute tile build --osm "$osm" --streets-only -o data/out/monaco-streets-only.mbtiles
target/release/reroute tile build --osm "$osm" --indoor-only -o data/out/monaco-indoor-only.mbtiles
```

The basemap covers zooms 0–14. The street and indoor archives each cover zoom 15. To include all three in one file, use `--streets --indoor` on a single build. MLT is the default tile encoding. Use `--format mvt` for gzipped MVT. Each MBTiles file needs a tile server or another SQLite reader. Serve tiles through that reader and cache the tile responses at the edge.

Indoor maps use [complexes](docs/content/tiles/layers/indoor.mdx) for floor selection, including connected buildings and underground stations. **Rebuild both the basemap and indoor archives together** and update styles. The `indoor_complexes` layer replaces `indoor_buildings`, string `complex_id` replaces numeric `building` on indoor details, and `pois.indoor_ref` replaces `pois.level`.

For the planet, `mise run build:planet` builds the basemap and `mise run build:planet:split` builds the three files in sequence. See the [planet guide](docs/content/tiles/planet.mdx), [archive formats](docs/content/tiles/formats.mdx) and [build comparisons](docs/build-parity.md).

[Documentation](https://frozenbug-dev.github.io/rustroute/) · [HTTP API Reference](https://frozenbug-dev.github.io/rustroute/http/) · [Build the docs locally](docs/README.md)

The Rust routing engine finds routes by car, by bike or on foot using [OpenStreetMap](https://www.openstreetmap.org/) extracts.

- **Routes** with distance, travel time, the line to draw (GeoJSON), turn-by-turn directions and, if you ask, the lane to be in at every point.
- **Matrices**: travel times and distances between many stops at once, for delivery planning and optimizers.
- **Combined trips**: drive or ride to the best car park, leave the vehicle, walk the rest.
- **Live traffic**: slow roads, closures, turn delays and rain, published while the server runs.
- **Departure times**: the earliest arrival for a given departure, from typical speeds by time of week.
- **Custom rules**: avoid road types, penalise left turns, forbid steps, set vehicle size and more, per request.

The HTTP routing server publishes its API through OpenAPI. The [viewer](#see-routes-on-a-map) draws routes lane by lane.

> **Status: prototype.** The router follows a subset of OSM rules. Check the graph diagnostics before relying on a route: unresolved turn restrictions can leave prohibited turns available. Departure-time routes use hand-written typical speeds, not calibrated historical data.

## Quick start with Docker

You need Docker and an OSM extract in `.osm.pbf` format. [Geofabrik](https://download.geofabrik.de/) has one for every country and many regions. Monaco is tiny and good for a first try.

```sh
# 1. Pull the engine and download an extract
image=quay.io/frozenbug/reroute-engine:sha-0663c82
docker pull "$image"
mkdir -p data/in data/out
curl -fL -o data/in/monaco.osm.pbf https://download.geofabrik.de/europe/monaco-latest.osm.pbf

# 2. Build the routing graph (once per extract; Romania takes about 10 s)
docker run --rm -v "$PWD/data:/data" --user "$(id -u):$(id -g)" \
  "$image" build in/monaco.osm.pbf -o out/monaco.rr

# 3. Serve it over HTTP
docker run --rm -p 8091:8091 -v "$PWD/data:/data" \
  "$image" serve out/monaco.rr --listen 0.0.0.0:8091

# 4. Ask for a route (in another terminal)
curl -s localhost:8091/route \
  -d '{"schema": 1, "mode": "walk", "locations": [[7.4212, 43.7379], [7.4281, 43.7412]]}'

# 5. Or open the viewer on http://localhost:8090/?graph=monaco and click two points
docker run --rm -p 8090:8090 --add-host host.docker.internal:host-gateway \
  -e RUSTROUTE_SERVE=http://host.docker.internal:8091 -e RUSTROUTE_PUBLIC_API=http://localhost:8091 \
  -e RUSTROUTE_BASE=positron quay.io/frozenbug/reroute-viewer
```

Coordinates are always `[longitude, latitude]`. The server image runs from `/data`, so paths are relative to the folder you mount. The viewer is described in [the viewer image](#the-viewer-image).

| Image | What it is |
|---|---|
| `quay.io/frozenbug/reroute-engine` | The `reroute` binary supports all [commands](#command-line) for routing graphs and vector tiles |
| `quay.io/frozenbug/reroute-viewer` | The [route viewer](#see-routes-on-a-map) on Node (about 190 MB), configured with environment variables when it starts |

Both images target `linux/amd64` and `linux/arm64`. The engine examples pin `sha-0663c82` so builds and queries use the same binary. A manually dispatched branch build publishes its own `sha-<commit>` tag. The `latest` tag follows `main`, and versioned releases get tags such as `1.2.3`, `1.2` and `1`.

To build locally from this checkout, run `docker buildx build --load -t reroute:local .` and use `image=reroute:local` in the quick start. The optional viewer has a separate build, `docker build -t quay.io/frozenbug/reroute-viewer ./viewer`.

## Docker Compose

[examples/docker/compose.yaml](examples/docker/compose.yaml) builds the graph and keeps the server and the [route viewer](#see-routes-on-a-map) running. Copy it into a folder that has `data/in/<region>.osm.pbf`. The example tracks `latest` for both images. For the branch build, replace `reroute-engine:latest` with `reroute-engine:sha-0663c82` in both the `graph` and `rustroute` services.

```sh
docker compose run --rm graph        # build data/out/monaco.rr
docker compose up -d                 # the API on http://localhost:8091, the viewer on http://localhost:8090
```

- `REGION=romania` picks `data/in/romania.osm.pbf` instead of Monaco, for both services.
- `RUSTROUTE_API_KEY` (in the environment or a `.env` file next to the compose file) enables publishing live traffic over HTTP. Use a long random value, e.g. `openssl rand -hex 24`.
- After downloading a newer extract, run `docker compose run --rm graph` again, then `docker compose restart rustroute`.
- The viewer uses the positron base map; set `RUSTROUTE_TILES` to a [Martin](https://martin.maplibre.org/) serving rustile street tiles and `RUSTROUTE_BASE=rustile` to draw lanes (see [the viewer image](#the-viewer-image)). Its review reports go to the `reports` volume: `docker compose cp viewer:/data/reports ./reports`.
- The server only listens on `127.0.0.1`. Put a reverse proxy with TLS in front of it before exposing it, especially with an API key set.

## Using the HTTP API

The server speaks JSON over HTTP. Every request and response carries `"schema": 1`. Distances are in millimetres (`distance_mm`) and durations in milliseconds (`duration_ms`).

**The full reference is the OpenAPI document at `GET /openapi.json`** (OpenAPI 3.1): every endpoint, field, status code and an example request for each. Load it into any OpenAPI tool to browse it or generate a client, or print it without a server with `reroute openapi`. The route viewer renders it as interactive documentation at <http://127.0.0.1:8090/docs> (see [See routes on a map](#see-routes-on-a-map)).

| Endpoint | What it does |
|---|---|
| `POST /route` | A route between two points, optionally through via points |
| `POST /matrix` | Costs between many stops |
| `POST /trip` | Drive or ride to a transfer point, then walk |
| `GET /live` | The live traffic revisions and the one in use |
| `GET /live/features` | The closed and slowed roads as GeoJSON, to draw on a map |
| `POST /live/feeds` | Publish live traffic (needs the API key) |
| `POST /live/rollback` | Go back to an earlier live revision (needs the API key) |
| `GET /health` | Whether the server is up, and which graph it serves |
| `GET /openapi.json` | The API description |

### A route

```sh
curl -s localhost:8091/route -d '{
  "schema": 1,
  "mode": "walk",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "connected": true,
  "steps": true
}'
```

```jsonc
{
  "schema": 1,
  "mode": "walk",
  "distance_mm": 774442,          // 774 m
  "duration_ms": 557598,          // 9 min 18 s
  "geometry": { "type": "LineString", "coordinates": [[7.4212, 43.7379], ...] },
  "legs": [{ "steps": [{ "instruction": "Head north on the footway", ... },
                       { "instruction": "Turn right onto Boulevard de Suisse", ... }] }],
  "snaps": [...], "trace": [...], ...
}
```

- `mode` is `car`, `bike` or `walk`.
- `locations` holds 2 to 25 points. Use `--via LON,LAT` once per intermediate point on the command line. The router finds one continuous route through all points in order, preserving turn restrictions, barriers and destination access. It automatically prefers to [continue in the direction of arrival](docs/content/routing.md#continuing-through-via-points) at each via. It returns one snap per point and, with `steps`, one leg per consecutive pair.
- `connected: true` chooses snaps on one shared connected component for the entire route.
- `steps: true` adds turn-by-turn directions; `lanes: true` adds the lane for every part of the route and the line drawn in it.
- `profile` sets custom rules (see [routing policies](docs/policies.md)) and `depart_at` asks for the earliest arrival when leaving at that time.

### A matrix

```sh
curl -s localhost:8091/matrix -d @examples/monaco-stops.json
```

Each table has one row per source and one column per destination. In this example `duration_ms[0]` is `[0, 85161, 160670, null, null]` from the depot, and `status` says why a cell is empty (`unreachable`, `no_snap`).

Use `"stop_behavior": "reset_at_service"` for independent departures. Each cell then equals a route between the same two points. For [arrival-aware departures](docs/content/optimizer.md#continue-in-the-direction-of-arrival), set `"stop_behavior": "continue_on_arrival"`. The router finds the approach from the previous distinct stop in `stops` and prices only the onward leg.

### A combined trip

```sh
curl -s localhost:8091/trip -d @examples/trip/old-town.json   # needs the Romania graph
```

The answer names the car park chosen, where the car was left, the cost of every candidate and both legs.

### Live traffic

Start the server with `--live <folder>` (the compose example does) and `RUSTROUTE_API_KEY` set, then publish a feed of closures and speeds:

```sh
curl -s localhost:8091/live/feeds \
  -H "Authorization: Bearer $RUSTROUTE_API_KEY" \
  --data-binary @examples/live/bucharest.json
```

The feed is merged into the current revision and applies to the next request. Observations are matched by OSM way and node IDs, can only close roads or slow them down, and expire on their own. See [live costs](docs/live.md) for the feed format.

### Errors and limits

Errors come back as `{"schema": 1, "error": {"code": "...", "message": "..."}}`:

- 400: invalid request;
- 401/403: missing or wrong API key, or live updates disabled;
- 422: no route, e.g. `no_path` or `no_origin_snap`;
- 503: the server is busy; retry after a second;
- 504: the search took longer than its deadline (10 s, or less with `?timeout_ms=`).

A warm city route takes about 5–12 ms. See [serving](docs/serve.md) for workers, queues, timeouts and shutdown.

## Command line

Everything the server does is also available from the command line, which reads and writes the same JSON. Use the Docker image as the binary, or build it from source with Rust (see [Development](#development)):

```sh
alias reroute='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/reroute-engine:sha-0663c82'
reroute route data/out/monaco.rr --mode bike --from 7.4212,43.7379 --to 7.4281,43.7412 --connected
```

The alias mounts the current folder, so run it from a checkout of this repository to use the files in `examples/`. On the command line, points are `longitude,latitude`. Without `-o`, results go to stdout as JSON; log messages go to stderr and follow `RUST_LOG`.

| Command | What it does |
|---|---|
| `build` | Build a graph from a PBF |
| `osm inspect` | Count PBF elements or survey road tags |
| `graph` | Build, inspect or validate an RR graph |
| `tile` | Build, inspect or compare vector tile archives |
| `route` | A route, from flags or `--request file.json` (the same body as `POST /route`) |
| `matrix` | A matrix from `--request` |
| `trip` | A combined trip from `--request` |
| `export` | CSV tables of the graph for external solvers |
| `live` | Publish, inspect and roll back live feeds |
| `serve` | The HTTP server |
| `openapi` | Print the OpenAPI document |
| `inspect`, `validate` | Look inside a PBF or a graph |

### Custom rules

[The Monaco bike request](examples/monaco-bike.json) penalises primary and secondary roads, slows travel on rough surfaces, adds four seconds per left turn and forbids steps:

```sh
reroute route data/out/monaco.rr --request examples/monaco-bike.json
```

`trace[].explanation` shows which rules applied. The router minimises `weight`; `duration_ms` is the travel time. See [routing policies](docs/policies.md) for the rule syntax, zones, conditional access and vehicle limits.

### Directions and lanes

`--steps` adds manoeuvres, roundabout exits, intersections and lane guidance from `turn:lanes`. Car directions skip routine straight crossings, street name changes and exits you pass. They still call out forks where you need to choose a branch. `--lanes` picks a lane or strip for every part of the route (driving lanes for cars, cycle lanes for bikes, sidewalks on foot) and returns the route drawn in it. On roundabouts, car routes use direct lane connections from OSM when available. At closely spaced junctions, the driving line follows the first short section of the roundabout to stay in its lane. Rebuild older graphs to include those relations. Lane tags only guide: turn restrictions decide the route, and a lane tag that contradicts it is reported as a conflict. See [directions](docs/directions.md) and [lanes](docs/lanes.md).

### Matrices and exports for optimizers

```sh
reroute matrix data/out/monaco.rr --request examples/monaco-stops.json
reroute export data/out/monaco.rr --view evaluated --mode car -o data/out/monaco-car-states
```

Exports are CSV tables of the raw graph (`base`) or of the legal states and transitions for one profile (`evaluated`). `mise run example:ortools` plans two vans with time windows in OR-Tools on a rustroute matrix. See [optimizer interfaces](docs/optimizer.md).

### Combined trips

Drive to the best of several car parks, counting parking time, fees and availability, then walk. The built-in bike dismounts and pushes where only walking is allowed. See [combined trips](docs/trips.md).

### Live traffic and departure times

```sh
reroute live publish examples/live/bucharest.json --store data/out/romania.live --graph data/out/romania.rr
reroute route data/out/romania.rr --from 26.0975,44.435 --to 26.0874,44.446 --live data/out/romania.live
reroute route data/out/romania.rr --from 26.0418,44.4475 --to 26.1520,44.4120 \
  --depart-at 2026-12-16T06:15:00Z --typical examples/predict/bucharest-typical.json
```

Feeds are merged into numbered revisions, published atomically and can be rolled back; observations that match nothing in the graph are quarantined. With a departure time, typical speeds and live observations count at the moment each road is reached: the same Bucharest trip takes 13.7 min at 03:00 and 26.4 min by another road at 08:15. See [live costs](docs/live.md) and [departure-time routes](docs/prediction.md).

## See routes on a map

The [route viewer](viewer/) is a web app for looking at routes. Search for addresses or click to place A and B, drag the pins to reroute and switch between car, bike and walk. The panel shows distance, time, the steps and the OSM ways on the route; from zoom 16 the route is drawn in its lane over rustile's street detail. **Review route** lets you flag wrong parts of a route and export a report, and `/docs` shows the API reference, where you can try every endpoint.

The viewer runs no routing itself: it asks one or more running `reroute serve` instances for everything, so start a server first.

### The viewer image

`quay.io/frozenbug/reroute-viewer` runs the viewer on port 8090. It is configured with environment variables when the container starts, never when the image is built, so the same image works with any server and tile host:

| Variable | What it sets | Default |
|---|---|---|
| `RUSTROUTE_SERVE` | The servers the viewer asks, comma separated, one graph each (`URL`, or `NAME=URL` to rename a graph). The viewer's server calls them, so use addresses reachable from inside the container | `http://127.0.0.1:8091` |
| `RUSTROUTE_PUBLIC_API` | The same servers as the browser reaches them, in the same order. Only the API docs page uses it, to send requests from the browser | `RUSTROUTE_SERVE` |
| `RUSTROUTE_TILES` | A [Martin](https://martin.maplibre.org/) serving rustile street tiles, as the browser reaches it | the viewer's host on port 3001 |
| `RUSTROUTE_BASE` | The initial base map. Martin serves [`reroute-light` and `reroute-dark`](docs/maps.md) and supplies street detail for `rustile`. The other options are `positron` and `liberty` | `reroute-light` |
| `RUSTROUTE_SEARCH` | An [open-geocode](https://search.frozenbug.dev/openapi.json) server for the point fields' address search and the names of clicked points, as the browser reaches it. Empty turns search off | `https://search.frozenbug.dev` |
| `RUSTROUTE_OUT` | Where review reports are written (`reports/`) and overlay files are read; mount a volume here to keep them | `/data` |
| `PORT` | The port it listens on | `8090` |

The graph list comes from the servers: each one's `/health` names the graph it serves, and `?graph=<name>` in the URL picks one.

Next to a server in the same Docker network (this is what the [Compose example](#docker-compose) does):

```sh
docker network create rustroute
docker run -d --name rustroute --network rustroute -p 8091:8091 -v "$PWD/data:/data" \
  quay.io/frozenbug/reroute-engine:sha-0663c82 serve out/monaco.rr --listen 0.0.0.0:8091
docker run -d --name viewer --network rustroute -p 8090:8090 -v viewer-reports:/data \
  -e RUSTROUTE_SERVE=http://rustroute:8091 -e RUSTROUTE_PUBLIC_API=http://localhost:8091 \
  -e RUSTROUTE_BASE=positron quay.io/frozenbug/reroute-viewer
```

With a server already running on your machine, reach it through `host.docker.internal`, as in the [quick start](#quick-start-with-docker). The server must listen on an address the container can reach (`--listen 0.0.0.0:8091`, or a port published from its own container). On Linux, `--network host` is shorter: the viewer then sees `http://127.0.0.1:8091`, its default.

To draw routes lane by lane, serve rustile street tiles with Martin ([reroute-styles](https://github.com/frozenbug-dev/reroute-styles) builds and serves them) and point the viewer at it with `RUSTROUTE_TILES=http://localhost:3001` and `RUSTROUTE_BASE=reroute-light`, `reroute-dark` or `rustile`. Both Reroute styles use only Martin and show a warning if it is unavailable. The optional `rustile`, `positron` and `liberty` bases use OpenFreeMap online.

The image runs as the `node` user (uid 1000). A named volume at `/data` works as is; a host folder mounted there must be writable by uid 1000 for reports to be saved.

### From a source checkout

With [mise](https://mise.jdx.dev/) and Docker, run the server and the viewer in development mode:

```sh
mise run serve:romania   # the server on :8091
mise run viewer          # http://127.0.0.1:8090/
```

The same variables apply here, with `RUSTROUTE_OUT` defaulting to `data/out`. Try [Reroute light](http://127.0.0.1:8090/?base=reroute-light) or [Reroute dark](http://127.0.0.1:8090/?base=reroute-dark). Both need the map from [reroute-styles](https://github.com/frozenbug-dev/reroute-styles) on `:3001`: in a checkout of it, run `mise run data`, `mise run build` and `mise run serve` once. See [base maps](docs/maps.md).

## Reference

### How points are matched

The router projects each point onto an eligible road within `radius_m` (default 100). At least one direction must be open to the mode at departure. On foot and by bike, a place across a road counts as 20 m further away. For a bike that applies only when the near side is open in both directions. A road whose sidewalk is mapped as its own way counts as 10 m further on foot. The reported snap distance is always the real one. With `connected`, the router minimises total snap cost across all points on a shared component. Connectivity ignores direction, turns and barriers, so a legal route may still be impossible. Check the reported snaps, especially around bridges, tunnels and parallel streets.

For mobile rerouting, send `"heading_deg": 90` in a route request or use `--heading-deg 90` on the CLI for eastbound travel. Supply degrees clockwise from true north in [0, 360). Only the origin uses this heading. A mismatch adds up to 30 m to the snap score. The first traversal must be within 90° of the heading. Later turns, including U-turns, follow the usual rules and costs. If there is no path, the router retries once without the heading. See [rerouting while moving](docs/content/routing.md#rerouting-while-moving).

### Route fields

| Field | Meaning |
|---|---|
| `geometry` | GeoJSON LineString between the snapped points, including intermediate shape points |
| `distance_mm`, `duration_ms`, `weight` | On-network length, travel time and the objective the router minimises (by default the travel time). Snap distances are excluded. |
| `snaps` | Projected coordinates, distance from the input in metres, segment ID and station in millimetres |
| `trace` | The directed pieces of road in order: OSM way, reference indices, stations, and each one's duration, weight and optional explanation |
| `speed_limits` | For a car, the posted limit in km/h along `geometry`; stretches with an unknown limit are left out |
| `legs`, `lanes` | Turn-by-turn steps (`steps`) and lane choices (`lanes`), when asked for |
| `source_sha256`, `diagnostics` | Fingerprint of the input PBF and import diagnostics. Internal IDs are scoped to one graph. |
| `context`, `time_model`, `profile_sha256`, `graph_format` | Effective trip context, time model, profile digest and graph format version |
| `coverage` | Road classes, nodes and turns this mode and context could not resolve, with example source IDs |
| `settled` | Number of search states settled before the goal |

### Inspect and build

```sh
reroute inspect data/in/monaco.osm.pbf --survey
reroute inspect data/out/monaco.rr --way 4227277
```

Inspecting a PBF logs element counts; `--survey` counts tag presence. Inspecting a graph returns its counts, and `--way` shows one way's geometry, kept tags and speed rows in km/h (car, bike, walk; forward then reverse; zero means no travel).

`build` sorts node references on disk next to the output (or in `--tmp-dir`). `--sort-mib` (default 256) budgets the sort buffers; numbering and cutting up the finished graph needs memory on top. A finished graph replaces the destination atomically. The graph format is experimental: rebuild from the PBF after upgrading. See [scale](docs/scale.md) for measurements: Europe builds in half an hour within 40 GiB and serves from as little as 6 GiB; the whole planet builds in 1 h 41 min on the same machine, serves from 8 GiB, and answers a 3,000 km car route in about 40 ms.

### Replace a running graph

Build a new graph, check it with `reroute validate`, then restart the routing server with the new file. A running process keeps the graph it opened. Rebuilds can change vertex and arc IDs, so refresh any saved references that depend on those IDs.

### Routing coverage

- Speeds come from road class, mode and numeric speed limits, including directional limits and mph. A profile can add delays. There is no automatic traffic, elevation or traffic-signal model.
- Access covers common mode, direction, one-way, roundabout, contraflow and barrier tags. Kerbs never stop a pedestrian; a bike rolls over all but `kerb=raised`, a car only over `flush` or `lowered`. Walking prefers sidewalks and footways over the road beside them. Private roads stay closed, delivery access needs a delivery purpose, and destination-only streets can serve the start and end of a route. Bikes cross roads at pedestrian crossings. Regional laws are not modelled.
- Ferries (`route=ferry`) carry whoever their tags allow, at the speed their `duration` gives, plus a wait in port. There are no timetables. A profile can [avoid them](docs/policies.md#ferries).
- Routing follows mapped lines and shared OSM nodes. It never infers a junction from lines that merely cross, and never routes across open areas.
- Supported `no_*` and `only_*` turn restrictions with a via node or via ways are enforced, including mode exceptions. Generic vehicle restrictions do not apply to walking. Lane markings never create or remove legal turns.
- The graph diagnostics count missing node references, conditional tags, and unresolved or unsupported restrictions. Only resolved restrictions are enforced; `build --strict` fails on any nonzero count. `validate` checks file integrity, not the completeness of the source data. See [conditional coverage](docs/policies.md#trip-context).

## Development

You need [mise](https://mise.jdx.dev/); it installs Rust and the other tools.

```sh
mise install
cargo build --release --locked   # target/release/reroute
mise run check                   # formatting, clippy, dependency checks and tests
mise run smoke:monaco            # compare builds, route in all modes, check exports and A*
mise run bench:romania           # time a larger build and three Bucharest routes
```

[AGENTS.md](AGENTS.md) explains how the code is organised and how to work on it.

## License and data

The software is MIT licensed. Extracts from [Geofabrik](https://download.geofabrik.de/) contain © OpenStreetMap contributors data under the [ODbL](https://www.openstreetmap.org/copyright). Keep the attribution when you share maps, routes or graphs made from them.

## Local archive viewer

Run `docker compose up --build` after building an archive in `data/out/`. Martin serves the archives on port 3000. Open [Monaco](http://localhost:8080/?base=archives&source=monaco&view=16/43.737/7.421) to choose a basemap, street detail, indoor floors and 3D buildings. Compose sets `REROUTE_SERVE` to an empty string so this works with no routing server.

For route overlays, run `mise run serve:monaco` and `mise run viewer` on the host while Martin is running. Open [the combined viewer](http://localhost:8090/?base=archives&source=monaco&graph=monaco&view=16/43.737/7.421). The viewer accepts `REROUTE_*` settings at runtime and falls back to the corresponding `RUSTROUTE_*` names.
