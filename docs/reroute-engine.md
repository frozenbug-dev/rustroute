# Indexed OSM sources

The experimental Rust library and CLI in [crates/reroute-osm](../crates/reroute-osm) let several consumers use one immutable OSM source (PBF or packed objects), a compressed lookup index and an optional shared replication store. Ordinary rustroute builds and queries need none of these extra files.

## Automatic graph indexing

Run `reroute graph --store DIR update` with the usual base PBF, change file, source and sequence. The first update for an extract builds a compact index with groups of 16 node IDs. That update pays the one-time indexing cost. On Romania the index used about 35.5 MB for a 336 MB PBF. The updater keeps one `source-<sha256>.idx` per base in the graph store and reuses it across restarts and rollbacks. Collection removes it once both the active graph and rollback graph use other extracts. The server does not need the index to answer queries.

The graph store budget includes the finished managed index. Allow extra scratch space for staging and sorting. `--tmp-dir` moves the sort runs to another directory. To avoid creating an index, use `--scan` on each update. This option leaves any existing index in place. If a managed index is damaged, stop the updater, remove that index and retry with the unchanged PBF. The original digest is checked before a new index is installed.

## Updating speed limits

Indexed updates automatically take a shorter path when every edit changes only the general `maxspeed` of an existing road. Rustroute checks the previous source objects, including node order, and checks that access and non-car speeds stay unchanged. It retains geometry, adjacency, connectivity and cell boundaries, then recalculates car costs in the affected cells and their parents. A change that could alter a global speed ceiling triggers a full recalculation of the A* bounds.

The updater changes mapped pages privately. Publication still verifies the revision and benefits from a filesystem with reflink support. It still reads graph-wide tables to maintain road classes and policy groups. Unused tag pairs can persist until a rebuild. The revision retains the original import diagnostics.

See [Europe measurements](scale.md#updating-speed-limits-in-europe).

## Mixed edits and changes to the road network

Mixed edits, ferries, conditional roads, graphs without usable cells and `--scan` use the general updater. It recuts the affected roads and resolves turn restrictions against the new network. It keeps existing road headings and assigns final policy group numbers before writing changed rows. On Linux, placing scratch files on the same reflink-capable filesystem as the graph lets the kernel share unchanged blocks of vertices, segments and growing shape tables. Other filesystems can require full copies.

Rustroute preserves [vertex and arc IDs](serve.md#stable-arc-ids) across updates. It recalculates costs in affected cells and their parents for all three modes. It also recomputes destination-only areas, since a new road can connect previously separate areas. A detached new component or an empty or overfull cell can require a new partition.

The updater checks which signals belong to the same junction in both graphs. When a signal starts or stops counting as a repeat, the updater includes the cells at both ends of that arc. A changed turn restriction adds the cells along both its old and new paths, including intermediate ways. Internal turn history numbers can change across the graph when a rule is added or removed. Rustroute matches histories by their actual arc sequences before reusing prices. If crossings change or histories change order, it reconstructs the boundary tables and only reuses unaffected matrices whose entries and exits still match.

Small updates reuse the mapped adjacency tables and store [changed outgoing rows](serve.md#stable-arc-ids). The node and way indexes stay in place when no slots are appended. For additions, Rustroute sorts the new keys and merges them into the previous order. Each mode can reuse its connectivity labels if a bounded search confirms the change preserves them. Allow space for full reconstruction on larger edits and for graph-wide work on classes, destination areas and publication. See [Europe measurements](scale.md#reusing-derived-tables-in-europe).

## Prebuild an index

```sh
cargo build --release --locked -p reroute-cli
export PATH="$PWD/target/release:$PATH"
base=data/in/romania.osm.pbf
idx=data/out/romania.idx
reroute osm index "$base" "$idx" --sort-mib 256
reroute osm verify "$base" "$idx"
reroute osm probe "$base" "$idx" 6193443330 10699211811 10699211812 255848765
```

Use a new output path. Indexing hashes the PBF, records block offsets and ID ranges, sorts typed child-to-parent pairs and compresses the deduplicated delta-coded postings in independent pages. It retains a small subset of source objects for global access, restriction and connectivity checks. The sort can spill compressed runs beside the index. The sort budget excludes PBF decoding, rule objects and directory metadata. The Docker image also contains the source commands under `/reroute osm`.

The standalone `reroute osm index` command defaults to exact postings. Add `--group 16` to save disk by sharing candidate parents between nearby node IDs. The engine reads the candidates and checks actual membership, so results stay exact. See the [Romania comparison](scale.md#indexed-source-updates). `probe` prints parent count, compressed PBF and object bytes fetched, blocks read and elapsed time as JSON.

Keep the PBF immutable. Opening checks its size and modification time. Reads verify the directory and touched blocks by CRC. The graph updater checks the index’s original SHA-256 against the published graph. Use `verify` to hash the entire source and check every posting page after transfer or suspected damage. If the file’s modification time changed, build a new index. Overlapping ranges in unsorted inputs and geographically scattered edits can still require reading most blocks.

## Pack the source for offline updates

After building the original graph and initializing an indexed basemap with the PBF, you can replace the PBF on the update machine with one immutable object file shared by both engines. Keep the matching index. Packing requires a single additional pass over the indexed PBF and temporary space for the new file beside its destination. It uses no external sort. Use a new destination path.

```sh
objects=data/out/romania.objects
reroute osm pack "$base" "$idx" "$objects"
reroute osm verify "$objects" "$idx"
reroute osm probe "$objects" "$idx" 6193443330 10699211811
```

For graph updates pass `--base "$objects" --index "$idx"`. For an existing [indexed basemap](content/tiles/updates.mdx#read-only-the-affected-regions) use `--osm "$objects" --index "$idx"` with the same coverage, rendering options and cumulative changes. The two engines keep their existing change and rollback conventions. The source checkpoint commands also accept the object file in the PBF position.

The packer checks the original SHA-256 before publishing. The object file contains the source identity, original bounds, versions, coordinates, tags, way references and ordered relation members including roles. Each compressed page covers the same IDs as one original block. Coordinates and references use a separate stream of integer differences within each page. The reader checks the directory and touched pages by CRC. With packed input, `osm verify` checks all object pages, reverse postings and rule context. A local change can still require scattered reads from the object file.

Keep an archival copy of the original extract if you need to rebuild, reindex or run a sequential scan. The object file omits editing history and cannot reconstruct the original PBF. It is an experimental update format. Budget for both source files during conversion and for new snapshots as changes accumulate.

## Update one graph

For an existing [graph store](serve.md#graph-updates), add the index to the usual update. Replace the sample sequence and source with the next sequence and matching provider for your extract.

```sh
graphs=data/out/romania-store
reroute graph --store "$graphs" update 101.osc.gz --base "$base" --index "$idx" --source romania --sequence 101
```

This keeps the graph’s existing compact journal, rollback and hot swap. Both [catch-up](../examples/updates/catch_up.py) and [the replay benchmark](../bench/updates.py) accept `--index`. Omitting it selects automatic compact indexing. Both scripts accept `--scan` for the sequential path.

## Share a source checkpoint

Use this workflow from the initial publication when several consumers need the same changes. Use separate directories for graph and source state. The example assumes sequence 100 in both the PBF and the published graph.

```sh
src=data/out/romania-source
reroute osm init "$base" "$idx" "$src" --source romania --sequence 100
reroute osm checkpoint "$src" routing 100
reroute osm apply "$src" 101.osc.gz --source romania --sequence 101
reroute graph --store "$graphs" update 101.osc.gz --base "$base" --index "$idx" --source-store "$src" --source romania --sequence 101
reroute osm checkpoint "$src" routing 101
reroute osm status "$src"
```

Use the same file bytes for both commands. The source cursor and output publication are independent. If graph publication fails, keep the input file, correct the failure and retry the same sequence. An identical retry is safe. A conflicting retry or a gap fails. The graph verifies the previous source overlay against its own fingerprint and skips its private journal in this mode. Keep passing `--source-store` on subsequent updates.

Only the current and previous source revisions are retained. Register each consumer with `checkpoint` before advancing the feed and acknowledge only durable output. A lagging checkpoint blocks the next source publication. After a graph rollback, move its checkpoint back too before advancing the feed. Reapply the current batch to catch up. Use `release "$src" NAME` to remove a retired consumer. A consumer that loses its required history needs a fresh matching publication.

The writer merges equal-sized runs of batches, syncs new immutable files, atomically replaces the manifest and collects obsolete runs. Readers materialize a snapshot under a shared lock. Pass `--max-mib N` on each `reroute osm apply` to cap the logical bytes of retained and staged compressed runs together. A merge that would exceed that limit leaves the previous cursor active. Budget separately for the manifest, original extract, index, temporary sort files and graph store. Reserve the source directory for the engine, which removes abandoned staging files and unreferenced runs on subsequent updates. Source compaction and queries currently materialize changes in RAM. Watch unique modified object count and memory as the feed ages. To rebase, build a fresh index, source directory and graph from a matching newer extract and publish the verified graph. Keep the old source available until rollback is no longer needed.

## Geometry for downstream consumers

```sh
reroute osm impact "$base" "$idx" "$src" 101.osc.gz --limit 100000 > impact.json
```

Run this while 101 is current. The result includes affected typed IDs, both old and new parent chains, ordered members, tags and the child objects needed to reconstruct geometry. Absent IDs distinguish missing data from objects with empty tags. Coordinates are E7 integers, with optional original nanodegrees in `precise_lat_lon` for finer inputs. Repeat `--relation-type` to expand members only for selected relation types, for example `--relation-type multipolygon --relation-type boundary`. All affected parent IDs are still reported. The object limit guards recursive expansion. The command fails if the limit is exceeded.

This report describes source geometry. [Indexed MBTiles updates](content/tiles/updates.mdx#read-only-the-affected-regions) use the same parent and object lookups to render old and new footprints and rebuild affected layers. Supply the shared index with `tile update --index` during initialization and each refresh. Feed selection, extract clipping and scheduling remain the operator’s responsibility.
