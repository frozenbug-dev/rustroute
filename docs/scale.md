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
| Long car route, A* search only | 0.73–0.76 s (Bucharest–Cluj) | 5.3 s (Cologne–Hamburg, 438 km), 8.6–9.2 s (Berlin–Munich, 640 km) |
| Berlin–Munich, Dijkstra | | 29.6 M states settled against 10.7 M for A*, 18.3 GB peak against 11.1 GB |

A* and Dijkstra returned identical weights for every Germany pair. A route between two points that are not connected (car snapped onto an island, without `connected`) explores the whole component before reporting `no_path`: 31 s on Germany. Use connected snapping, or a deadline, in services.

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
- **Search memory** is about 240 bytes per settled state in hash-map labels. Dense per-arc arrays, as the matrix already uses, would cut this for long routes.

## Reproduce

```sh
curl -fL -o data/in/germany.osm.pbf https://download.geofabrik.de/europe/germany-latest.osm.pbf
/usr/bin/time -v target/release/rustroute build data/in/germany.osm.pbf -o data/out/germany.rr --sort-mib 2048
target/release/rustroute validate data/out/germany.rr       # includes "capacity"
target/release/rustroute route data/out/germany.rr --from 13.3777,52.5163 --to 11.5755,48.1374 --mode car --connected
```
