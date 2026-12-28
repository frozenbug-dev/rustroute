# AGENTS.md

This file is for whoever changes the code, human or agent. The README explains how to *use* rustroute; this file explains how it works inside and how to work on it.

Open work is tracked in local, git-ignored plan files under `.agents/plans/`. They may be missing in a fresh clone.

## What rustroute is

rustroute is a routing engine written in Rust, in the same family as OSRM, GraphHopper or Valhalla. It works on OpenStreetMap (OSM) data and finds routes by car, by bike or on foot. It ships as one library (`rustroute-core`) and one binary (`rustroute`), and it is used like this:

1. You give it an OSM extract (a `.osm.pbf` file, e.g. Romania from Geofabrik).
2. It **builds** a routing graph from it once and saves it as an `.rr` file.
3. You then ask it for **routes**, **matrices** (travel times between many points) or **exports**, either from the command line or through an HTTP server (axum) that documents itself with OpenAPI.

A route comes back as JSON: the line to draw, distance, time, turn-by-turn steps and, optionally, which lane to be in at every point.

rustroute is the sister project of [rustile](https://github.com/frozenbug-dev/rustile), which turns the same OSM data into map tiles. rustile draws the map, including every lane of every street; rustroute finds the way and draws the route *inside the right lane* of that map. Both projects share the same workspace layout, lints and tooling, and they parse street lanes with the same code (`section.rs` here mirrors rustile's parser).

What matters most, in order:

1. **Speed and predictable memory.** The design has to scale from a city to a whole country and eventually the planet.
2. **Correct routing.** Respect what OSM says: who may use a road (access), one-way streets and turn restrictions.
3. **Guidance people can follow.** Steps, lanes and the drawn line must make sense to a driver, cyclist or pedestrian. Guidance explains the route; it never changes it.

## Getting started

You need [mise](https://mise.jdx.dev/); it installs Rust, taplo, cargo-deny and Node at the versions the project expects.

```sh
mise install                      # install the tools
mise run data:monaco              # download Monaco, a tiny extract that builds in a second
cargo build --release --locked

# build a graph, then ask for a route (coordinates are longitude,latitude)
target/release/rustroute build data/in/monaco.osm.pbf -o data/out/monaco.rr
target/release/rustroute route data/out/monaco.rr --mode walk \
  --from 7.4212,43.7379 --to 7.4281,43.7412 --connected -o data/out/route.json

mise run check                    # what CI runs: formatting, lints, dependency audit, tests
```

For real work use Romania, which is big enough to show real problems and still builds in about 10 seconds:

```sh
mise run data:romania
target/release/rustroute build data/in/romania.osm.pbf -o data/out/romania.rr --sort-mib 512
```

To **see** routes, run the server and the viewer, with the map from [reroute-styles](https://github.com/frozenbug-dev/reroute-styles) on `:3001` (in a checkout of it: `mise run data`, `mise run build`, `mise run serve`):

```sh
mise run serve:romania            # rustroute serve on :8091; the viewer asks it for everything
mise run viewer                   # the route viewer on http://127.0.0.1:8090
```

Then open e.g. `http://127.0.0.1:8090/?graph=romania&mode=car&a=21.2809,46.1691&b=21.2900,46.1700`. In the viewer you can click parts of a route that look wrong, write a note and export a **review report** into `data/out/reports/`. Those reports are the main way bugs reach us (see [Fixing a review report](#fixing-a-review-report)).

## Glossary

**OSM terms**

- **Node, way, relation.** OSM's building blocks: a node is a point, a way is a line through nodes (a road, a footpath), a relation groups things (a turn restriction is a relation).
- **Tags.** Key/value pairs on OSM objects, e.g. `highway=primary`, `oneway=yes`, `lanes=3`, `sidewalk=both`. Almost everything rustroute knows comes from tags.
- **Access tags.** Tags that say who may use a road: `access`, `vehicle`, `motor_vehicle`, `motorcar`, `bicycle`, `foot`, `bus`, `psv` and their `*:lanes` variants, which give one value per lane, e.g. `bus:lanes=yes|yes|designated`.
- **`turn:lanes`.** The arrows painted on each lane, e.g. `left|through|through;right`. Lists in `*:lanes` tags go from the leftmost lane to the rightmost.
- **Turn restriction.** A relation forbidding (or requiring) a turn from one way to another, e.g. "no left turn".
- **Barrier.** A node that may block passage: a gate, bollard or kerb.

**rustroute terms**

- **Mode.** Car, bike or walk.
- **Graph / RR file.** The routing network rustroute builds from a PBF. Saved as an `.rr` file (format "RR v4"), mapped into memory to answer queries.
- **Vertex.** A point where roads meet (or end).
- **Segment.** A piece of road between two vertices, with its shape (the points it passes through).
- **Arc.** A segment in one direction. Every segment has two possible arcs, forward and reverse; a one-way street only has one usable arc.
- **Facts.** The subset of a way's tags that rustroute keeps in the graph (`Tags::facts()`) for guidance and lanes: names, refs, lane and sidewalk tags, etc. A tag not kept here is invisible after the build.
- **Access.** Whether a mode may use an arc or make a turn, from access tags, one-way tags, barriers, turn restrictions and live closures.
- **Costing.** How much an allowed arc or turn costs: its duration from speeds, plus the weight the search minimises, which adds profile penalties and preferences.
- **Profile.** User-adjustable routing rules for one mode, e.g. "avoid motorways" or "prefer cycleways" (schema 1 JSON).
- **Policy.** The access and costing rules for one query, built from the mode, the profile, the trip context (time, vehicle) and live data. It answers which arcs and turns are legal and what each costs. Built once per query, or shared between queries in `serve`.
- **Transition.** One step of the search: from one arc to the next. `Policy::transition` checks its access and returns its cost. Routes, matrices and exports all use it.
- **State.** What the search remembers at each step: the arc it arrived on, how far into a turn restriction it is, and whether it is allowed to be in a restricted destination area. Two visits to the same arc can be different states.
- **Weight, duration, distance.** Weight is what the search minimises (by default equal to duration, but profiles add penalties). Duration is the estimated travel time in milliseconds, distance the length in millimetres.
- **A\* and Dijkstra.** The search algorithms. Routes use A\*, which is guided toward the destination by a **potential** (an estimate of the remaining cost). The estimate must never be too high (it must be **admissible**), otherwise A\* can return a wrong route. Matrices use plain Dijkstra.
- **Cell.** A piece of the road network with few roads into and out of it, at most 512 vertices at the finest of four levels. The graph file holds the exact cost of the best way from every road into a cell to every road out of it.
- **Leap.** A step of the search from a road into a cell straight to a road out of it, using those stored costs. Expanded into the roads it stands for once the route is found.
- **Snapping.** Moving the user's clicked point onto the nearest usable road, on its own side of the street for walks and rides. `--connected` makes sure that road is connected to the rest of the network (not an isolated island).
- **Traversal.** One arc of the finished route, with when and where it is entered.
- **Steps / guidance.** Turn-by-turn instructions ("turn left onto…", "take the 2nd exit").
- **Cross-section.** The street seen across its width, left to right: sidewalk, bike lane, parking, car lanes, bus lanes… Built from tags by `section.rs`, the same way rustile builds it.
- **Strip.** One element of a cross-section, e.g. one lane or one sidewalk, with a width and offset.
- **Lane choice.** For each traversal, the strip the route uses. Chosen after the route is found, by a Viterbi pass (a dynamic-programming search over lanes) in `lanes.rs`.
- **Live data.** Real-time observations (slow traffic, closures, weather) fed in as JSON and stored as numbered **revisions**.
- **Prediction.** Routing for a given departure time (`depart_at`), using typical speeds by time of week.
- **Trip.** A combined journey: drive or ride somewhere, park, then walk.
- **Review report.** A JSON file exported from the viewer describing a route someone thinks is wrong.

**Lane conventions** (Romanian practice, which the lane code follows)

- Lanes are counted from the right: **lane 1 is the rightmost**.
- Keep right where you have a free choice of lane, stay in the same lane across junctions and roundabouts when you can, and change late rather than early when both are equally good.
- Pedestrians keep to the sidewalk (or the edge of the road when there is none) and walk round the outside of roundabouts.

## How a route is made

**1. Build (once per extract), in `rustroute-osm`.** The PBF is read in passes. Every road's node references are written out and sorted by node with an external sort: when the data does not fit the memory budget (`--sort-mib`), sorted chunks are spilled to disk and merged. Walking the sorted list shows where roads meet, which gives vertices and segments. Turn restriction relations are matched to the segments they mention. The result is saved atomically as an RR file (written to a temporary file, then renamed).

The finished graph is then numbered by place and cut into nested **cells**, and the best ways through every cell are priced for each mode's built-in rules (`partition.rs`, `cells.rs`).

**2. Open.** The RR file is mapped, not read: its fixed-width tables are used straight from the file, and the kernel reads the pages a query touches. Derived tables (adjacency lists, the spatial index for snapping, which roads are connected) are in the file too. Only the turn restriction automaton is rebuilt on open.

**3. Prepare the query.** A `Policy` is made from the mode, profile, trip context and live data. It answers access (may this mode use this arc, make this turn?) and costing (how long does it take, how much does it weigh?).

**4. Snap.** The start and end points are moved onto the nearest usable arcs.

**5. Search.** A\* explores states from the start to the end. Every step goes through `Policy::transition`. Ties are broken by weight, then duration, then distance, so results are deterministic. A search with the built-in rules does not follow every road: when it enters a cell without a destination in it, it leaps to the roads that leave the cell, at the coarsest level it can. The costs are exactly those of the plain search. A profile, a trip context or a departure time changes what roads cost, so those searches follow every road, and live data only closes off the cells it touches.

**6. Describe.** The found route is fixed now. Two things are computed on top of it, and neither can change it:
- **Guidance** (`guidance.rs`) replays the route through the same transitions to produce steps and lane hints.
- **Lanes** (`lanes.rs`) pick a strip for every traversal and draw the line inside that strip, with smooth curves at lane changes and junctions.

**Matrices and exports** use the same policy and transitions (with Dijkstra, many targets and the same leaps; exports list every road), so a matrix cell always equals the route between the same two points.

## Where to start for common changes

- *A road is wrongly allowed or forbidden for a mode:* `access.rs` (tags, barriers), then `policy.rs`.
- *Routes prefer the wrong kind of road:* `policy.rs` (`bias`, `walk_bias`) and the profile defaults in `profile.rs`.
- *A wrong turn is allowed or a legal one refused:* `turns.rs`, `rustroute-osm/src/restriction.rs`, and the state handling in `search.rs`.
- *The steps say the wrong thing:* `guidance.rs`.
- *The route is in the wrong lane, or drawn in the wrong place:* `lanes.rs` (and `docs/lanes.md`). If the *map* draws lanes wrongly, the fix is in rustile.
- *A tag you need is not available in guidance or lanes:* add it to `Tags::facts()` in `access.rs` and rebuild the graph.
- *An HTTP endpoint or its documentation:* `rustroute-cli/src/serve/api.rs`; admission, shutdown and live refresh are in `serve/mod.rs`.

## Codebase structure

```
rustroute/
├── crates/
│   ├── rustroute-core/     the graph and everything that reads it (the bulk of the code)
│   ├── rustroute-osm/      turns a PBF into a graph
│   └── rustroute-cli/      the `rustroute` binary
├── viewer/                 web app to look at routes and file review reports
├── docs/                   one page per feature, for users
├── schemas/                JSON Schema for every request and response document
├── bench/                  benchmark and cross-check scripts
├── examples/               sample requests, live feeds, typical speeds, optimizer demos
└── data/                   git-ignored: in/ for downloads, out/ for graphs, results, reports
```

### `rustroute-core`: the graph and everything that reads it

Most changes happen here. The modules, grouped by what they are for:

- **Graph and storage**: the data structure everything else reads.
  - `lib.rs`: `Graph` and `GraphBuilder`, plus the basic types: `Coord` (longitude and latitude as integers in 1e-7 degrees, "E7"), `Mode`, `VertexId`, `SegmentId`, `ArcId`, and the table `Limits` and `Capacity`.
  - `storage.rs`: writes and opens RR files (v4). `storage/old.rs` reads v1 to v3.
  - `table.rs`: `Table`, a fixed-width table on the heap, in a scratch file (while building) or in a mapped graph file. Everything else sees a slice.
  - `tags.rs`: `TagStore`, the interned tags of road classes and barriers, and the `FactsRef` view of one class.
  - `arrange.rs`: numbers vertices and segments by place, so that a search touches few pages.
- **Access and costing**: *access* decides which arcs and turns a mode may use; *costing* decides how long each takes and how much it weighs in the search.
  - `access.rs`: OSM access tags (`access::hierarchy`), barriers such as gates and kerbs, and `Tags::facts()`, the tags kept in the graph.
  - `condition.rs`: conditional tags (`access:conditional`, …) evaluated for one moment and one vehicle.
  - `profile.rs`: user profiles (schema 1 JSON) and their rules.
  - `turns.rs`: turn restrictions.
  - `policy.rs`: combines all of the above into `Policy`. Speeds, weights and preferences live here, such as bikes preferring cycleways (`bias`) or pedestrians preferring sidewalks (`walk_bias`).
- **Search**: finding the best path.
  - `spatial.rs`: snapping points to the nearest usable road (`detour`: what counts against a place across a road).
  - `spatial_index.rs`: the packed R-tree behind snapping. Only segment IDs and parent boxes are kept; a segment's own box is recomputed from its shape.
  - `search.rs`: the A\* route search, `Route` and `Cost`.
  - `cells.rs`: the priced ways through cells: working them out (`price_level`), using them (`leap`) and expanding them again (`retrace`).
  - `partition.rs`: cuts the network into nested cells with inertial flows.
  - `matrix.rs`: the many-target Dijkstra behind matrices and exports, and the search `State`.
- **Guidance and lane geometry**: describing a route that has already been found.
  - `guidance.rs`: turn-by-turn steps and lane hints.
  - `speed_limits.rs`: the posted limits along a car route. They come from the policy's resolved tags (`Access::limit`), never from the expected driving speed.
  - `section.rs`: street cross-sections from tags, kept in sync with rustile's parser.
  - `lanes.rs`: picks a lane for every traversal and draws the route inside it. `lanes/walk.rs` picks the side of the road a walk is on. `lanes/streets.rs` knows where rustile draws turn lanes and motorway entry and exit lanes, `lanes/divided.rs` where it moves carriageways apart at a median, and `lanes/joins.rs` which lane becomes which at a split or merge and how the drawn lanes get there.
- **Time-dependent data**: costs that change over time.
  - `live.rs`: live traffic, closures, turn delays and weather.
  - `predict.rs`: departure-time routing with typical speeds.
- **Multi-modal and export**
  - `trip.rs`: combined trips (drive, park, walk).
  - `export.rs`: CSV exports for external optimizers.
- **Tests**
  - Unit tests sit at the bottom of each module.
  - `tests.rs`: larger core tests, including an independent turn restriction interpreter used as a reference.

### `rustroute-osm`: from PBF to graph

- `build.rs`: the whole PBF → graph conversion, behind one function, `build(path, &BuildOptions)`. It runs four steps:
  1. **Read.** One pass over the PBF keeps routable ways (with their road class) and turn restriction relations, and writes every node and every way's node references into a sort.
  2. **Join nodes.** Sorting by node ID puts each node's coordinates right before the references to it. This attaches coordinates to every reference and shows which nodes are shared by several ways, which become vertices.
  3. **Segments.** A second sort puts the references back in way order. Each way is then cut into segments at its vertices, with the points in between kept as the segment's shape.
  4. **Restrictions.** `restriction.rs` matches each restriction relation to the segments it names.

  `BuildOptions` holds the memory budget for the two sorts (`--sort-mib`), the directory for temporary files, and `strict`, which fails the build if any input was missing or unresolved instead of only reporting it in the diagnostics.
- `spill.rs`: the external sort, spilling sorted chunks to disk when they exceed `--sort-mib`.
- `restriction.rs`: matches turn restriction relations to segments.
- `survey.rs`, `lib.rs`: element counts and surveys for the `inspect` command.

### `rustroute-cli`: the binary

- `main.rs`: the commands, defined with clap: `inspect`, `build`, `validate`, `route`, `matrix`, `export`, `live`, `trip`, `serve`, `openapi`.
- `route.rs`, `matrix.rs`, `trip.rs`, `live.rs`, `predict.rs`: one file per larger command.
- `serve/`: the HTTP server, on axum and tokio.
  - `mod.rs`: startup, the shared state, admission (`--workers` + `--queue` slots, 503 beyond), CORS, the live refresh and graceful shutdown.
  - `api.rs`: the endpoints (`/health`, `/route`, `/matrix`, `/trip`, `/live`, `/live/features`, `/live/feeds`, `/live/rollback`), the schema 1 error body, the API key check, and the OpenAPI document built with utoipa and utoipa-axum.
- `tests/`: integration tests that run the binary against a synthetic PBF in `tests/fixtures/`, generated by `generate.py`.

### Outside the crates

- **`viewer/`** is a TanStack Start app (TanStack Query, React Aria Components, MapLibre 6 through `@vis.gl/react-maplibre`).
  - `src/routes/index.tsx` is the page; it keeps its state in the URL, so a link reproduces a view.
  - `src/server/rustroute.server.ts` sends every request to a running `rustroute serve` over HTTP (`RUSTROUTE_SERVE=URL,...`, default `http://127.0.0.1:8091`; each server's `/health` names its graph) and writes review reports. It never runs the binary.
  - All settings are environment variables read when the server starts (`RUSTROUTE_SERVE`, `RUSTROUTE_PUBLIC_API`, `RUSTROUTE_TILES`, `RUSTROUTE_BASE`, `RUSTROUTE_SEARCH`, `RUSTROUTE_OUT`, `PORT`; listed at the top of `rustroute.server.ts` and in the README). The page gets the ones it needs from the `getConfig` server function. Never use `import.meta.env` or anything else that fixes a setting at build time: one image must work everywhere.
  - The point fields search addresses and name clicked points through [open-geocode](https://search.frozenbug.dev/openapi.json) (`RUSTROUTE_SEARCH`). The browser calls it directly with the SDK in `src/client/search/`, generated by hey-api from its OpenAPI document (`npm run gen:search`, config in `openapi-ts.config.ts`). The generated code is committed; never edit it by hand. `src/lib/geocode.ts` turns results into points, and `src/components/PointField.tsx` is the React Aria ComboBox. The URL keeps only coordinates, so links never depend on the geocoder.
  - `/out/<file>` serves JSON results from `data/out/`.
  - `src/routes/docs.tsx` renders the server's OpenAPI document with Scalar at `/docs`.
  - `shoot.mjs` takes Playwright screenshots (into `docs/screenshots/` by default).
  - `mise run viewer` serves it on `:8090` (start a server first); `mise run viewer:check` typechecks and builds it (not part of `mise run check`).
  - `Dockerfile` builds `quay.io/frozenbug/rustroute-viewer`. The production build uses Nitro (`nitro/vite` in `vite.config.ts`, as TanStack Start's hosting guide prescribes for Node), which writes a self-contained server to `.output/`; `npm start` runs it, and the image carries no `node_modules`. `.github/workflows/docker-viewer.yml` builds, tests and pushes it.
- **`docs/`**: `policies.md` (profiles and rules), `directions.md` (steps), `lanes.md` (lane choice), `live.md`, `prediction.md`, `trips.md`, `serve.md`, `optimizer.md`, `scale.md` (measured memory and time, and the limits for bigger extracts).
- **`schemas/`**: the schema 1 contracts for route, matrix and trip requests, errors, live feeds and typical speeds.
- **`bench/`**: `measure.py` times builds and routes and asserts basic sanity, `routing.py` measures route, matrix and load times and memory of a server and compares two runs, `astar_check.py` checks that A\* and Dijkstra agree, `export_check.py` checks exports against matrices.
- **`examples/`**: request files, `live/bucharest.json` (a sample feed), `predict/bucharest-typical.json` (typical speeds), `trip/old-town.json` (park and walk), `export/shortest.py` (an independent Dijkstra over an export) and `ortools/vrp.py` (`mise run example:ortools`).
- **`.github/workflows/`**: `ci.yml` runs `mise run check` and then `mise run smoke:monaco`; `docker.yml` builds the rustroute image and `docker-viewer.yml` the viewer image.

## Working on the code

### Making a change

1. Make the change, with a test next to the code where possible.
2. If it changes what is stored in the graph (access, barriers, facts, anything decided at build time), rebuild the Romania graph.
3. Look at the result in the viewer, before and after, on a few real places.
4. `mise run fmt`, then `mise run check`. Run `mise run smoke:monaco` when you touch the build, search, matrices or exports.
5. Update the matching `docs/` page (and the README if users see the change).
6. Commit when it works and the checks pass. Push only when asked.

### Code style

- **Lints are strict, and we fix them instead of silencing them.** Clippy `pedantic` is on for the whole workspace and CI fails on any warning. Also on: `unreachable_pub`, `missing_debug_implementations`, `unused_qualifications`, and `unsafe_op_in_unsafe_fn` is an error. Numeric casts and a few noisy lints are allowed in the root `Cargo.toml`. If an `#[allow]` (or `#[expect]`) is truly needed, add a comment saying why. When clippy says a function is too long, split out a helper whose name says what it decides (as `close_lanes` in `lanes.rs`).
- **Log with `tracing`, never print.** No `println!`, `eprintln!`, `dbg!` or `todo!`. Use structured fields: `info!(elapsed = ?t.elapsed(), "built graph")`. `RUST_LOG` sets the level (default `info`). Remove temporary debug output before committing.
- **Every `unsafe` block needs a `// SAFETY:` comment** explaining why it is sound.
- **Formatting** is `cargo fmt` (style edition 2024, width 100) and taplo for TOML. `mise run fmt` does both.
- **Keep APIs small.** Use `pub(crate)` for helpers shared within a crate; make things `pub` only when another crate needs them.
- **Comments explain why, not what.** Say what a thing is, why it exists, and what would go wrong otherwise. Always give units, in names and doc comments: `_mm` millimetres, `_ms` milliseconds, `_m` metres, km/h for speeds, E7 for coordinates. Constants get a doc comment, e.g. `/// A pedestrian on a road without a sidewalk walks this far inside its right edge.`
- **Integers for stored and searched values, floats for geometry.** Distances, durations and coordinates in the graph and search are integers, which keeps them compact and exact. Floats are fine for drawing and for lane costs, but write tie rules explicitly instead of relying on exact float equality.
- **Errors.** Library crates return typed errors (`RouteError`, `Rejection`, capacity errors naming the table that overflowed). `anyhow` is only for the CLI.
- **Dependencies.** Prefer the standard library and the crates already in use. A new crate goes in `[workspace.dependencies]` in the root `Cargo.toml`, with default features off unless needed, and must pass `cargo deny check` (allowed licenses are in `deny.toml`).

### Determinism

The same input must always give the same output:

- The same PBF and options must give the same graph file, whatever the number of threads or the sort budget. `smoke:monaco` checks this.
- The same graph and request must give the same route, steps and lanes.

So never let a result depend on hash-map iteration order, thread timing or an unstable sort of equal keys.

### Performance

- **Memory comes first.** The graph is a set of fixed-width tables, mapped from the file and only fast while its pages stay in memory. Romania has about 4 million arcs, Germany 55 million, the planet billions, so one extra byte per arc costs megabytes now and gigabytes later. Before adding data per arc or vertex, see if it can live per segment, per interned road class, in spare bits, or be read on demand from the shapes. `rustroute validate` shows how full each table is; read `docs/scale.md` before widening one.
- **The build streams.** It must stay within `--sort-mib` by spilling to disk, never by collecting everything in memory. (The budget covers the sort only, not the finished graph or queries.)
- **A query only pays for what it explores.** Never add a pass over the whole graph per request. Work that is the same for many requests belongs in `Policy`, which `serve` builds once and shares (`Prebuilt`).
- **Keep A\* admissible.** The potential assumes the fastest possible travel. So a preference must be a *penalty* on what is avoided (factor ≥ 1), never a *discount* on what is preferred. The bike's cycleway preference and the pedestrian's sidewalk preference work this way. Live data and predictions may only slow things down. `bench/astar_check.py` must show identical costs for A\* and Dijkstra.
- **Guidance and lanes may be slower per step, but must stay linear in route length.** They only run on the one found route. The lane Viterbi costs states × lanes², so keep the lane sets small.
- **Measure performance changes.** Build Romania and run `bench/routing.py` before and after: `--compare` puts both runs side by side and fails if any cost differs. Do not run anything else meanwhile, and write notable numbers in the commit message or `docs/scale.md`. For reference, on the 32-thread development machine:

  | | Time | Memory |
  |---|---|---|
  | Romania build | about 14 s | about 1.2 GB peak |
  | CLI route, including opening the graph | 0.02–0.1 s | about 0.13 GB |
  | Warm `serve` car route, 2–5 km / 80–150 km / 500–800 km | 1 / 5 / 10 ms | |
  | Warm `serve` car matrix, 10×10 / 100×100 stops in a city | 3 / 42 ms | |

### Routing rules that must hold

- **Turn restrictions are hard rules. Lane arrows are hints.** `turn:lanes` is often wrong in OSM, so it only adds cost to a lane choice and produces lane hints. If a lane arrow contradicts a legal turn on the route, guidance reports `lane_conflict`; the route never changes because of it.
- **Access is read from the most specific tag to the least.** For cars: `motorcar`, then `motor_vehicle`, `vehicle`, `access` (`access::hierarchy`). The `*:lanes` variants follow the same order.
- **Barriers are decided at build time.** For example a kerb never blocks pedestrians, blocks bikes only when raised, and lets cars pass only when flush or lowered.
- **Live data and predictions can only close roads or slow them down.** They never open a road or make it faster.
- **Guidance and lanes never change the route.**

### Commits and docs

- Commit subjects are one plain sentence describing the change in behaviour, e.g. `Keep cars out of lanes closed by per-lane access tags`. Add the milestone in parentheses if there is one, e.g. `(M9)`. Details and numbers go in the body.
- In the README, `docs/` and plan files, write each paragraph on one line (no hard wrapping).

## Testing and checking

```sh
mise run check          # formatting, taplo, clippy -D warnings, cargo deny, all tests (CI)
mise run smoke:monaco   # builds Monaco with different threads and sort budgets and compares them, routes in all modes,
                        # checks exports against matrices and A* against Dijkstra (CI)
mise run fmt            # format Rust and TOML
mise run fix            # apply clippy's fixes, then format
mise run bench:romania  # time the build and three Bucharest routes
mise run bench:routing  # time routes, matrices and load on a Romania server (see bench/routing.py to compare two versions)
mise run serve:romania  # the HTTP server on :8091 with live data (serve:monaco for the small extract)
mise run viewer         # the viewer on :8090, answering from that server
```

- **Unit tests** live next to the code. **Integration tests** in `crates/rustroute-cli/tests/` run the real binary on the synthetic PBF, so ordinary tests need no downloads. Regenerate that PBF with `python3 crates/rustroute-cli/tests/fixtures/generate.py`.
- **Reference implementations stay separate.** Some tests compare the optimised code with a deliberately simple second implementation: the turn restriction interpreter in `tests.rs`, the 100 ms path walker for predictions, `examples/export/shortest.py`. Never let these share logic with the code they check, or they stop catching bugs.
- **Rebuild the graph after build-time changes.** Anything in access, barriers, `facts()` or the build itself only shows up in a newly built graph.
- **Look at it.** Lane and drawing changes must be checked in the viewer on several junctions and roundabouts, before and after. `viewer/shoot.mjs` can take the screenshots.

### Fixing a review report

1. Read the report in `data/out/reports/`: the note says what is wrong, the flagged arcs give the OSM ways, the lane choice and the steps at that spot, and the PNG shows the map.
2. Check the tags of the ways involved. If the data is in doubt, look the way up on openstreetmap.org: the problem is sometimes a tag rustroute ignores (for example `bus:lanes` was once dropped by `facts()`).
3. Reproduce the request, fix the code, and look at the result in the viewer.
4. Re-run the routes from earlier reports to make sure nothing else got worse.

## Detailed notes by area

Read the section for the part you are changing.

### Graph and storage

- Vertices are numbered by place, and segments by the vertex they start from. Never read meaning into the order of IDs: look up OSM IDs through `node_order` and `way_order`, and break ties between roads by way and position (`Policy::origin`), not by segment ID.
- The build sorts node references by node, then way, then position in the way. Turn restriction resolution relies on the resulting segments being grouped in ascending way ID order. Keep the original inclusive reference positions.
- A segment's two arcs have IDs `2 * segment + reverse`. An all-zero speed row means that arc does not exist. Speeds are km/h for every mode. RR rows only say which arcs *could* exist; always ask `Graph::policy` for actual access, speeds and profile rules. Source stations always increase in OSM reference order.
- RR v4 is little endian: a page listing the sections, then each table as it is in memory, starting on a page of its own, with a CRC32 each. `open` checks only the first page and the small sections it decodes, so damage to a table shows up only in `Graph::verify` (`rustroute validate`). Row types are `Pod`: any bit pattern is a valid row, and `verify` checks that references stay inside their tables. Bump the version when a row or the meaning of a section changes. Never reuse a section number.
- The file also holds results of the built-in rules (connected roads, the A* bounds). `Graph::default_rules` is a fingerprint of those rules, and an older graph falls back to working them out. Add any new constant that changes what a default policy allows or costs to that fingerprint.
- Keep the v2 and v3 readers working, and the v1 reader for static routes. Keep publication atomic: a running server keeps the old file mapped, so a graph must be replaced by rename and never written in place. Because publication writes a temporary file next to the target, `-o /dev/null` fails; write to a real directory.
- `TagStore` keeps every `(key, value)` pair once, in tables that can be mapped. Code reads tags through `FactsRef`, a small copyable view; `Facts` is the owned form for building and tests.
- Never use rayon inside a `OnceLock` initialiser on the shared pool. The worker that initialises steals other jobs while it waits, and one of those can wait for the same lock forever. `Graph::index` builds on a pool of its own for this reason.
- `GraphBuilder::with_limits` lowers table capacities for tests. A capacity error must name the table that overflowed. `validate` reports `capacity`. Read `docs/scale.md` before changing table widths.

### Search, matrices and exports

- A search state holds the incoming arc, the longest active turn restriction prefix and the destination-access phase. Minimise weight, then duration, then distance. Suffix links keep overlapping restrictions correct.
- Routes, matrices and exports all go through `Policy::transition`. Matrices use `Policy::explore` with many targets. Keep a single search implementation so matrix cells equal routes.
- Routes run A\* (`search.rs`, `Potential`). The potential uses the policy's top speed, the profile's largest speed factor and smallest weight factor. The bike's facility bias, the car's main road bias and the pedestrian's walk bias (`policy.rs`, `bias`, `car_bias`, `walk_bias`) must never go below 1. Matrices have no potential.
- Turn times, lights and stop signs are charged in `Policy::junction_delay`, for cars only. They depend on the incoming arc, so `merge_arrivals` must stay off for cars. Lights that follow another within 70 m are free; `Graph::find_repeated_lights` lists them on open, because a query cannot look back along a one-way road.
- Leaps must never change a cost. A search leaps over a cell only if none of the places it looks for lies in it (`Policy::opened`), nor a destination-only area of such a place, nor anything live data changed (`changed_cells`). The prices are worked out through `Policy::transition` with `default_policy`, and a policy leaps only if it is built from the same (`Policy::leaps`). If you change what a default policy allows or costs, the fingerprint must notice: see `Graph::default_rules` and `RULES`.
- A new rule that makes a transition depend on more than the incoming arc and the restriction history breaks the stored prices, because `Crossing` holds nothing else. `leaping_over_cells_costs_the_same_as_following_every_road` compares both searches on random networks; extend its `town` when you add a kind of rule. `--search dijkstra` turns leaps off too, so `astar_check.py` makes the same comparison on real graphs.
- Every search takes a `Cancel` (a deadline, a flag and a memory limit shared by all searches of a server) and checks it every 4,096 settled states.
- Keep the schema 1 contracts in `schemas/` in line with the CLI and the integration tests.

- Ferries are ways with `route=ferry` and no `highway`. Their speed depends on the length of the way, which is known only after the node join, so `build.rs` gives them a class of their own then, with the made-up tags `ferry:kph` and `ferry:wait_min` (`Tags::crossing`). The wait is charged on the arc that leaves a port (`Policy::boarding`), never by the arc before it, so that `merge_arrivals` and the stored prices stay right.
- A ferry can be faster than any road of a mode. Its weight factor (`Tags::ferry_bias`) hides that from the A* potential, except in departure-time searches, which use `Bounds::ferry_kph`. `a_faster_ferry_that_leaves_the_other_way_is_found` guards both; the random networks in `cells.rs` do not, because their potential is always weak.

### Guidance

- `guidance.rs` replays the route's exact states through `Policy::transition`, so it knows which turns were legal at each junction. It never changes the route.
- Names, refs, lane and destination tags reach guidance only through `Tags::facts()`.
- Roundabout exits are counted in the direction of traffic. For a pedestrian walking round against traffic, the exit number in the step text may not match what they see.

### Cross-sections and lanes

- `section.rs` mirrors rustile's `CrossSection::read`; `section-vectors.json` holds expected results produced by rustile itself. Change both parsers together and regenerate the vectors.
- `lanes/divided.rs` mirrors rustile's `divided.rs`, and `lanes/joins.rs` mirrors `shares`, `continuation` and the trims in its `junction.rs`. Change them together. rustile also reads `type=connectivity` relations, which the graph does not keep. The graph cuts ways at footways, so both work on whole roads (`Road` in `divided.rs`), not on segments. At a wide split or on a ring rustile paints the lines of two branches over each other, so a route crosses some lines without changing lanes.
- `lanes/streets.rs` mirrors rustile's `lanes.rs`: which ways move sideways beside a turn lane (`shift`) and the lanes added at motorway slip roads (`extras`). Change both together. To compare them, write both sets of shifts for Romania to files: 600 of the 601 ways rustile shifts agree and the last is not in the routing graph; one more is shifted only here, because it meets its neighbour at almost exactly the 35° limit for "straight on".
- The graph lists only the arcs that leave a vertex, so a one-way road that arrives there is missing from `outgoing`. `Streets::ends` finds every road through the spatial index.
- `lanes.rs` picks one strip per traversal with a Viterbi pass (`lane_path`). Everything is a cost, never a permission: lanes whose arrows don't fit the turn, lanes closed by per-lane access tags (`access:lanes`, `motor_vehicle:lanes`, …), lane changes, late changes before a junction, extra lanes, and keeping right where a lane is picked. Per-lane lists are indexed over the travel lanes in the direction of travel. The cost values and their reasons are in `docs/lanes.md`; keep it updated.
- For walking, `lanes/walk.rs` finds the sidewalk (or road edge) on each side (`strips`) and picks a side per traversal (`sides`): the side the requested points are on, with as few road crossings as possible. On a roundabout, the outside is worked out from which way the path turns, so it works in both left- and right-hand traffic countries.

### Live data and departure times

- `live.rs` matches observations by OSM way and node IDs and compiles them per query into a sparse `Live` for one revision and one moment. It is applied only in `Policy::movement`. To publish a revision, write it completely, then replace `CURRENT`.
- `predict.rs` answers `depart_at` with earliest-arrival search. Every arc's arrival time must never get earlier when you leave later (FIFO): speeds are integrated over time bands, closures stay closed once started, and turn delays use their FIFO envelope. Its reference test walks every path in 100 ms steps; keep it independent of `Prediction`. Departure-time searches use duration as weight, and `Policy::with_prediction` cannot be combined with `with_live`.

### Trips and the server

- `trip.rs` prices every transfer point with one matrix per leg, then routes the best one. The routed legs must equal the priced cells. Bike pushing lives in `Policy::movement` and charges the dismount penalty only when the previous arc was ridden.
- `serve/mod.rs` shares prebuilt default policies per live revision (`Prebuilt`) and rebuilds them only when the live data changes. Requests with their own profile or context build their own policy. Each request holds one `Arc<Prebuilt>`, so a refresh never changes a request in flight.
- Searches are CPU-bound: run them through `search` in `serve/api.rs`, which takes a worker permit and uses tokio's blocking pool. Never run a search or store I/O on an async thread.
- Handlers read and parse bodies themselves (`read_json`), so every failure, including a body over the limit, answers with the schema 1 error body. Keep that for new endpoints.
- Live writes (`POST /live/feeds`, `/live/rollback`) need `RUSTROUTE_API_KEY`; without it they answer 403. They serialise on `live_writes` and recompile before answering, so the next request sees the new revision.

### OpenAPI

- The document is generated from the code: handlers carry `#[utoipa::path]`, and every request and response type derives `utoipa::ToSchema`. In `rustroute-core` the derive sits behind the `openapi` feature (`#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]`), which the CLI turns on. Add it to any new type that appears in a request or response.
- Component names must be unique: give generic names an alias (`#[schema(as = RouteRequest)]`, `#[cfg_attr(feature = "openapi", schema(as = ObservationDirection))]`).
- Doc comments become the descriptions; on handlers the first line is the short title shown in the sidebar. Keep request examples in `request_body(..., example = ...)` working against Romania.
- `rustroute openapi` prints the document; `tests/serve.rs` checks that every endpoint is in it.

## Working with rustile

- The viewer's map is rustile's street tiles (`rustile build --streets`). If the **map** draws lanes wrongly (for example bus lanes that should continue through junctions), fix it in rustile's `rustile-streets`. If the **route** picks the wrong lane, fix it here.
- The map lives in [reroute-styles](https://github.com/frozenbug-dev/reroute-styles): the Martin configuration, styles, sprites and the build with the published rustile image (`quay.io/frozenbug/rustile`, built from rustile's `master`). A street change in rustile reaches the map once it is merged to `master` and its Docker workflow has published the image; then run `mise run build` there, which pulls the latest image first.
- rustile's default branch is `master`, but street work may be on another branch. Check which branch is checked out before committing there, and follow rustile's own AGENTS.md.
