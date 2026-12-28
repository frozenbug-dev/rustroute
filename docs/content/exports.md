---
title: Graph exports and Rust API
---

Use a [matrix](/optimizer) for costs between known stops. For a solver that explores the network, choose an evaluated export for legal movements, a base export for raw topology or the Rust API for on-demand traversal.

## Evaluated export

```sh
rustroute export data/out/monaco.rr --view evaluated --mode bike -o data/out/monaco-bike-states
```

`--profile` and `--context` take the same files as `rustroute route`. The directory holds `manifest.json`, `states.csv` and `transitions.csv`.

- A **state** is an arc just traversed, together with the longest active turn-restriction prefix (`history`) and the destination-access `phase`. Two states on the same arc can have different legal futures, which is why routing over plain arcs can break restrictions.
- **Initial transitions** have an empty `from_state` and a `from_vertex`. A trip starting at vertex *v* takes one of those. Every other transition goes from a state to a state and pays the full traversal of its `arc`.
- A trip ends at any state whose `head_vertex` is the goal.
- Only legal transitions are listed. Barriers, access, conditions, profile bans and restrictions are already applied.

The export covers trips between vertices. Mid-segment snaps and partial traversals belong to the router. Exports are written into a private sibling directory and renamed into place. An existing non-export directory is never replaced.

## Base export

```sh
rustroute export data/out/monaco.rr --view base -o data/out/monaco-base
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
let graph = rustroute_core::Graph::open(path)?;
let policy = graph.policy(&profile, &context)?;
policy.departures(start_vertex, |t| { /* t.to: State, t.weight, t.duration_ms, t.length_mm */ });
policy.successors(state, |t| { /* legal continuations only */ });
let head = policy.head(state);
let m = policy.matrix(&stops, &sources, &destinations, radius_m)?;
```

Keep the complete `State` as the key in a solver so different turn histories remain distinct.

Exports and matrices derive from OpenStreetMap. Keep the manifest's `attribution` (© OpenStreetMap contributors, ODbL) with anything you distribute.
