# AGENTS.md

Guidance for coding agents (and humans) working on rustroute. The README is for users; this file is for whoever changes the code. Open work is tracked in local, git-ignored plan files under `.agents/plans/`. They may be missing in a fresh clone.

## What rustroute is

A single Rust binary for routing on OpenStreetMap data. It complements [rustile](../rustile) (OSM PBF → vector tiles): rustile draws the map, rustroute finds the way across it and draws the route in its lane on rustile's street geometry. The two share conventions (workspace layout, lints, tooling, cross-section parsing) so code and habits carry over.

Priorities, in order:

1. throughput and predictable memory, up to the planet;
2. correct routing semantics from OSM tags (access, oneway, turn restrictions);
3. guidance a driver, rider or walker can follow (steps, lanes, drawing), which never changes the route itself.

## Codebase structure

Cargo workspace, edition 2024, MSRV 1.90 (`rust-version`), `publish = false` everywhere. Shared dependencies are declared once in the root `Cargo.toml` under `[workspace.dependencies]`; crates use `dep.workspace = true`.

| Crate | Role | Key files |
|---|---|---|
| `rustroute-core` | The graph and everything that reads it | `lib.rs` (`Graph`, `GraphBuilder`, `Coord` in E7, `Mode`, ids, `Limits`, `Capacity`), `storage.rs` (RR v1/v2 files), `access.rs` (OSM access hierarchy, `Facts`, barriers), `profile.rs` (car, bike, walk profiles), `policy.rs` (`Policy`: access, speeds, weights, `transition`, `movement`, `explore`), `condition.rs` (conditional tags, `TripContext`), `turns.rs` (restrictions), `search.rs` (A*, `Route`, `Cost`), `matrix.rs` (many-target Dijkstra, `State`), `spatial.rs` (snapping), `guidance.rs` (steps), `section.rs` (rustile cross-sections), `lanes.rs` (lane choice and drawing), `live.rs`, `predict.rs`, `trip.rs`, `export.rs`, `tests.rs` |
| `rustroute-osm` | PBF to graph | `build.rs` (passes and `BuildOptions`), `spill.rs` (external sort), `restriction.rs`, `survey.rs`, `lib.rs` (`count`) |
| `rustroute-cli` | The `rustroute` binary (clap): `inspect`, `build`, `validate`, `route`, `matrix`, `export`, `live`, `trip`, `serve` (std-only HTTP) | `main.rs`, `route.rs`, `matrix.rs`, `trip.rs`, `live.rs`, `predict.rs`, `serve.rs`. Synthetic PBF under `tests/fixtures/` |

Outside `crates/`:

- `viewer/`: a TanStack Start app (TanStack Query, React Aria Components, MapLibre 6 through `@vis.gl/react-maplibre`). `src/server/rustroute.server.ts` shells out to the release binary or forwards to `rustroute serve` (`RUSTROUTE_SERVE=NAME=URL,...`) and writes review reports to `data/out/reports/`; `src/routes/index.tsx` is the page and keeps its state in search params; `/out/<file>` serves JSON results from `data/out/`. `shoot.mjs` takes Playwright screenshots into `docs/screenshots/`. `mise run viewer` serves it on `:8090`; `mise run viewer:check` typechecks and builds it (not part of `mise run check`). A review report (`schema: rustroute-review/1`) holds the request, the flagged arcs with their OSM ways, lane choices and steps, dropped points, notes and the full route JSON, plus a PNG of the map.
- `compose.yaml`: Martin serving `../rustile` street tiles, styles and sprites on `:3001` for the viewer's `rustile` base.
- `docs/`: one page per feature (`policies.md`, `directions.md`, `lanes.md`, `live.md`, `prediction.md`, `trips.md`, `serve.md`, `optimizer.md`, `scale.md`). Update the page with the behaviour.
- `schemas/`: JSON Schema contracts (schema 1) for route, matrix, trip and error documents, live feeds and typical speeds.
- `bench/`: `measure.py` (build and route timings, smoke assertions), `astar_check.py` (A* against Dijkstra), `export_check.py` (exports against matrices).
- `examples/`: request files, `live/bucharest.json` (a sample feed), `predict/bucharest-typical.json` (typical speeds), `trip/old-town.json` (park and walk), `export/shortest.py` (independent Dijkstra over an evaluated export) and `ortools/vrp.py` (`mise run example:ortools`).
- `.github/workflows/`: `ci.yml` (`mise run check`, then `mise run smoke:monaco`), `docker.yml` (the image).
- `data/`: git-ignored. Holds `in/` (downloads) and `out/` (graphs, results, reports).

### How a request flows

```mermaid
flowchart TD
    pbf[(OSM PBF)] --> build["rustroute-osm build: survey, extract ways and nodes,<br/>external sort by node, segments, restrictions"]
    build --> rr[("RR v2 graph file<br/>written to a temp file, then renamed")]
    rr --> graph["Graph (fixed-width tables in memory)"]
    req["Request: points, mode, profile, context,<br/>live revision, depart_at"] --> policy
    graph --> policy["Policy: access, speeds, weights, turn rules,<br/>live and predicted speeds"]
    policy --> snap["Snap points (spatial.rs)"]
    snap --> search["A* over State (arc, restriction prefix, phase)<br/>Policy::transition for every step"]
    search --> route["Route: traversals, cost, geometry"]
    route --> guidance["guidance.rs: steps (replays transitions)"]
    route --> lanes["lanes.rs: lane per traversal (Viterbi), drawn geometry"]
```

Matrices and exports share `Policy::transition` and `Policy::explore`, so a matrix cell always equals the route between the same points.

## Rules

### Code

- **Lints are strict.** Clippy `pedantic` is on workspace-wide and CI runs `-D warnings`. Numeric casts and a few noisy pedantic lints are allowed in the root `Cargo.toml`. Also enforced: `unreachable_pub`, `missing_debug_implementations`, `unused_qualifications`, `unsafe_op_in_unsafe_fn = deny`.
- **Fix lints rather than `#[allow]` them.** If an `allow` (or better, `#[expect]`) is unavoidable, justify it with a comment. `too_many_lines` means split the function: extract a helper with a name that says what it decides (see `close_lanes`, `walk_sides` in `lanes.rs`).
- **No `println!`/`eprintln!`/`dbg!`/`todo!`.** Log with `tracing`, with structured fields (`info!(elapsed = ?t.elapsed(), ...)`). `RUST_LOG` controls the level (default `info`). Temporary debug prints must be gone before committing; grep for them.
- `unsafe` needs a `// SAFETY:` comment.
- **Formatting:** `rustfmt.toml` sets style edition 2024 and max width 100. TOML is formatted with taplo. Run `mise run fmt` before `mise run check`.
- **Visibility:** keep crate APIs small. Use `pub(crate)` for helpers shared inside a crate (e.g. `access::hierarchy`); widen only when another crate needs it.
- **Comments say what something is and why**, in plain sentences, not what the code does. State units everywhere: millimetres (`_mm`), milliseconds (`_ms`), metres (`_m`), km/h, E7 degrees. Named constants carry a doc comment with their meaning and unit (`/// A pedestrian on a road without a sidewalk walks this far inside its right edge.`).
- **Integers on the hot path.** Distances are `u32`/`u64` millimetres, durations milliseconds, coordinates E7 `i32`. Use floats for geometry and costs that are not persisted, and never compare float costs for exact equality where ties matter; keep tie rules explicit.
- **Errors:** library crates return typed errors (`RouteError`, `Rejection`, capacity errors that name the table). `anyhow` stays in the CLI.
- **Dependencies:** add them to `[workspace.dependencies]`, turn off default features you don't need and keep `cargo deny check` green (licenses in `deny.toml`). Prefer the standard library; `serve` is std-only on purpose.

### Determinism

- The same PBF and settings must produce the same graph file regardless of thread count and sort budget. `smoke:monaco` builds with one and four threads and different budgets and compares them.
- The same graph and request must produce the same route, steps and lanes. Never let results depend on hash-map iteration order, thread scheduling or an unstable sort of equal keys. Searches break ties by weight, then duration, then distance.

### Performance

- **Memory is the first budget.** The graph lives in memory in fixed-width tables (see `docs/scale.md`). A new per-arc or per-vertex field multiplies by tens of millions on a country and by billions on the planet: prefer per-segment or per-class data (road classes are interned), bit-packing and on-demand reads from the shape table. Check `rustroute validate` for table use against capacity before widening a table.
- **The build is a streaming external sort.** Keep it bounded by `--sort-mib`; spill instead of collecting. The sort budget excludes the graph and per-query memory.
- **Per-query work is proportional to what the search settles.** Don't add per-request passes over the whole graph. Cache what a request needs in `Policy` (built once per profile, shared through `Prebuilt` in `serve`), not in the search loop.
- **Keep A* admissible.** Every weight factor must be ≥ 1 relative to the potential's assumptions (top speed, largest speed factor, smallest weight factor). Express preferences as penalties on what is avoided, not discounts on what is preferred (the bike facility bias and walk bias both follow this). Live data and predictions may only add cost.
- **Guidance and lanes run after the search** on one route, so they may be more expensive per traversal, but they must stay linear in route length (the lane Viterbi is states × lanes²; keep lane sets small).
- **Measure performance changes.** Build Romania and time routes before and after (wall time and peak RSS), check that routes are unchanged unless meant to change, and record notable numbers in the commit message or `docs/scale.md`. Reference points on the 32-thread dev host: Romania builds in about 10 s at about 0.9 GB peak; a cold CLI route takes 1.3–1.4 s (graph load); a warm `serve` route takes 5–12 ms in a city and about 45–55 ms for 65 km with steps and lanes.

### Routing semantics

- Access comes from OSM tags through `access.rs` (`hierarchy` lists the keys from most to least specific per mode, e.g. `motorcar`, `motor_vehicle`, `vehicle`, `access` for cars; the `*:lanes` variants follow the same order). Barriers are node pass rules computed at build time.
- Turn restrictions are hard. Lane arrows (`turn:lanes`) are soft costs and hints, never permissions: a wrong arrow yields `lane_conflict` in guidance, never a different route.
- Tags reach guidance and lanes through `Tags::facts()`. A tag that `facts()` drops is invisible later; adding a root there (as with `bus`/`psv`) needs a graph rebuild.
- Lane conventions follow Romanian practice: lanes are counted from the right (lane 1 is the rightmost), keep right where a lane is picked, hold the same lane across junctions and roundabouts unless the route needs a change, and change late rather than early on ties. Pedestrians keep to the sidewalk, or the road edge, and walk round the outside of roundabouts. `docs/lanes.md` lists the cost terms; update it with them.

### Commits and docs

- Commit when the work works and `mise run check` passes. Push only when asked.
- Commit subjects are one plain sentence describing the change in behaviour (`Keep cars out of lanes closed by per-lane access tags`). Add the milestone in parentheses when there is one, e.g. `(M9)`. The body holds the details, with numbers when relevant.
- In the README, docs and plan files, each paragraph goes on one line (no hard wrapping).
- Behaviour changes update the matching `docs/` page and, if user-visible, the README.

## Testing

```sh
mise run check          # fmt check, taplo, clippy -D warnings, cargo deny, cargo test --workspace (what CI runs)
mise run smoke:monaco   # spilled and in-memory builds, all modes, exports against matrices, A* against Dijkstra
mise run fmt            # format Rust and TOML
mise run fix            # clippy --fix, then fmt
```

- **Unit tests** live next to the code (`#[cfg(test)]`), plus `rustroute-core/src/tests.rs` (the exhaustive restriction interpreter, kept independent of the compiled rules) and CLI integration tests on the synthetic PBF. Ordinary workspace tests need no real extracts.
- **Oracles stay independent.** The restriction interpreter, the `predict.rs` 100 ms path walker and `export/shortest.py` exist to catch the optimised code; never make them share its logic.
- **Real data.** Romania (`mise run data:romania`) is the working extract. Rebuild the graph after changing anything that is baked in at build time (access, barriers, `facts()`, profiles' build-time rules):

  ```sh
  target/release/rustroute build data/in/romania.osm.pbf -o data/out/romania.rr --sort-mib 512
  ```

- **Look at it.** Run `mise run viewer` and `docker compose up -d martin`, then open `http://127.0.0.1:8090/?graph=romania&mode=car&a=LON,LAT&b=LON,LAT`. Lane and drawing changes should be checked visually on a few junctions and roundabouts, before and after; `viewer/shoot.mjs` takes the screenshots.
- **Review reports.** Users flag bad routes in the viewer; reports land in `data/out/reports/*.json`. Work from a report by reading its notes and flagged arcs (OSM ways, lane choices, steps), reproduce the request, fix it, then re-run the earlier reports' routes to check for regressions. When tag data is in doubt, check the way on OSM.

## Implementation notes

- The build sorts occurrences by node, then way and reference index. Restriction resolution relies on the resulting segments being grouped in ascending way ID order. Keep the original inclusive reference positions.
- Segment IDs encode the two possible directed arc IDs as `2 * segment + reverse`. An all-zero speed row means the arc is absent. Speeds are km/h for car, bike and walk. RR v2 rows encode potential adjacency. Use `Graph::policy` to resolve actual access, speeds and profile rules. Source stations always increase with OSM reference order.
- Search state includes the incoming arc, the longest active restriction prefix and the destination-access phase. Minimize weight, then duration and distance. Suffix links preserve overlapping obligations. Keep the exhaustive interpreter in the core tests independent of the compiled rules.
- RR v2 is little endian with a CRC32 trailer. Keep the v1 reader for static routes. Keep publication atomic, validate input before indexing and bump the format version for incompatible changes. Write to a real directory: atomic publication renames a temp file next to the target, so `-o /dev/null` fails.
- Keep schema 1 contracts in `schemas/` aligned with the route and matrix CLI and the integration tests.
- Route, matrix and export all go through `Policy::transition`. The matrix runs `Policy::explore` with many targets; keep a single search implementation so matrix cells equal routes.
- Live data (`live.rs`) is matched by OSM way and node ids, compiled per query into a sparse `Live` for one revision and instant, and applied only in `Policy::movement`. It may close movements or lower speeds, never grant access or raise speed. Keep publication atomic: write the complete revision, then replace `CURRENT`.
- `trip.rs` prices every transfer with one matrix per leg, then routes the winner; the legs must equal the priced cells. Bike push lives in `Policy::movement` and charges its dismount penalty only when the previous arc was ridden.
- `section.rs` mirrors rustile's `CrossSection::read`; `section-vectors.json` holds expectations produced by rustile itself. Change both parsers together and regenerate the vectors.
- `lanes.rs` chooses strips on a fixed route with a Viterbi over traversals (`Policy::lane_path`): lane arrows, closed lanes (`access:lanes` and friends), changes, late changes and keep-right are costs, never permissions. Lane lists are indexed over travel lanes in the direction of travel. Walks pick the sidewalk or road edge per side (`walk_sides`), and on rings the outer side comes from the signed turn of the ring pass, so it works for both driving sides.
- Guidance (`guidance.rs`) replays the route's states through `Policy::transition` for junction legality. It never changes the route. `turn:lanes` only produces lane hints: a lane arrow that contradicts a legal routed turn yields `lane_conflict`, never a different route. Name, ref, lane and destination tags reach guidance through `Tags::facts()`.
- Routes run A* (`search.rs`, `Potential`). The potential must stay admissible: it uses the policy's top speed, the profile's largest speed factor and smallest weight factor, and live data may only add cost. The bike's facility bias and the walk bias (`policy.rs`, `bias`, `walk_bias`) must never go below 1 for the same reason. `bench/astar_check.py` must report identical costs. Matrices stay on Dijkstra. Searches take a `Cancel` (deadline and flag) and check it every 4,096 settled states.
- `serve.rs` shares prebuilt default policies per live snapshot (`Prebuilt`) and rebuilds them only when the live report changes. Requests with a profile or context build their own. Each request pins one `Arc<Prebuilt>`, so a refresh never changes a running request.
- `predict.rs` answers `depart_at` by earliest arrival. Every arc's arrival function must stay FIFO: integrate speeds over time bands, keep closures closed once started, give turn delays their FIFO envelope and only ever lower speeds (A* stays admissible). The core oracle test walks every path in 100 ms steps; keep it independent of `Prediction`. Departure-time searches set weight to duration, and `Policy::with_prediction` excludes a snapshot `with_live`.
- `GraphBuilder::with_limits` lowers table capacities for tests; capacity errors must name the table. `validate` reports `capacity`. See `docs/scale.md` before changing table widths.
- Use `python3 crates/rustroute-cli/tests/fixtures/generate.py` to regenerate the synthetic PBF.

## Working with rustile

- rustile's street tiles (`rustile build --streets`) are the base the viewer draws on. A change to how lanes or strips look (for example bus lanes carried through junctions) belongs in rustile's `rustile-streets`; a change to which strip a route uses belongs here.
- Rebuild the street tiles into a new file, swap it into `../rustile/data/out/streets.mbtiles` and run `docker compose restart martin`.
- rustile's default branch is `master`, but its streets work lives on its own branch; check which branch is checked out before committing there, and follow rustile's AGENTS.md.
