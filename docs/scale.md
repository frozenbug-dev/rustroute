# Scale

rustroute keeps the whole graph in memory, using fixed-width tables. This page records what was measured, where the tables stand, and what has to change for Europe and the planet. Europe has been built and served on a 61 GiB machine. The planet has **not** been built: its figures are projections from Europe.

## Europe

Geofabrik's Europe extract (35.7 GB PBF), built and served in December 2026 on one Linux host with 32 threads and 61 GiB of memory, with swap disabled for the process. Sort budget 3 GiB.

| | Europe |
|---|---|
| Build | 21 min 42 s, 24.0 GiB peak |
| Temporary data written while sorting | 353 GB in total, over several passes |
| Graph file | 14.8 GB |
| Vertices / segments / arcs | 146 M / 186 M / 370 M |
| Shape points | 1.01 B |
| Road classes | 16.4 M |
| Open and check the graph (`validate`) | 100 s, 23.1 GiB peak |
| `serve` ready | 106 s, 23.8 GiB resident |
| `serve` after connected routes in all three modes | 25.5 GiB resident |
| Warm car route in Berlin / Paris / Madrid / Bucharest | 11.4 / 9.6 / 8.9 / 1.3 ms |
| Car matrix in Berlin, 12 / 36 reachable stops | 0.3 / 0.6 s |
| Berlin–Munich, 584 km | 4.5 s, 4.8 M states settled |
| Paris–Berlin, 1,058 km | 37 s, 27.5 M states settled |
| Madrid–Warsaw | not finished after 120 s, 30.9 GiB resident |

The first connected route of each mode takes 4 to 6 s more, to find which roads are connected. A* and Dijkstra returned the same weight, duration and distance for Vienna–Budapest (0.58 M states settled against 4.6 M).

What to watch for:

- **Routes over about 600 km miss the default 10 s deadline.** Raise `--timeout-ms` for them, or wait for a prepared search (see below).
- **A stop that cannot be reached makes a matrix explore the whole continent**, once per source and on every core at the same time, until the deadline. With the default 10 s deadline, 36 random Berlin stops ended in `cancelled` at 37 GiB. With a 60 s deadline, 12 such stops passed 50 GiB and the server was killed. Keep the deadline short on a server that answers matrices, and do not run such a matrix from the command line, which has no deadline.
- **`connected` ignores one-way streets.** A point can snap to a street that belongs to the network but that a car cannot legally leave or reach, which gives `no_path` or a search up to the deadline.

## Romania, before and after

The December 2026 memory work, measured on the same graph. The graph file, 120 routes with steps and lanes, 60 matrices and a park-and-walk trip were identical before and after.

| | Before | After |
|---|---|---|
| Build, sort budget 128 MiB | 889 MiB peak, 11.0 s | 502 MiB peak, 11.7 s |
| Open and check the graph | 566 MiB | 326 MiB |
| Cold CLI car route in Bucharest, with steps and lanes | 729 MiB, 1.56 s | 381 MiB, 1.28 s |
| `serve` ready | 734 MiB | 382 MiB |
| `serve` peak after Bucharest–Cluj | 1,161 MiB | 614 MiB |

Where it came from:

- **Shared tags.** Each road class kept its own map of strings. Classes now hold one pointer per tag, and identical `(key, value)` pairs exist once in the graph.
- **A smaller spatial index.** The R-tree stored a box of four `f64` for every segment. The new one keeps segment IDs in Morton order and one box per 16 segments, and works out a segment's own box from its shape when a query gets that far.
- **Smaller search labels.** A route keeps its labels in pages with a small lookup table beside them, instead of in one large hash map that is copied each time it grows. A long route takes about 180 bytes per settled state, down from about 340.
- **No regrowth on open.** The shape table is reserved once, from the size of the file.

Large matrices did not improve. Each worker still allocates a full cost table (24 bytes per arc) once its search passes an eighth of the graph, so a Romania server answering matrices of up to 36 stops on 32 threads peaks at 5.7 to 6.1 GiB.

## Germany and earlier Romania figures

These were measured **before** the memory work above, so memory is now roughly half of what they show.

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

`rustroute validate` reports each table's use against its limit (`capacity`). Germany uses 2.7 % of the shape point table and 0.5 % of the vertex table.

## Planet projection

Scaled linearly from Europe by PBF size (about 86 GB, 2.4 times Europe). Road density and tagging differ by region, so treat these as orders of magnitude.

| | Planet | Limit |
|---|---|---|
| Shape points | 2.4 B | 4.29 B (u32) |
| Arcs | 0.89 B | 4.29 B (u32) |
| Segments | 0.45 B | 2.15 B (2³¹) |
| Vertices | 0.35 B | 4.29 B (u32) |
| Build peak memory | ≈58 GiB | |
| Temporary data written | ≈850 GB | |
| Graph file | ≈36 GB | |
| Server resident | ≈61 GiB | |

What follows:

- **The tables fit the planet.** Shape points come nearest, at a little over half of u32. The capacity errors name the table that overflows, and a core test exercises every limit with tiny artificial values.
- **Memory needs a machine with about 96 to 128 GB.** To serve the planet from less, memory-map the graph instead of decoding it, so that only the regions in use stay resident, and store the spatial index and adjacency in the file rather than rebuilding them. That would also remove most of the 106 s a Europe server needs to start.
- **Long queries need preparation.** Contraction hierarchies or landmarks (ALT) for the default metric, with the general search kept for profiles, live data and departure times, are the next step for long routes.
- **Matrices need a bound on unreachable stops,** by ruling them out before the search or by limiting how many large searches run at once.
- **Spatial shards** (local IDs, a cross-shard target table, boundary turns and restriction prefixes intact) are only needed to spread one graph over several machines. None of this exists yet.

## Reproduce

```sh
curl -fL -o data/in/europe.osm.pbf https://download.geofabrik.de/europe-latest.osm.pbf
/usr/bin/time -v target/release/rustroute build data/in/europe.osm.pbf -o data/out/europe.rr --sort-mib 3072   # needs a few hundred GB of free disk

curl -fL -o data/in/germany.osm.pbf https://download.geofabrik.de/europe/germany-latest.osm.pbf
/usr/bin/time -v target/release/rustroute build data/in/germany.osm.pbf -o data/out/germany.rr --sort-mib 2048
target/release/rustroute validate data/out/germany.rr       # includes "capacity"
target/release/rustroute route data/out/germany.rr --from 13.3777,52.5163 --to 11.5755,48.1374 --mode car --connected
```
