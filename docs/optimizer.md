# Optimizer interfaces

rustroute exposes the routing graph to external solvers in three ways. All three use the same transition rules as `rustroute route`, so a path chosen by a solver costs exactly what the router says it costs.

| Interface | Use it for |
|---|---|
| [Stop matrix](#stop-matrices) | Vehicle routing (OR-Tools and similar): weight, duration and distance between stops |
| [Evaluated export](#evaluated-export) | Your own shortest-path or flow model over legal states, without rustroute at solve time |
| [Base export](#base-export) | Topology, attributes and restriction sequences for building a different model |
| [Embedded Rust API](#embedded-rust-api) | Walking legal successors from inside a Rust solver |

![Two vans in Monaco: OR-Tools on a rustroute matrix, legs replayed through the router](screenshots/m4-ortools-vrp.png)

## Stop matrices

```sh
target/release/reroute matrix data/out/monaco.rr --request examples/monaco-stops.json -o matrix.json
```

The [schema 1 request](../schemas/matrix-request-v1.json) lists stops with caller IDs. `sources` and `destinations` are optional index lists, so rectangular and repeated stops work. It takes the same `mode`, `profile`, `context` and `radius_m` as a route request.

The response is row-major over `sources` × `destinations`. `weight`, `duration_ms` and `distance_mm` describe **the same least-weight path** for each cell. They are not separate minima, so a fastest path's distance is not a shortest distance. `status` explains every missing value:

| Status | Meaning |
|---|---|
| `ok` | A legal path exists. All three measures are set. |
| `unreachable` | Both stops snapped, and the search proved there is no legal path in this direction. |
| `no_snap` | One of the stops has no eligible road within `radius_m`. This says nothing about connectivity. |

A request that fails as a whole (bad schema, unreadable graph) exits nonzero with a [schema 1 error](../schemas/route-error-v1.json). It never returns a matrix full of nulls.

Choose `stop_behavior` according to how each vehicle arrives.

- `reset_at_service` starts each leg without turn history, as at a depot where the vehicle can leave in any legal direction. Use it when the optimiser will decide the stop order.
- `continue_on_arrival` routes from the previous distinct stop in `stops` to each source independently. It preserves the approach, including turn and access restrictions, and prefers continuing in that direction. Only the onward leg counts towards the cell. The first stop leaves freely. Consecutive stops at the same snapped position share an approach. Keep the whole `stops` list in the same order when selecting or reordering rows with `sources`.

In `continue_on_arrival`, a previous stop that fails to snap gives the row `no_snap`, and an impossible approach gives it `unreachable`. If continuing forward leaves a destination unreachable, that cell can use other legal exits. Each source still leaves at `depart_at` for timed requests. For one continuous journey with elapsed time and turn history carried across all the stops, use `reroute route` with `--via` or `locations`.

Each stop is snapped once to the nearest eligible road, as in a route without `--connected`, so a stop next to a private compound can land on an isolated island and show up as `unreachable` from everywhere. Sources run in parallel. Each many-target search stops as soon as every destination is settled. With `continue_on_arrival`, each distinct source and predecessor pair can also require one approach search and one fallback search. An unreachable destination makes that source explore its whole component, so each worker thread keeps about 24 bytes per arc of reusable scratch: roughly 100 MB for Romania. Set `RAYON_NUM_THREADS` to bound it. Requests are limited to 4,000,000 cells. Split larger jobs into row blocks.

## OR-Tools example

```sh
mise run example:ortools
```

[examples/ortools/vrp.py](../examples/ortools/vrp.py) builds a two-van delivery problem in Monaco with time windows and a 2-minute service time:

1. It asks `rustroute matrix` for car durations between ten stops.
2. Stops the network cannot serve are dropped, with the reason: `open-sea` has `no_snap`, and `jardin-exotique` is `unreachable` from the depot because its only junction lets cars leave but not enter. Pairs that are individually unreachable are removed from the solver's successor domain, because a large cost alone could still be chosen.
3. OR-Tools solves the VRPTW. The callback reads the in-memory matrix only and makes no network calls.
4. Every selected leg is replayed with `rustroute route`. Each leg's duration must equal the matrix cell, and arrival times are checked against the windows independently of the solver. The legs are written to `data/out/ortools-vrp.geojson`. Open them with `http://127.0.0.1:8090/?overlay=ortools-vrp.geojson` while `mise run viewer` runs.

## Evaluated export

```sh
target/release/reroute export data/out/monaco.rr --view evaluated --mode bike -o data/out/monaco-bike-states
```

`--profile` and `--context` take the same files as `rustroute route`. The directory holds `manifest.json`, `states.csv` and `transitions.csv`.

- A **state** is an arc just traversed, together with the longest active turn-restriction prefix (`history`) and the destination-access `phase`. Two states on the same arc can have different legal futures, which is why routing over plain arcs can break restrictions.
- **Initial transitions** have an empty `from_state` and a `from_vertex`. A trip starting at vertex *v* takes one of those. Every other transition goes from a state to a state and pays the full traversal of its `arc`.
- A trip ends at any state whose `head_vertex` is the goal.
- Only legal transitions are listed. Barriers, access, conditions, profile bans and restrictions are already applied.

[examples/export/shortest.py](../examples/export/shortest.py) is an independent Dijkstra over these two files using only `csv` and `heapq`. `bench/export_check.py` compares it with `rustroute matrix` on random vertex pairs for all modes. `mise run smoke:monaco` runs that check in CI.

The export covers trips between vertices. Mid-segment snaps and partial traversals belong to the router. Exports are written into a private sibling directory and renamed into place. An existing non-export directory is never replaced.

## Base export

```sh
target/release/reroute export data/out/monaco.rr --view base -o data/out/monaco-base
```

| File | Contents |
|---|---|
| `vertices.csv` | Vertex ID, OSM node, `lat_e7`, `lon_e7` and the modes that may pass the node |
| `segments.csv` | Segment ID, OSM way, original inclusive reference indices, end vertices, length and road class |
| `shapes.csv` | Ordered shape points per segment, including both ends |
| `classes.csv` | Road class ID and its retained OSM tags as JSON |
| `arcs.csv` | Directed arc IDs (`2 * segment + reverse`), ends and potential speeds per mode |
| `restrictions.csv` | Restriction relation, `no` or `only`, modes, ordered arcs and any condition |

`arcs.csv` is potential adjacency. It lists every direction some mode might use under some context. Evaluate access, conditions and restrictions yourself, or use the evaluated view. The manifest records table row counts and SHA-256 digests, the source PBF digest, units and attribution.

## Embedded Rust API

```rust
let graph = reroute_route_core::Graph::open(path)?;
let policy = graph.policy(&profile, &context)?;
policy.departures(start_vertex, |t| { /* t.to: State, t.weight, t.duration_ms, t.length_mm */ });
policy.successors(state, |t| { /* legal continuations only */ });
let head = policy.head(state);
let m = policy.matrix(&stops, &sources, &destinations, radius_m)?;
```

`State` is `Copy + Hash + Ord`, so it can key your own labels. The `successor_walk_agrees_with_the_router` test in [the core tests](../crates/reroute-route-core/src/tests.rs) is a complete Dijkstra over this API. To minimise an extra resource such as tolls or risk, keep it in your own label alongside `State` and still let `successors` decide legality.

## Data

Exports and matrices derive from OpenStreetMap. Keep the manifest's `attribution` (© OpenStreetMap contributors, ODbL) with anything you distribute.
