# Scale

rustroute keeps a graph in fixed-width tables that are mapped from the graph file, so a graph can be larger than the memory of the machine that serves it. This page records what was measured and where the tables stand. Europe and the whole planet have been built and served on a 61 GiB machine, and served within 6 and 8 GiB.

For the combined routing and tile build, see [planet measurements with streets, indoor layers and replication replay](build-parity.md#planet-with-streets-and-indoor-layers).

## Europe

Geofabrik's Europe extract (35.7 GB PBF), measured in December 2026 on one Linux host with 32 threads and 61 GiB of memory, with swap disabled. "Before" is the version that read the whole graph into memory and searched along every road.

| | Before | Now |
|---|---|---|
| Build, sort budget 3 GiB | 21 min 42 s | 28 min 14 s |
| Memory during the build | 24.0 GiB peak | fits in 40 GiB, of which the kernel can drop a part |
| Graph file | 14.8 GB | 32.3 GB |
| `serve` ready | 98 s | 0.6 s |
| `serve` private memory after the whole benchmark | 31.6 GiB | 0.9 GiB, and 6 GiB of the file cached |

| Warm server, median (slowest 5 %) | Before | Now |
|---|---|---|
| Car, 2–5 km | 5.3 ms (33 ms) | 1.5 ms (9 ms) |
| Car, 80–150 km | 94 ms (over 60 s) | 4.9 ms |
| Car, 250–400 km | 0.89 s (5.0 s) | 11 ms (16 ms) |
| Car, 500–800 km | 3.6 s (26 s) | 17 ms (41 ms) |
| Car, 1,000–1,500 km | 13.8 s (over 60 s) | 24 ms (79 ms) |
| Car, 2,000–3,500 km | no answer in 60 s | 0.11 s (0.14 s) |
| Bike / walk, 80–150 km | 49 / 33 ms | 4.9 / 5.0 ms |
| Car matrix in one city, 10×10 / 30×30 | 148 / 129 ms | 2.5 / 7.1 ms |
| Car matrix in one city, 100×100 | server killed at 45 GiB | 0.38 s |

Every weight, duration and distance that both versions found is the same. The benchmark is `bench/routing.py` with 16 routes per distance up to 150 km and 6 beyond, and one matrix per size, so the slowest 5 % rests on few requests.

Europe has 146 M vertices, 186 M segments, 370 M arcs, 1.01 B shape points and 16.4 M road classes, in 422,697 cells of the finest level and 106 of the coarsest. The ways through cells take 5.5 GB of the file for all three modes together.

**With 6 GiB of memory** and nothing of the file cached, the server is ready in 0.7 s and answers the same benchmark at nearly the same speed once warm. The first request in an area takes longer, because its roads have to come from the disk: usually 10 to 100 ms in a city and up to half a second across a continent, on an NVMe disk. The slowest was 2.5 s, for a destination that cannot be reached, which makes a search look at the coarsest cells of all of Europe.

What to watch for:

- **Requests with their own profile, trip context or departure time follow every road**, as before. In Europe they are fast within a city or region and slow beyond about 600 km. A stop that cannot be reached makes them look at a whole continent, which `serve --search-memory-mib` stops: 36 Berlin stops with a trip context ended in `search_too_large` with the server at 14 GiB, and it went on answering. The command line has neither that limit nor a deadline.
- **Use a fast local disk.** With less memory than the graph file, the first request in an area waits for the disk.
- **`connected` ignores one-way streets.** A point can snap to a street that belongs to the network but that a car cannot legally leave or reach, which gives `no_path`.

## Incremental updates in Romania

Two synthetic edits were applied separately to the same 339.92 MiB Romania graph on Linux with Btrfs. Way 1760 received a 10 km/h limit in one run. In the other, a new residential road joined an interior node of that way, splitting it. Each update repriced one cell at each of three levels. A separate application of each edit with pyosmium followed by a full build gave identical results for 60 route requests and three matrices per edit with `bench/routing.py`. These are single runs on one machine.

| Edit | Update | Full build from changed PBF | New graph exclusive space | Update peak RSS | Full build peak RSS |
|---|---:|---:|---:|---:|---:|
| Speed | 5.09 s | 13.83 s | 4.86 MiB | 1.90 GiB | 1.19 GiB |
| Road insertion | 5.16 s | 13.73 s | 8.98 MiB | 1.88 GiB | 1.25 GiB |

Exclusive space is the new RR file's unshared extents from `btrfs filesystem du`, excluding the source, journal, temporary tables and metadata. Peak RSS from GNU time includes mapped pages. The scan-based updater reads the compressed PBF for dependencies, joins only changed ways and their affected neighbours, and reconstructs global tables including connectivity, bounds and spatial indexes. Reusing the partition saves pricing work. A disconnected addition or an empty or overfull cell can trigger full repartitioning. Changes to restriction histories or repeated signals can require repricing every cell. Large edits, deletions and changes that shift section offsets can still rewrite most pages. Filesystems without Linux reflinks store full copies.

Replaying the two edits in sequence used about 283 MiB of simultaneously allocated unlinked scratch files per update, sampled from open descriptors on Linux. The kernel charged about 288 and 292 MiB of writes to the two processes. Reserve scratch space separately from the retained graphs.

[Replay local changes](../bench/updates.py) on a dedicated volume to estimate peak and net disk use from sampled free space. Pass the original PBF, matching graph, scratch volume and consecutive numbered change files in order. The benchmark uses a temporary store and reports JSON lines. Free space measurements can miss short spikes or lag delayed allocation. On Linux the script also samples process write counters, resident memory and the allocated blocks of open unlinked files. See [graph updates](serve.md#graph-updates) for storage limits and recovery.

## Romania route responses

With direct JSON encoding and shared directions, the warm server returned the same parsed JSON for 624 requests across car, bike and walk, including 68 errors. The table shows median HTTP latency for car routes with steps and lanes on the same Romania graph. Each distance band has 30 point pairs from `bench/routing.py` with seed 1. Distances are straight-line and only successful pairs contribute to the timings.

| Distance | Successful pairs | Before | After | Keep-alive before | Keep-alive after |
|---|---:|---:|---:|---:|---:|
| 2–5 km | 28 | 2.68 ms | 2.63 ms | 1.95 ms | 1.69 ms |
| 20–40 km | 19 | 8.06 ms | 8.37 ms | 4.97 ms | 4.26 ms |
| 80–150 km | 28 | 25.82 ms | 22.57 ms | 15.90 ms | 13.42 ms |
| 250–400 km | 30 | 50.83 ms | 47.62 ms | 29.40 ms | 25.35 ms |
| 500–800 km | 29 | 99.67 ms | 92.16 ms | 53.68 ms | 46.06 ms |

The first comparison used [the routing benchmark with guidance](serve.md#route-responses), which opens a connection for each request and takes the median of five repeats. The second alternated release binaries for six repeats per pair on persistent connections, pinning both servers to the same CPU core and the client to another core. Both timed through reading the response body and excluded client JSON parsing. The timings measure one client at a time.

## Romania, before and after

The first round of the December 2026 memory work, before graphs were mapped, measured on the same graph. The graph file, 120 routes with steps and lanes, 60 matrices and a park-and-walk trip were identical before and after.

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

Large matrices only improved later, by leaping over cells (see [serving](serve.md#acceleration)). At this point each worker still allocated a full cost table (24 bytes per arc) once its search passes an eighth of the graph, so a Romania server answering matrices of up to 36 stops on 32 threads peaked at 5.7 to 6.1 GiB.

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

Median of repeated requests to one `reroute serve` process (4 worker threads, typical speeds loaded), before and after the December 2026 search and policy work. Every response except the `settled` counter was byte-identical before and after.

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

Cars later gave this sharing up. Turns, traffic lights and the ban on turning back mid-street (see `policies.md`) make the next step depend on the road a car arrives by, so its search holds one label per arc instead of one per vertex. Bucharest–Cluj settles 1.32 M states in 0.79 s and the 60 km route takes 96 ms, while a city route takes 0.75 ms. Bikes and walkers still share labels. The bearings and controls themselves cost no memory: they sit in spare bits of the segment and vertex rows. Leaping over cells has since recovered the time and much more: routes of 500 to 800 km take about 10 ms.

`rustroute validate` reports each table's use against its limit (`capacity`). Germany uses 2.7 % of the shape point table and 0.5 % of the vertex table.

## Planet

The whole OpenStreetMap planet (96.2 GB PBF of 10 December 2026), built and served on the same machine as Europe: 32 threads, 61 GiB of memory, one NVMe disk, swap disabled. This graph was built before ferries were added.

| Build | |
|---|---|
| Time | 1 h 41 min, sort budget 6 GiB |
| Memory | 29 GiB private at the peak; fits in 40 GiB, of which the kernel can drop the rest |
| Temporary data written | 1.16 TB |
| Graph file | 92.1 GB, of which 14.0 GB are the ways through cells |
| `rustroute validate` | 27 s, no errors |

| Table | Planet | Limit | Used |
|---|---|---|---|
| Shape points | 3.11 B | 4.29 B (u32) | 72 % |
| Arcs | 1.07 B | 4.29 B (u32) | 25 % |
| Segments | 538 M | 2.15 B (2³¹) | 25 % |
| Vertices | 416 M | 4.29 B (u32) | 10 % |
| Road classes | 32.1 M | 4.29 B (u32) | 0.7 % |

| Warm server, median | Within 48 GB | Within 8 GB |
|---|---|---|
| Ready | 1.2 s | 1.3 s |
| Car, 2–5 km | 1.0 ms | 1.1 ms |
| Car, 250–400 km | 8 ms | 8 ms |
| Car, 500–800 km | 10 ms | 10 ms |
| Car, 1,000–1,500 km | 19 ms | 20 ms |
| Car, 2,000–3,500 km | 36 ms | 36 ms |
| Car, 5,000–9,000 km | 105 ms | 110 ms |
| Car matrix in one city, 10×10 / 30×30 / 100×100 | 4.3 / 183 / 456 ms | 3.6 / 165 / 452 ms |

Both runs gave the same answers. The server's private memory stayed between 1.0 and 1.3 GB; the rest is the cached part of the graph file, 17 GB in the first run and 5 GB in the second. With 8 GB and nothing cached, the first request in an area took 83 ms in the median, 1.3 s for the slowest 5 % and 4.8 s at worst. Twelve routes in Australia and Africa of up to 5,252 km cost exactly the same with plain Dijkstra, which settled 191 M states from Aswan to Kampala against 2,339.

What to know:

- **Shape points fill up first.** At 72 % of u32 there is room for the network to grow by about a third. The capacity errors name the table that overflows, and a core test exercises every limit with tiny artificial values.
- **A few cells have no stored ways.** Crossing a cell can cost more than u32 holds (4,295 km in millimetres). Six of the coarser cells, in eastern Siberia, Tibet, Mongolia, Sudan, Angola and Australia, are too wide for at least one mode, so searches leap over the finer cells inside them instead.
- **Requests with their own profile, trip context or departure time follow every road**, as in Europe. Set `serve --search-memory-mib`.
- **Spatial shards** are only needed to spread one graph over several machines. None of this exists yet.

## Reproduce

```sh
curl -fL -o data/in/europe.osm.pbf https://download.geofabrik.de/europe-latest.osm.pbf
/usr/bin/time -v target/release/reroute build data/in/europe.osm.pbf -o data/out/europe.rr --sort-mib 3072   # needs a few hundred GB of free disk
python3 bench/routing.py data/out/europe.rr --memory-max 45G --short 16 --long 6 --matrices 1 --load 40 --repeat 2

curl -fL -o data/in/planet.osm.pbf https://planet.openstreetmap.org/pbf/planet-latest.osm.pbf   # a mirror is kinder and faster
/usr/bin/time -v target/release/reroute build data/in/planet.osm.pbf -o data/out/planet.rr --sort-mib 6144   # needs about 1.5 TB of free disk
python3 bench/routing.py data/out/planet.rr --memory-max 48G --short 20 --matrices 3 --slow-modes-km 9000

curl -fL -o data/in/germany.osm.pbf https://download.geofabrik.de/europe/germany-latest.osm.pbf
/usr/bin/time -v target/release/reroute build data/in/germany.osm.pbf -o data/out/germany.rr --sort-mib 2048
target/release/reroute validate data/out/germany.rr       # includes "capacity"
target/release/reroute route data/out/germany.rr --from 13.3777,52.5163 --to 11.5755,48.1374 --mode car --connected
```

### Indexed source updates

In a second run on the same Romania extract (336,010,569 bytes), the speed edit to way 1760 produced byte-identical RR files with a sequential scan, both index layouts and the shared source store. These are individual warm runs on Linux with Btrfs, using a 256 MiB sort budget. Index size includes the routing rule subset. Temporary writes count compressed sort runs only. The graph update times include validation and publication.

| Source lookup | Index bytes | Index build | Temporary writes | PBF bytes fetched by update | Graph update | Peak RSS |
|---|---:|---:|---:|---:|---:|---:|
| Sequential | 0 | — | — | Three passes | 4.95 s | 1.77 GiB |
| Exact | 59,063,174 | 11.07 s | 55,246,534 | 2,932,181 | 1.72 s | 1.22 GiB |
| Groups of 16 | 35,507,481 | 10.05 s | 46,531,648 | 7,813,111 | 1.81 s | 1.22 GiB |

The grouped index saved 40% of the exact index size for 90 ms more on this edit. Exact lookup read 25 of 5,822 PBF data blocks. Grouped lookup read 40. These figures count source reads by the process, including any repeated blocks, independently of the OS page cache. Broad edits can touch many more blocks. The replay benchmark includes compact index construction in the first update by default and reports managed index bytes separately. Use `--scan` for the sequential baseline or [prebuild an index](reroute-engine.md) and pass `--index PATH` to measure steady-state updates.

A separate `impact` export for the same edit reached 14 affected IDs and required 46,047 objects per side after expanding all relation members. Limiting member expansion to multipolygon and boundary relations kept all 14 affected IDs and reduced the result to 18 objects per side. Tile consumers should select relation types according to their style. Long-term replication storage remains unmeasured.

With automatic indexing, two consecutive synthetic speed changes on Romania way 1760 took 11.41 s and 1.86 s in one replay. The first update spent 9.57 s building the 35,507,481-byte managed index. The second reused it and read 40 PBF blocks (7,813,111 bytes). These times include graph publication.

## Indexed updates in Europe

Two consecutive synthetic speed changes on Ballards Lane in London (way 74) used the same 35,720,126,217-byte PBF and an existing 32.30 GB RR v4 graph. Each updater ran in a 39 GiB Linux memory cgroup with swap disabled for that scope, a 4 GiB sort budget and a Btrfs store. The managed index took 17 min 29 s to build and occupied 4,634,560,167 bytes (13.0% of the PBF). Each edit fetched 42 of 550,422 source blocks (11,516,272 bytes) after indexing and recut seven roads.

| Edit | Elapsed including publication | New graph exclusive space | Cumulative writes |
|---|---:|---:|---:|
| 30 mph to 10 km/h, including indexing | 22 min 20 s | 29.67 GiB | 106.45 GiB |
| 10 to 20 km/h, reusing the index | 3 min 25 s | 120 KiB | 66.25 GiB |

The initial graph predates ferry support. Its PBF digest matched, but build rules had changed. The first update retained the partition and repriced all cells. The second reused prices outside one dirty cell per level. Treat the first result as a cross-version observation. For production, start with a fresh graph built by the current importer, since updates leave unaffected roads in place.

A 16.761 m car route on the edited way kept identical geometry across all three graphs. The posted limits were 48, 10 and 20 km/h and the durations were 1,588, 7,542 and 3,772 ms. This checks the edited road only. These timings do not establish throughput for real replication batches.

Exclusive graph space comes from Btrfs after each publication. Cumulative writes come from the process filesystem output counters, including scratch. Sampling every two seconds showed about 25 GiB of simultaneous unlinked scratch and up to 6.54 GiB of anonymous memory. Small final revisions still require substantial temporary I/O.

### Updating speed limits in Europe

With [mapped speed-limit updates](reroute-engine.md#updating-speed-limits), replaying the same two London edits from the original graph with the index already available took 48.14 s and 29.71 s including publication. The two revisions used 124 KiB and 120 KiB of exclusive Btrfs space. Process filesystem output counters recorded 21.1 MiB and 31.4 MiB of cumulative writes. Two-second sampling detected no allocated unlinked scratch and peaked at 1.61 GiB of anonymous memory. The memory limit and sort budget were unchanged.

The second edit is the comparable one. Both runs reused the index. It previously took 205.32 s and wrote 66.25 GiB. Route geometry, durations, posted limits and guidance matched the earlier run for both edits. The mapped revisions retained the older base graph’s import diagnostics, including 318,069 conditional objects. The general updater had counted 318,191 under the newer importer. These are single runs on one way. Cache state affects timing and general edits can still need substantial scratch.

On Romania, the second speed edit to way 1760 took 0.407 s with the managed index. The 20 ms sampler in `bench/updates.py` recorded 476 KiB of writes and no allocated unlinked scratch. A fresh Romania build matched the existing graph byte for byte. For the first edit, `bench/routing.py --compare` found no differences in route or matrix answers between the indexed update and the general `--scan` update.

### Mixed and topology-changing updates in Romania

Two disposable Btrfs stores started with the same 356,430,156-byte graph and used the same prebuilt group-16 index. Each applied four consecutive synthetic changes to the Romania extract. The comparison used the release binary from `218f007` and the [updated reconstruction path](reroute-engine.md#mixed-edits-and-changes-to-the-road-network). Elapsed time includes publication. Writes include temporary tables and publication, measured using GNU time filesystem output counters in 512-byte units. They do not measure exclusive space retained by a revision.

| Edit | Previous time | Updated time | Previous writes | Updated writes |
|---|---:|---:|---:|---:|
| Change name and speed on way 1760 | 1.86 s | 1.61 s | 181.06 MiB | 14.58 MiB |
| Add a residential spur at interior node 10699211811 | 1.82 s | 1.56 s | 292.50 MiB | 16.63 MiB |
| Remove the spur and its new endpoint | 1.78 s | 1.52 s | 292.43 MiB | 16.64 MiB |
| Delete existing way 1760 | 2.20 s | 2.14 s | 302.68 MiB | 266.21 MiB |

All four graph files matched the previous updater byte for byte. A fresh Romania build also matched the original graph. The route and matrix comparison after adding the spur found zero differing answers. The first three changes retained crossing IDs and affected one cell per level. Deleting the original way shifted arc IDs and required broader repricing. These are single runs on one neighbourhood. Results depend on edit location, cache state and filesystem support for sharing extents.

### Stable arc IDs on the Romania deletion

Replaying the four changes above against `e6a94f9` and the [stable ID updater](serve.md#stable-arc-ids) reduced writes for the final deletion from 266.04 MiB to 30.11 MiB. Elapsed time including publication went from 2.07 s to 1.59 s. Both runs used the same prebuilt index and Btrfs store settings. These are single-run process output counters, including scratch writes.

All 2,025,554 surviving segments kept their slots. The graph contained three retired slots from the four edits. The updater reused cell prices outside one affected cell per level. Filling gaps in the road class table from the tail also avoided rewriting segment rows that previously changed only because their class numbers shifted. The route and matrix benchmark reported zero differing answers against the previous updater after deletion.

### Stable arc IDs on a Europe deletion

The London test deleted Ballards Lane (way 74) from the 32.30 GB Europe graph. The original graph predates ferry support, so a preparatory name and speed edit brought the turn and pricing tables up to date for both runs. That step took 207.06 s and is excluded below. Both release binaries started from separate reflink copies of that same revision, used the prebuilt group-16 index and ran with a 39 GiB memory limit, swap disabled and a 4 GiB sort budget. Each read 42 PBF blocks and recut seven roads.

| Updater | Time including publication | Cumulative writes | Exclusive revision space | Surviving segments renumbered |
|---|---:|---:|---:|---:|
| Previous, `e6a94f9` | 218.92 s | 26.39 GiB | 12.04 GiB | 133,089,627 |
| Stable IDs, `cfe8ca1` | 220.84 s | 25.94 GiB | 11.62 GiB | 0 |

All 185,940,898 surviving segment slots kept their way ID and starting reference index. Three slots on way 74 and one on neighbouring way 1355414952 retired. One surviving span changed its end. Both updaters produced the same ordered active spans, endpoint IDs, lengths and potential speeds. The Europe benchmark with load testing disabled and one repeat returned identical results for 318 route requests (284 successful) and 12 matrices. Both versions routed the original London test points around the deletion in 75.116 m and 11.488 s.

Preserving arc IDs alone gave little storage benefit on this edit. Removing two vertices changed endpoint IDs on 133,090,288 surviving segments, even though no surviving class or policy group number changed. The repeated traffic signal table lost one entry, triggering full cell repricing despite unchanged turn restrictions and only one affected cell per level. Times are single runs. Writes use GNU time filesystem output counters, including temporary writes. Exclusive revision space comes from Btrfs.

### Stable vertices and local cell pricing

The Ballards Lane deletion above was repeated with [stable vertex IDs](serve.md#stable-arc-ids) and [local signal and turn updates](reroute-engine.md#mixed-edits-and-changes-to-the-road-network). This run used the same source, preparatory edit, index, Btrfs settings and 39 GiB memory limit. The earlier stable-arc run provides the baseline. Each measurement covers one update and publication, excluding preparation.

| Europe deletion | Stable arcs only | Stable vertices and local pricing |
|---|---:|---:|
| Elapsed | 220.84 s | 157.21 s |
| Cumulative writes | 25.94 GiB | 3.12 GiB |
| Exclusive revision space | 11.62 GiB | 2.55 GiB |
| Surviving segments with changed endpoint IDs | 133,090,288 | 1 |

All 145,671,255 surviving vertex IDs and 185,940,898 surviving segment IDs stayed in place. Two vertices and four segments retired. One remaining span extended to a different endpoint. Removing one repeated signal required pricing just one cell at each of four levels. The turn rules stayed unchanged. All 318 route results and 12 matrices matched the previous run. The London detour matched down to the trace and snap IDs. That version still rebuilt adjacency, lookup and connectivity tables.

Two successive synthetic deletions of real Romanian turn relations compared the previous full pricing pass with local pricing. Both resulting RR files matched byte for byte. Removing relation 28772 inside one cell took 1.48 s and wrote 10.61 MiB, down from 1.97 s and 47.84 MiB. Removing relation 29650 across two finest cells took 1.65 s and wrote 68.60 MiB, previously 1.97 s and 68.64 MiB. In the latter case the updater reconstructed crossing tables and reused unaffected prices. The write figures include temporary tables. The Romania build was also byte-identical to the existing graph and the routing comparison found no differences.

### Reusing derived tables in Europe

The same Ballards Lane deletion used the prebuilt Europe index, a 4 GiB sort budget and a 39 GiB memory limit with swap disabled. Each column represents one timed update including publication. The baseline is the stable-vertex run above. GNU time counts filesystem outputs including scratch files. Btrfs reports the space exclusive to the new revision. Both graph files have a logical size of 30.08 GiB.

| Metric | Stable vertices | Reused tables |
|---|---:|---:|
| Elapsed | 157.21 s | 141.38 s |
| Cumulative writes | 3.12 GiB | 598.68 MiB |
| Exclusive revision space | 2.55 GiB | 544 KiB |
| Peak process RSS | 49.96 GiB | 55.11 GiB |

The base adjacency offsets, arcs and both OSM lookup sections kept their positions, sizes and checksums. The replacement adjacency section used 72 bytes. All three modes reused connectivity labels. Every surviving vertex and segment kept its ID. All 318 route results and 12 matrices matched. The London detour differed only in the reported graph format. Peak process RSS includes mapped pages and can count shared pages multiple times. It rose in this run even though the same cgroup memory limit held. The storage savings depend on reflinks and the layout of the particular edit.

### Local verification of routing updates

A graph store published with a replication source keeps a [disposable summary](reroute-engine.md#graph-publication) for each revision. Budget 16 bytes per road class including the reserved slot, four bytes per finest cell and four bytes per active junction with a barrier tag set, plus a small header. The 92,166,732,036-byte planet graph used 519,084,436 bytes for this cache. On Btrfs, after the first partial minute the new summary had 5.01 MiB of exclusive extents and the new graph had 2.96 GiB. Logical store limits still count the full files.

The [planet replay](build-parity.md#planet-routing-updates) used a shared OSM store and kept the graph and scratch files on one Btrfs volume. Plan for larger temporary files when a new crossing shifts the packed cell price tables or when new OSM IDs sort early in the node and way indexes. Reflinks let the writer share aligned, shifted runs directly with the scratch file. Repacking the suffix still takes space and time. The graph updater also processes summary rows, interned tag dictionaries, the rule context and the cumulative edit fingerprint on each mixed update.

For the Romania regression check, the previous and updated binaries built byte-identical graphs from the same PBF with a 512 MiB sort budget. Fresh builds took 14.84 s and 14.30 s respectively. The warm server comparison with `bench/routing.py --short 10 --long 4 --load 50 --matrices 2 --repeat 2` found no differences in route or matrix answers across the three modes.

### Live replication in batches

The [two 15-minute planet windows](build-parity.md#fifteen-minute-planet-replication) used the same original graph and tile format. At publication, Btrfs reported 16.69 GiB and 15.40 GiB of exclusive graph extents respectively, plus 6.63 MiB and 6.53 MiB for their update summaries. These are incremental extents while the previous revision is retained. They exclude temporary tables. The graph processes had 39.67 GiB and 38.38 GiB peak RSS, which includes shared and multiply mapped pages. GNU time reported filesystem input of 232.68 GiB and 104.57 GiB and output of 19.67 GiB and 16.09 GiB for routing alone. A first pass over the packed road data or a full mode rebuild can dominate the cost of a small compressed download.

Keep the served MBTiles file on a filesystem that supports reflinks if using the [live publisher](reroute-engine.md#publish-every-15-minutes). The previous file and a private staging file each have the full logical length. They share unchanged extents. Allow extra space for SQLite's rollback journal, changed pages, and any old revisions pinned by readers. A rendering hook that restarts a single container can interrupt requests briefly.

For the second window the 282.25 GB archive used 113.36 MB of exclusive extents with the previous copy still retained. Sampling the SQLite journal every 250 ms observed a high of 109.93 MB. This can miss shorter peaks and excludes other scratch files. The archive included two small audit tables that recorded changed tile addresses and contributor keys for comparison.

The [eight-window parallel replay](build-parity.md#eight-consecutive-windows-with-parallel-updates) used a shared 39 GiB publisher scope with swap disabled. This limit included filesystem cache and excluded the serving processes. The scope reached its limit. Sampling every 500 ms observed up to 11.60 GiB of anonymous memory and a 123.08 MiB SQLite journal. Sampling began during the first batch and can miss peaks. Individual peak RSS figures of 40.37 GiB for routing and 1.97 GiB for tiles include mapped pages and should not be added together. Pass `--serial` to the publisher to avoid overlapping the two commands on a smaller machine.

With the preceding graph still retained, Btrfs reported 17.63 GiB of exclusive extents for the final 92.18 GB graph and 6.56 MiB for its summary. The final 282.29 GB MBTiles archive had 368.55 MiB of exclusive extents with the first hour's archive retained. The latter figure covers four updates. These measurements exclude scratch space and older revisions pinned by readers.
