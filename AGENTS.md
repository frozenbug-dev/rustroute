# AGENTS.md

Guidance for coding agents (and humans) working on rustroute. The README is for users; this file is for whoever changes the code. Open work is tracked in local, git-ignored plan files under `.agents/plans/`. They may be missing in a fresh clone.

## What rustroute is

A single Rust binary for routing on OpenStreetMap data. It complements [rustile](../rustile) (OSM PBF → vector tiles): rustile draws the map, rustroute finds the way across it. The two share conventions (workspace layout, lints, tooling) so code and habits carry over.

Priorities, in order:

1. throughput and predictable memory, up to the planet;
2. correct routing semantics from OSM tags (access, oneway, turn restrictions).

## Codebase structure

Cargo workspace, edition 2024, MSRV 1.90 (`rust-version`), `publish = false` everywhere. Shared dependencies are declared once in the root `Cargo.toml` under `[workspace.dependencies]`; crates use `dep.workspace = true`.

| Crate | Role |
|---|---|
| `rustroute-core` | Directed graph builder, E7 coordinates, RR storage, OSM access, profiles, snapping, turn restrictions, snapshot Dijkstra, many-target matrices, the public `State`/successor API, CSV exports, turn-by-turn guidance, live snapshots, rustile-compatible cross-sections, lane selection and combined trips |
| `rustroute-osm` | PBF inspection and survey, road class interning, external sort, graph and restriction extraction |
| `rustroute-cli` | The `rustroute` binary (clap) with `inspect`, `build`, `validate`, `route`, `matrix`, `export`, `live`, `trip` and `serve` (std-only HTTP). Synthetic PBF under `tests/fixtures/` |

Outside `crates/`:

- `viewer/`: a TanStack Start app (TanStack Query, React Aria Components, MapLibre 6 through `@vis.gl/react-maplibre`). `src/server/rustroute.server.ts` shells out to the release binary or forwards to `rustroute serve` (`RUSTROUTE_SERVE=NAME=URL,...`) and writes review reports to `data/out/reports/`; `src/routes/index.tsx` is the page and keeps its state in search params; `/out/<file>` serves JSON results from `data/out/`. `shoot.mjs` takes Playwright screenshots into `docs/screenshots/`. `mise run viewer` serves it on `:8090`; `mise run viewer:check` typechecks and builds it (not part of `mise run check`). A review report (`schema: rustroute-review/1`) holds the request, the flagged arcs with their OSM ways, lane choices and steps, dropped points, notes and the full route JSON, plus a PNG of the map.
- `compose.yaml`: Martin serving `../rustile` street tiles, styles and sprites on `:3001` for the viewer's `rustile` base.
- `examples/`: request files, `live/bucharest.json` (a sample feed), `predict/bucharest-typical.json` (typical speeds), `trip/old-town.json` (park and walk), `export/shortest.py` (independent Dijkstra over an evaluated export) and `ortools/vrp.py` (`mise run example:ortools`).
- `.github/workflows/`: `ci.yml` (`mise run check`), `docker.yml` (the image).
- `data/`: git-ignored. Holds `in/` (downloads) and `out/`.

## Tooling

Tools are managed through mise (`mise.toml`).

- `mise run check`: fmt check, taplo, clippy with `-D warnings`, `cargo deny`, tests. CI runs this.
- `mise run fmt` / `mise run fix`: format, or auto-fix clippy lints then format.
- `mise run data:monaco`: the small extract for quick runs; `mise run inspect:monaco` to try it.
- `mise run smoke:monaco` compares one-thread and four-thread builds with different sort budgets and runs all modes. CI runs it after the workspace checks.
- `mise run bench:romania` runs the CLI benchmark. Use `bench/measure.py` with an existing file to avoid downloading it again.

## Implementation notes

- The build sorts occurrences by node, then way and reference index. Restriction resolution relies on the resulting segments being grouped in ascending way ID order. Keep the original inclusive reference positions.
- Segment IDs encode the two possible directed arc IDs as `2 * segment + reverse`. An all-zero speed row means the arc is absent. Speeds are km/h for car, bike and walk. RR v2 rows encode potential adjacency. Use `Graph::policy` to resolve actual access, speeds and profile rules. Source stations always increase with OSM reference order.
- Search state includes the incoming arc, the longest active restriction prefix and the destination-access phase. Minimize weight, then duration and distance. Suffix links preserve overlapping obligations. Keep the exhaustive interpreter in the core tests independent of the compiled rules.
- RR v2 is little endian with a CRC32 trailer. Keep the v1 reader for static routes. Keep publication atomic, validate input before indexing and bump the format version for incompatible changes. The sort budget excludes the graph and per-query memory.
- Keep schema 1 contracts in `schemas/` aligned with the route and matrix CLI and the integration tests.
- Route, matrix and export all go through `Policy::transition`. The matrix runs `Policy::explore` with many targets; keep a single search implementation so matrix cells equal routes.
- Live data (`live.rs`) is matched by OSM way and node ids, compiled per query into a sparse `Live` for one revision and instant, and applied only in `Policy::movement`. It may close movements or lower speeds, never grant access or raise speed. Keep publication atomic: write the complete revision, then replace `CURRENT`.
- `trip.rs` prices every transfer with one matrix per leg, then routes the winner; the legs must equal the priced cells. Bike push lives in `Policy::movement` and charges its dismount penalty only when the previous arc was ridden.
- `section.rs` mirrors rustile's `CrossSection::read`; `section-vectors.json` holds expectations produced by rustile itself. Change both parsers together and regenerate the vectors. `lanes.rs` chooses strips on a fixed route: lane arrows are soft costs, never permissions.
- Guidance (`guidance.rs`) replays the route's states through `Policy::transition` for junction legality. It never changes the route. `turn:lanes` only produces lane hints: a lane arrow that contradicts a legal routed turn yields `lane_conflict`, never a different route. Name, ref, lane and destination tags reach guidance through `Tags::facts()`.
- Routes run A* (`search.rs`, `Potential`). The potential must stay admissible: it uses the policy's top speed, the profile's largest speed factor and smallest weight factor, and live data may only add cost. The bike's base facility bias (`policy.rs`, `bias`) must never go below 1 for the same reason. `bench/astar_check.py` must report identical costs. Matrices stay on Dijkstra. Searches take a `Cancel` (deadline and flag) and check it every 4,096 settled states.
- `serve.rs` shares prebuilt default policies per live snapshot (`Prebuilt`) and rebuilds them only when the live report changes. Requests with a profile or context build their own. Each request pins one `Arc<Prebuilt>`, so a refresh never changes a running request.
- `predict.rs` answers `depart_at` by earliest arrival. Every arc's arrival function must stay FIFO: integrate speeds over time bands, keep closures closed once started, give turn delays their FIFO envelope and only ever lower speeds (A* stays admissible). The core oracle test walks every path in 100 ms steps; keep it independent of `Prediction`. Departure-time searches set weight to duration, and `Policy::with_prediction` excludes a snapshot `with_live`.
- `GraphBuilder::with_limits` lowers table capacities for tests; capacity errors must name the table. `validate` reports `capacity`. See `docs/scale.md` before changing table widths.
- Use `python3 crates/rustroute-cli/tests/fixtures/generate.py` to regenerate the synthetic PBF. Ordinary workspace tests need no real extracts.

## Conventions

- Clippy pedantic is on workspace-wide; numeric casts are allowed (see the root `Cargo.toml`). Fix lints rather than `#[allow]` them, and justify any `allow` with a comment.
- No `println!`/`eprintln!`: log with `tracing`. `RUST_LOG` controls the level (default `info`).
- `unsafe` needs a `// SAFETY:` comment.
- New dependencies go in `[workspace.dependencies]` and must pass `cargo deny` (licenses in `deny.toml`).
