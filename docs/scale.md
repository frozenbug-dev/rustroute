# Scale

rustroute keeps the whole graph in memory, using fixed-width tables. This page records what was measured, where the tables stand, and what has to change for Europe and the planet. Europe and the planet have **not** been built: their figures are projections from Germany.

## Measured

Release build on one Linux host with 32 threads and 61 GB of memory. Sort budget 2 GiB for Germany, 128 MiB for Romania.

| | Romania | Germany |
|---|---|---|
| PBF | 336 MB | 4.91 GB |
| Build | 10.4 s, 892 MB peak | 128 s, 11.0 GB peak |
| Graph file | 192 MB | 2.17 GB |
| Vertices / segments / arcs | 1.58 M / 2.01 M / 4.01 M | 21.8 M / 27.9 M / 55.4 M |
| Shape points | 14.3 M | 115 M |
| Road classes | 0.21 M | 3.46 M |
| Cold CLI city route (open, verify, index, search) | 1.3–1.4 s, 730 MB | 18.6 s, 9.1 GB |
| `serve` resident (Germany: ready after 22 s) | 710 MB with live data | 10.4 GB |
| Warm city route (server) | 5–12 ms (Bucharest) | 20–25 ms (Berlin) |
| Long car route, A* search only | 0.79 s warm in `serve`, 1.32 M states settled (Bucharest–Cluj) | 5.3 s (Cologne–Hamburg, 438 km), 8.6–9.2 s (Berlin–Munich, 640 km) |
| Berlin–Munich, Dijkstra | | 29.6 M states settled against 10.7 M for A*, 18.3 GB peak against 11.1 GB |

A* and Dijkstra returned identical weights for every Germany pair. A route between two points that are not connected (car snapped onto an island, without `connected`) explores the whole component before reporting `no_path`: 31 s on Germany. Use connected snapping, or a deadline, in services.

### Warm server latency on Romania

Median of repeated requests to one `rustroute serve` process (4 worker threads, typical speeds loaded), before and after the December 2026 search and policy work. Every response except the `settled` counter was byte-identical before and after.

| Request | Before | After | States settled |
|---|---|---|---|
| Car, Bucharest city | 1.36 ms | 0.93 ms | 2,531 → 1,749 |
| Bike / walk, same points | 0.50 / 0.92 ms | 0.29 / 0.44 ms | |
| Car with one via point | 3.36 ms | 0.72 ms | 7,652 → 1,491 |
| Car with three via points (there and back) | 21.9 ms | 1.46 ms | 54,009 → 3,245 |
| Custom car profile | 71.5 ms | 4.1 ms | |
| Trip context (wet) | 48.8 ms | 1.37 ms | |
| Departure time (prediction) | 56.6 ms | 5.5 ms | |
| Car, 60 km | 96.8 ms | 38.4 ms | 184,769 → 92,311 |
| Car, Bucharest–Cluj (about 450 km) | 821 ms | 311 ms | 1,383,413 → 616,017 |
| Matrix 1×1 / 8×N | 5.4 / 30.1 ms | 1.6 / 3.3 ms | |
| Park-and-walk trip (`examples/trip/old-town.json`) | 1,101 ms | 435 ms | |
| Server peak memory over the whole run | 1,192 MB | 928 MB | |

Where it came from:

- **Policy preparation.** Road classes that differ only in guidance tags (names, refs, lanes, destinations, widths) share one access and costing calculation, and the default access per mode is resolved once per graph. A request with its own profile or context no longer re-resolves every one of Romania's 0.21 M classes.
- **Search labels.** With no turn rules, live turn effects or prediction, arrivals at a vertex with no active restriction prefix share one label instead of one per incoming arc. Via points merge their approaches the same way unless a restriction can span them. A per-arc flag skips the restriction automaton on arcs that cannot start a restriction.
- **Matrices.** Search scratch starts sparse and becomes a dense per-arc array only once a search grows past an eighth of the graph, instead of allocating about 92 MiB for every search. Targets are indexed by vertex and segment instead of scanned at every settled state, and duplicate sources are priced once.
- **Live matching.** Observations find their way's segments and their junction node by binary search over the importer's way and node order, instead of scanning the whole segment table.

Cars later gave this sharing up. Turns, traffic lights and the ban on turning back mid-street (see `policies.md`) make the next step depend on the road a car arrives by, so its search holds one label per arc instead of one per vertex. Bucharest–Cluj settles 1.32 M states in 0.79 s and the 60 km route takes 96 ms, while a city route takes 0.75 ms. Bikes and walkers still share labels. The bearings and controls themselves cost no memory: they sit in spare bits of the segment and vertex rows. Contracting chains of vertices where the road just continues, or a prepared search, would recover the time.

Cold CLI routes are unchanged at 1.35–1.4 s and about 730 MB. The `serve` process is about 20 MB larger once ready (717 against 697 MB), from the per-mode default classes it now keeps.

`rustroute validate` reports each table's use against its limit (`capacity`). Germany uses 2.7 % of the shape point table and 0.5 % of the vertex table.

## Projections

Scaled linearly from Germany by PBF size (Europe about 31.5 GB, planet about 86 GB). Road density and tagging differ by region, so treat these as orders of magnitude.

| | Europe (≈6.4× Germany) | Planet (≈17.5× Germany) | Limit |
|---|---|---|---|
| Shape points | 0.74 B | 2.0 B | 4.29 B (u32) |
| Arcs | 0.36 B | 0.97 B | 4.29 B (u32) |
| Segments | 0.18 B | 0.49 B | 2.15 B (2³¹) |
| Vertices | 0.14 B | 0.38 B | 4.29 B (u32) |
| Build peak memory | ≈70 GB | ≈190 GB | |
| Graph file | ≈14 GB | ≈38 GB | |
| Server resident | ≈67 GB | ≈180 GB | |

What follows:

- **The tables fit the planet.** Shape points come nearest, at about half of u32. The capacity errors name the table that overflows, and a core test exercises every limit with tiny artificial values.
- **Memory does not.** Europe would not build on this 61 GB host, and the planet needs about 190 GB. Before Europe: memory-map the graph instead of decoding it, persist the spatial index and adjacency rather than rebuilding them on open (a cold Germany route takes 18.6 s, nearly all of it opening), and intern names and lane facts per way instead of per class (road classes grew 16× from Romania to Germany, because names make classes distinct).
- **Before the planet:** spatial shards with local IDs, a cross-shard target table, and global (shard, local) handles. Boundary turns and active restriction prefixes must cross shards intact. None of this exists yet.
- **Long queries need preparation.** A* settles about a third of Dijkstra's states, but a 640 km route still takes 9 s on Germany. Contraction hierarchies or landmarks (ALT) for the default metric, with the general search kept for profiles, live data and departure times, are the next step for long routes.
- **Search memory** is about 240 bytes per settled state in hash-map labels. Matrices now promote to dense per-arc arrays when a search grows large; routes could do the same.

## Reproduce

```sh
curl -fL -o data/in/germany.osm.pbf https://download.geofabrik.de/europe/germany-latest.osm.pbf
/usr/bin/time -v target/release/rustroute build data/in/germany.osm.pbf -o data/out/germany.rr --sort-mib 2048
target/release/rustroute validate data/out/germany.rr       # includes "capacity"
target/release/rustroute route data/out/germany.rr --from 13.3777,52.5163 --to 11.5755,48.1374 --mode car --connected
```
