# Indexed OSM sources

The experimental Rust library and CLI in [crates/reroute-osm](../crates/reroute-osm) let several consumers use one immutable OSM source (PBF or packed objects), a compressed lookup index and an optional shared replication store. Ordinary rustroute builds and queries need none of these extra files.

## Ingest once for both engines

Use a new directory on a filesystem with room for compressed sort runs. The importer hashes the PBF, collects reverse references and routing context, and writes compressed object pages in one pass. It publishes the directory when both files are durable. Keep the files together and immutable.

```sh
base=data/out/romania-base
idx="$base/base.idx"
reroute osm ingest data/in/romania.osm.pbf "$base" --sort-mib 256 --group 16
reroute osm verify "$base" "$idx"
reroute build "$base" -o data/out/romania.rr --sort-mib 512
reroute tile update --osm "$base" --index "$idx" -o data/out/romania.mbtiles
```

The graph and tile builds are independent. Run them sequentially to reuse scratch space. Each scans packed pages and runs its own build stages. The tile reader skips pages outside the requested object kinds. For a static archive use `reroute tile build --osm "$base" -o data/out/romania.pmtiles`. Keep the original PBF elsewhere if you need to reindex or recover from corruption. The directory cannot reproduce an original PBF or its editing history.

Existing `osm pack` output can also be used for full builds. Put the matching files in one directory named `base.objects` and `base.idx` respectively. The directory is separate from the writable replication state below.

## Automatic graph indexing

Run `reroute graph --store DIR update` with the usual base PBF, change file, source and sequence. The first update for an extract builds a compact index with groups of 16 node IDs. That update pays the one-time indexing cost. On Romania the index used about 35.5 MB for a 336 MB PBF. The updater keeps one `source-<sha256>.idx` per base in the graph store and reuses it across restarts and rollbacks. Collection removes it once both the active graph and rollback graph use other extracts. The server does not need the index to answer queries.

The graph store budget includes the finished managed index. Allow extra scratch space for staging and sorting. `--tmp-dir` moves the sort runs to another directory. To avoid creating an index, use `--scan` on each update. This option leaves any existing index in place. If a managed index is damaged, stop the updater, remove that index and retry with the unchanged PBF. The original digest is checked before a new index is installed.

## Updating speed limits

Indexed updates automatically take a shorter path when every edit changes only the general `maxspeed` of an existing road. Rustroute checks the previous source objects, including node order, and checks that access and non-car speeds stay unchanged. It retains geometry, adjacency, connectivity and cell boundaries, then recalculates car costs in the affected cells and their parents. A change that could alter a global speed ceiling triggers a full recalculation of the A* bounds.

The updater changes mapped pages privately. A verified update cache supplies segment counts and example ways for each class. Updates still process the compact tag dictionaries and class summaries. Unused tag pairs can persist until a rebuild. The revision retains the original import diagnostics.

See [Europe measurements](scale.md#updating-speed-limits-in-europe).

## Mixed edits and changes to the road network

Mixed edits, ferries, conditional roads, graphs without usable cells and `--scan` use the general updater. It recuts the affected roads and resolves turn restrictions against the new network. It keeps existing road headings and assigns final policy group numbers before writing changed rows. On Linux, placing scratch files on the same reflink-capable filesystem as the graph lets the kernel share unchanged blocks of vertices, segments and growing shape tables. Other filesystems can require full copies.

Rustroute preserves [vertex and arc IDs](serve.md#stable-arc-ids) across updates. It recalculates costs in affected cells and their parents for all three modes. It checks destination-only areas from the changed roads and follows connections across cells. For up to 512 appended vertices that are detached or would overflow a leaf, Rustroute looks for nearby cells with spare capacity using the old spatial index. A cell can contain disconnected roads without connecting them. Old junctions keep their cells. An empty leaf, a larger overflow or a vertex that cannot be placed nearby still triggers a new partition.

An indexed update retains resolved restrictions whose relations and member ways did not change. It resolves edited relations and those using recut ways against the old and new graph, including deleted and partially unresolved restrictions. Relations with several paths need an additional ordering check because spatial numbering may have moved their starts. The compressed rule context still supplies the complete source order, connectivity and diagnostics. The scan-based importer keeps the full resolver.

The updater rebuilds the spatial boxes above changed segments. It checks downstream signals near those segments in both graphs, including approaches along one-way roads. When a signal starts or stops counting as a repeat, the updater includes the cells at both ends of that arc. A changed turn restriction adds the cells along both its old and new paths, including intermediate ways. Rustroute matches turn histories by their actual arc sequences before reusing prices. It patches changed crossings and prices in place when they fit. Inserting a crossing can shift a suffix of the packed tables.

Small updates reuse the mapped adjacency tables and store [changed outgoing rows](serve.md#stable-arc-ids). The node and way indexes stay in place when no slots are appended. For additions, Rustroute locates each insertion by binary search and merges the new keys into the old order. Each mode can reuse its component labels after a bounded search proves connectivity or identifies the vertices to relabel. See [Europe measurements](scale.md#reusing-derived-tables-in-europe) and [planet replays](build-parity.md#planet-routing-updates).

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

Both `osm ingest` and `osm pack` now write version 3 (`RROSM003`). Version 2 files remain readable and benefit from the lookup caches immediately. To get smaller reads on a version 2 source, repack the existing file or ingested directory into a new file. The original PBF is optional. For example, with an existing ingested directory, run

```sh
old=data/out/romania-base
idx="$old/base.idx"
objects=data/out/romania-v3.objects
reroute osm pack "$old" "$idx" "$objects"
reroute osm verify "$objects" "$idx"
```

Budget space for both files during conversion. Upgrade readers before switching to the new file and keep the original until verification succeeds. The existing index, source checkpoint, graph and indexed tile archive stay valid. For full builds, put the new file and a copy of the matching index in a new directory as `base.objects` and `base.idx`.

When packing a PBF the packer checks the original SHA-256. When repacking it verifies each original block by CRC and preserves the source identity. The object file stores the bounds, versions, coordinates, tags, way references and ordered relation members including roles. Each block keeps the original object order for sequential builds. Within a block the writer closes a compressed page after about 128 KiB of uncompressed data, keeping the final object whole. Coordinates and references use a separate stream of integer differences within each page. Sparse lookups use typed ID ranges to skip unrelated pages. The reader checks the directory and touched pages by CRC. With packed input, `osm verify` checks all blocks, pages, reverse postings and rule context.

Each open index caches up to 8 MiB of reverse lookup results, including empty lists. The packed reader also retains up to 32 MiB of selected object data and 32 MiB of decoded pages. The object and reverse lookup caches have separate hash tables capped at 524,288 objects and 262,144 groups. These limits exclude the index directories, working buffers and the caller’s results. Snapshots share only immutable base data. The reader applies replacements and deletions for the requested revision and checks exact membership for grouped node IDs.

Sparse lookups reuse a worker pool per open index, capped at eight workers for packed sources and four for PBF. Workers check and decode independent reads in batches of up to 32 packed blocks or reverse index pages, or 16 PBF blocks. Results are combined in source order, including reverse references that span several pages.

Keep an archival copy of the original extract if you need to reindex or recover editing history. The object file omits that history and cannot reconstruct the original PBF.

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
reroute osm checkpoint "$src" tiles 100
reroute osm apply "$src" 101.osc.gz --source romania --sequence 101
reroute graph --store "$graphs" update 101.osc.gz --base "$base" --index "$idx" --source-store "$src" --source romania --sequence 101
reroute osm checkpoint "$src" routing 101
reroute tile update --osm "$base" --index "$idx" -o data/out/romania.mbtiles --source-store "$src" --sequence 101
reroute osm checkpoint "$src" tiles 101
reroute osm status "$src"
```

Use the same file bytes for both commands. The source cursor and output publication are independent. If graph publication fails, keep the input file, correct the failure and retry the same sequence. An identical retry is safe. A conflicting retry or a gap fails. The graph verifies the previous source overlay against its own fingerprint and skips its private journal in this mode. Keep passing `--source-store` on subsequent updates.

Only the current and previous source revisions are retained. Register each consumer with `checkpoint` before advancing the feed and acknowledge only durable output. A lagging checkpoint blocks the next source publication. After a graph rollback, move its checkpoint back too before advancing the feed. Reapply the current batch to catch up. Use `release "$src" NAME` to remove a retired consumer. A consumer that loses its required history needs a fresh matching publication.

## Publish every 15 minutes

The automatic publisher manages **one combined MBTiles archive** with the basemap, streets and indoor features. The [replication guide](content/replication.md) covers initialisation and how to use the static Docker image with the host publisher. For [separate archives](content/tiles/updates.mdx#refresh-three-separate-archives), apply each batch once and run three tile updates at that sequence before acknowledging `tiles`. Those updates commit independently.

[The live publisher](../examples/updates/replicate.py) follows an HTTPS or local `file://` OSM minute feed. It waits for 15 consecutive files and ingests them once. The graph updater and the street and indoor renderer then read the same pinned source revision in parallel. Use `--serial` to finish routing before starting the renderer on machines with less memory or slow storage.

A batch closes on the fifteenth sequence, so the exact wall-clock interval follows the upstream timestamps. A change at the beginning of a window waits for the rest of the window plus processing time. When the feed is already ahead the publisher processes consecutive windows immediately.

Use an extract and a feed covering **the same region**. The first sequence must be the one represented by the extract. If a PBF ends partway through a minute, reconcile the overlapping minute before starting the loop. Do not send planet changes to a regional build. Start from the [shared checkpoint](#share-a-source-checkpoint) above, using the same source label for the graph and OSM store. Register the `routing` and `tiles` checkpoints only after initializing both outputs at that sequence. For example, with a packed source directory, graph store and source store already at the same sequence:

```sh
# Use the actual sequence, source label and minute feed for this base.
reroute tile update --osm "$base" --index "$base/base.idx" --source-store "$src" \
  --sequence "$seq" --nodes packed --streets --indoor -o "$archive"
reroute osm checkpoint "$src" routing "$seq"
reroute osm checkpoint "$src" tiles "$seq"
reroute serve --graph-store "$graphs"

# In another terminal, with the same variables.
python3 examples/updates/replicate.py "$base" "$src" "$graphs" "$archive" "$feed" \
  --source "$label" --minutes 15 --follow --after-tiles /path/to/reload-tiles
```

Omit `--follow` to process at most one complete batch or resume an interrupted one. With `--follow` the script checks every 30 seconds when there are too few files and retries temporary network failures. Pass `--index PATH` for a separate index. If the initial tile update used `--bounds`, pass the same value here. The example uses the standard indexed, packed-node street and indoor profile. Its default sort budget is 1,024 MiB per command. Use a single publisher for the source, graph and archive.

Each successful batch prints one JSON timing record. Compare `seconds` with the arrival interval to see whether the publisher is keeping up. This includes downloads, source ingestion, both consumers, checkpoints and the optional tile hook. The `graph_s` and `tiles_s` intervals can overlap. Tile time includes staging and publication and excludes time spent waiting for routing.

The graph and tiles activate separately. [Rustroute follows the graph store](serve.md#graph-updates) and reports the active `source_sequence` at `/health`. The script requires Linux with GNU `cp` and a reflink-capable filesystem for MBTiles. It edits a private clone, syncs it and atomically replaces the published file. This keeps the current archive readable during a long transaction. Mount the containing directory in your tile server so new opens see the new file. Give the publisher exclusive write access. It refuses database sidecars such as a WAL.

An open archive or a tile cache can continue serving old bytes. The optional `--after-tiles` executable receives the archive path and final sequence. Have it reopen the archive, refresh caches as needed and return success only when the new tiles are ready. For a single local Martin container, a hook can restart the container and wait for its catalog. That can briefly interrupt tile requests. For uninterrupted service, switch traffic to a ready reader before retiring the old one. Set client and proxy cache lifetimes separately.

For example, save this as an executable hook for a dedicated local container. Set `MARTIN_CONTAINER` to that container's name and `MARTIN_URL` to its local root URL. The readiness check confirms that the catalog is available. To verify content, also request a tile affected by the batch.

```sh
#!/bin/sh
set -eu
docker restart "${MARTIN_CONTAINER:?}" >&2
curl -fsS --retry 8 --retry-all-errors --retry-delay 1 "${MARTIN_URL:?}/catalog" >/dev/null
```

Each consumer acknowledges its own durable output. A finished render stays private until the graph is published and acknowledged. If routing fails, the publisher waits for the renderer to exit, discards the staged archive and leaves the published tiles in place. Restart the same command with the same feed to retrieve and verify those exact files. If only rendering, tile publication or the hook failed, the graph stays active and rerunning finishes tiles from the local source store before requesting more files. The hook must tolerate repeated calls for the same sequence. If a process is killed, check for abandoned `.reroute-*` staging directories beside the archive after stopping the writer.

### Apply a batch manually

`osm apply`, `osm impact` and `graph update --source-store` accept multiple ordered OSC files. Supply one file per sequence, starting immediately after the retained checkpoint. `--sequence` is the real number of the last file. The CLI verifies the count and an ordered digest of the bytes of each file. The operator or feed client verifies the provider's numbering. An OSC file alone does not establish its upstream sequence. For example, starting at 100:

```sh
set -- 101.osc.gz 102.osc.gz 103.osc.gz
reroute osm apply "$src" "$@" --source romania --sequence 103
reroute graph --store "$graphs" update "$@" --base "$base" --index "$idx" \
  --source-store "$src" --source romania --sequence 103
reroute osm checkpoint "$src" routing 103
```

Refresh the archive and acknowledge tiles at 103 as in the single-file example. Only endpoints 100 and 103 are retained. The next batch starts with 104. A malformed file aborts the whole source publication. Repeating the same batch is safe. Without a shared source store, graph updates still accept a single file per publication.

The minute feed can contain a way with a single node. The store preserves its node reference and tags until a later change replaces or deletes it. A routing segment needs at least two nodes. Creating or modifying a way without any node references still fails validation.

## Compact replication changes

Each apply groups edits by OSM ID divided by 268,435,456, regardless of object kind. Only partitions touched by the batch merge runs of the same level. Older runs without a bucket remain a separate tier underneath the partitioned changes. To combine current runs within each partition ahead of time, run `reroute osm compact "$src" --max-mib 4096`. The writer reads sorted records, keeps one pending record per run and emits the most recent version of each typed ID, including deletions. Compaction leaves the base objects and index untouched. The sequence, last batch digest, previous revision and consumer checkpoints stay valid.

Pass `--max-mib N` to `apply` or `compact` to limit retained plus staged bytes for compressed runs and their page directories. The writer syncs the new run before replacing the manifest and collects files that neither retained revision needs. A failed merge leaves the old cursor active. A rollback revision can keep old files alive until the next publication, so explicit compaction can temporarily increase disk usage. Budget separately for the manifest, immutable source, sort files and output archives.

New runs use version 2 of the replication store. Existing version 1 runs remain readable and are loaded into memory when converted. Upgrade all consumers before the first write because older binaries cannot read the new manifest. The writer sorts incoming events in input order within each key, spilling compressed runs when estimated record storage reaches 32 MiB. The limit excludes a single oversized object, parser buffers, merge heads and indexes. The byte budget includes compressed spills. Graph reconstruction still holds affected IDs, changed ways and dependency sets. Direct OSC imports without a shared store retain the complete change set.

To keep a large partition out of future automatic merges, find its bucket number in `reroute osm status "$src"` and run `reroute osm compact "$src" --bucket 0` for bucket zero. This writes a checkpoint for that partition and leaves other buckets alone. Later runs merge above the checkpoint until the next explicit compaction. The checkpoint remains an overlay, so this avoids rewriting the original packed source but retains tombstones and replacements for changed base objects.

### Graph publication

On Linux the graph store records the verified file’s device, inode, length and change timestamp. A matching immutable revision can reopen without reading every table. A changed identity or a missing stamp triggers full verification.

Publishing with a replication source writes an optional `graph-N.summary` beside each immutable RR file. It stores counts of live shape points, segment usage and policy group examples by road class, cell occupancy and the slots of junctions with barrier tags. The server reads only the graph. The updater requires a matching verified graph, source fingerprint and SHA-256 digest of the summary. A missing, damaged or obsolete cache costs a reconstruction on the next update. Cache files count against the graph budget and follow rollback and collection. The writer skips the cache when there is insufficient space.

A class can lose its lowest numbered way while another class still establishes the policy group’s exact example. The cache keeps a lower bound for such a class until the exact example matters again. When a local search misses a replacement, the updater probes up to four wider ranges near the affected segments. It scans the remaining gaps in order until the saved segment counts prove that every missing example has been found.

The updater keeps up to 65,536 recut segment slots for local repairs. Connectivity counts only edges that changed for the mode being repaired, up to 16,384. A small component can be relabeled locally even when it loses its root. If sparse adjacency exceeds its storage limits, the writer can merge changed rows with the existing ordered arc table in one pass. Large edits, shape compaction, a changed speed ceiling or an unproved component split can still trigger full work on the corresponding tables.

When a batch renumbers more than 16,384 turn prefixes, the updater locates changed histories in the packed cell boundaries in order. Smaller shifts use individual arc lookups. A cell can have no saved crossings because no public road crosses it or because a route through it exceeded the price format. The updater can recover a parent boundary by canceling matching internal entries and exits in its children, including the full turn history. A check of all outgoing roads can rule out overflow if none leave the cell and the saved occupancy counts confirm complete coverage. If neither check suffices, the updater rebuilds boundaries for that mode.

With Linux reflinks the writer clones the previous file and relocates aligned sections as necessary. For a tracked table inherited from the verified revision, it updates the section CRC using differences on edited pages and hashes the appended suffix. A lost mapping, different file identity or failed range clone takes the ordinary comparison and checksum path. After syncing, the writer reads back changed chunks. It validates affected references, old and new adjacency endpoints, arc totals, class and group removals, and the remaining compact tables. If it cannot establish which references were inherited, it checks the full graph. Without reflinks publication verifies every section. Use `reroute validate` for a full checksum scrub including inherited pages.

A shared revision also records which ordered change runs produced its source fingerprint. Compaction invalidates this shortcut if it changes the run list. To preserve byte compatibility the updater still streams the new canonical overlay digest, gathering routing rules in the same pass. The packed reader retains up to 32 MiB of decoded page data between dependency lookups. Bytes skipped during writing do not measure bytes read. Rebuilt sections, changed sorted indexes and policy tables can still require substantial reads and writes.

### Snapshot reads

`osm probe`, `osm impact`, shared graph updates and indexed tile updates open the compressed runs and verify their directories under a shared lock. They release the lock before processing records. Open file handles keep that revision readable across publication and compaction. Allow disk space for retired runs until the last reader closes them. They may no longer be visible to the writer’s run budget.

Repeated object and parent lookups on one pinned snapshot share up to 64 MiB of validated change page data, including row offsets and reverse references, with a limit of 1,024 pages. Unindexed runs and pages larger than 1 MiB uncompressed use the streaming reader. A full scan or integrity check still reads the underlying data. Allow for separate caches in each process, temporary decode buffers and the largest individual record.

New runs divide version 2 records into independently compressed gzip members. Each page contains one object kind and closes after 2,048 records or after reaching 256 KiB of uncompressed JSON, whichever comes first. The last record can cross the byte threshold. A checksummed gzip extra field describes the typed ID interval, compressed length and the range of referenced IDs for each child kind. The writer also saves a compact `reroute-pages-*.gz` directory alongside each nonempty run. Keep these files together when copying the store. Existing version 2 readers can still stream the concatenated members.

Run `reroute osm compact "$src"` to index an existing current snapshot, including one already compacted into a single unindexed run. The previous revision stays intact. A reader can combine indexed and unindexed runs, scanning the latter sequentially. For a single run already divided into gzip pages, compaction can add the directory without staging the run again. A new reader verifies the directory against the manifest, checks the run identity and length, and verifies each requested compressed page with SHA-256 before using it. Corruption in an untouched page can remain undetected until it is read. Compacting a current revision with a directory checks all its pages. Older runs without a directory still require a complete checksum read on open. The in-memory directory grows with page count. Point lookups decompress pages covering requested IDs. Parent queries read potential child matches in publication order and also check pages covering parents found so far, so newer deletions and removed references take effect. Widely scattered IDs can still touch most pages.

A version 2 scan keeps a decoder and a pending record per run, with memory also depending on the largest individual record. Later runs win, including deletions. The Rust API exposes `Store::reader` for one revision and `Store::readers` for the two sides of an exact batch. The older `Store::snapshot`, `before` and `edit` methods still collect full maps. Graph fingerprints use the same canonical bytes as the original maps.

The base index, edited IDs, affected geometry, graph rules and renderer buffers have separate memory costs. Graph fingerprinting and global routing rule checks still stream the full history. Periodically rebase on a fresh extract to limit that work. Keep the old source available until rollback is no longer needed.

## Geometry for downstream consumers

```sh
reroute osm impact "$base" "$idx" "$src" 101.osc.gz --limit 100000 > impact.json
```

Run this while 101 is current. The result includes affected typed IDs, both old and new parent chains, ordered members, tags and the child objects needed to reconstruct geometry. Absent IDs distinguish missing data from objects with empty tags. Coordinates are E7 integers, with optional original nanodegrees in `precise_lat_lon` for finer inputs. Repeat `--relation-type` to expand members only for selected relation types, for example `--relation-type multipolygon --relation-type boundary`. All affected parent IDs are still reported. The object limit guards recursive expansion. The command fails if the limit is exceeded.

This report describes source geometry. [Indexed MBTiles updates](content/tiles/updates.mdx#read-only-the-affected-regions) use the same parent and object lookups to render old and new footprints and rebuild affected layers. Supply the shared index with `tile update --index` during initialization and each refresh. Feed selection, extract clipping and scheduling remain the operator’s responsibility.
