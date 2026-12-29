---
title: Graph exports and Rust API
---

| Solver requirement | Interface |
| --- | --- |
| Costs between known stops | [Matrix](/optimizer) |
| Legal, priced transitions for a fixed policy | [Evaluated export](#evaluated-export) |
| Raw topology and restrictions for a custom model | [Base export](#base-export) |
| On-demand traversal in Rust | [Embedded API](#embedded-rust-api) |

Both CSV exports include `manifest.json` with row counts, digests, units and OpenStreetMap attribution. Preserve the attribution when distributing results.

## Evaluated export

```sh
reroute export data/out/monaco.rr --view evaluated --mode bike -o data/out/monaco-bike-states
```

The export applies access, barriers and turn restrictions for one mode, with optional [`--profile` and `--context`](/policies). It covers complete traversals between vertices. Use the router for mid-segment endpoints.

| File | Interpretation |
| --- | --- |
| `states.csv` | Each state includes the incoming directed segment (arc), turn-restriction history and destination-access phase. |
| `transitions.csv` | Initial rows have an empty `from_state` and a starting `from_vertex`. Subsequent rows connect states and charge the full arc traversal. |

Key solver labels by the complete state because two arrivals on the same arc can permit different exits. Any state with the target `head_vertex` is a valid destination.

## Base export

```sh
reroute export data/out/monaco.rr --view base -o data/out/monaco-base
```

The base view lists potential connections. A solver using `arcs.csv` must evaluate access, conditions and turn restrictions itself.

| File | Contents |
|---|---|
| `vertices.csv` | Vertex ID, OSM node, `lat_e7`, `lon_e7` and the modes that may pass the node |
| `segments.csv` | Segment ID, OSM way, original inclusive reference indices, end vertices, length and road class |
| `shapes.csv` | Ordered shape points per segment, including both ends |
| `classes.csv` | Road class ID and its retained OSM tags as JSON |
| `arcs.csv` | Directed arc IDs (`2 * segment + reverse`), ends and potential speeds per mode |
| `restrictions.csv` | Restriction relation, `no` or `only`, modes, ordered arcs and any condition |

## Embedded Rust API

A policy exposes legal departures and successors with the same state semantics as the evaluated export.

```rust
let graph = reroute_route_core::Graph::open(path)?;
let policy = graph.policy(&profile, &context)?;
policy.departures(start_vertex, |t| { /* t.to: State, t.weight, t.duration_ms, t.length_mm */ });
policy.successors(state, |t| { /* legal continuations only */ });
let head = policy.head(state);
let m = policy.matrix(&stops, &sources, &destinations, radius_m)?;
```
