# Comparing builds during the merger

The reference binaries are release builds of rustroute at `dcf74af` and rustile at `90cd740`. Use the same input bytes, compiler, worker count and sort budget for each pair. The archive writer retains its original generator field so existing tiles and archive metadata can compare byte for byte.

## Reproduce

From the repository root, build the candidate once and point the comparison script at the two saved reference binaries. Each run needs a fresh output directory. The script runs builds sequentially, stops on a failed build or a differing byte, and only removes a reference output after comparison succeeds. It keeps both logs and records the SHA-256 of each verified output. Use Python 3.11 or later on Linux with GNU cmp.

```sh
cargo build --release --locked
python3 bench/build_parity.py data/in/monaco.osm.pbf data/out/parity-monaco --rustroute /path/to/rustroute --rustile /path/to/rustile --streets
python3 bench/build_parity.py data/in/romania.osm.pbf data/out/parity-romania --rustroute /path/to/rustroute --rustile /path/to/rustile --streets
systemd-run --user --scope -p MemoryMax=40G -p MemorySwapMax=0 python3 bench/build_parity.py data/in/europe.osm.pbf data/out/parity-europe --rustroute /path/to/rustroute --rustile /path/to/rustile --sort-mib 3072
```

The two budgets cover different things. Routing spills fixed-width rows to disk. Tile rendering can fill one feature buffer while sorting a second one. The cgroup covers all allocations, mapped pages and charged page cache. The script samples Linux process counters and filesystem space every 100 ms. Short peaks can be missed. Volume growth includes the output and any other writes on the filesystem. Use a quiet volume and keep enough space for the reference file while the second build runs.

## Shared code

`reroute-osm::pbf` decodes blocks for both engines. Routing reads in order and fingerprints the original bytes. Graph update scans can skip decompression by original blob ordinal and decode bounded batches in parallel. Tile callbacks run in parallel with file offsets for progress. The tile reader drops already-read pages to protect its mapped node store. A graph build and a tile build remain separate operations with independent scratch directories.

`reroute-streets` parses direct lane connectivity and checks ordered continuations. The tile adapter converts driver-relative positions to the junction's outward view at a split. The two products also share the straight continuation test and slip lane length. Cross-section parsing and the two external sort implementations are still separate.

## Indexed changes

For a disposable replay, run `python3 bench/updates.py BASE GRAPH VOLUME 000001.osc.gz --index INDEX` with a matching [source index](reroute-engine.md). The graph store uses a private reflink where available and writes changed page ranges. On a filesystem without reflinks, reserve space for a complete second graph. Include the persistent index separately when comparing storage budgets.

On the Romania input of 336,010,569 bytes, deleting way 1760 with a group-16 index produced identical graph bytes in the original and merged builds. The new revision occupied 7.11 MiB of exclusive Btrfs space. This measures a single synthetic deletion. For the separate tile workflow see [incremental MBTiles updates](content/tiles/updates.mdx).

## Europe results

On December 29, 2026 both binaries used the same 35,720,126,217-byte Geofabrik Europe extract (SHA-256 `771a30d29aa9fb16be01ee13ff95f27f84f464f529a5d42139e505352109e350`). The 32-thread host used a 40 GiB cgroup limit with swap disabled. GNU cmp found no differing bytes. Monaco and Romania also matched for all three outputs at 512 MiB sort budgets. The archives use OSM input alone, with no external map datasets.

| Europe output | Bytes | Sort MiB | Reference time | Merged time | Sampled peak RSS, reference / merged |
| --- | ---: | ---: | ---: | ---: | ---: |
| RR graph | 32,373,899,116 | 3072 | 29m 33s | 30m 01s | 35.4 / 37.1 GiB |
| Default PMTiles | 25,948,261,929 | 3072 | 5m 06s | 5m 04s | 36.7 / 36.7 GiB |
| PMTiles with --streets | 70,792,254,981 | 1536 | 48m 27s | 50m 40s | 39.2 / 39.1 GiB |

The single runs include cold and warm cache effects. The reference street build was briefly paused for diagnostics during a long pedestrian crossing polygon operation. Full builds still require substantial scratch space. The street build alone had over 215 GiB in intermediate files during rendering. Sampled cumulative writes for the merged graph, basemap and street archive were 454.35, 123.19 and 375.79 GiB respectively. These counters include writes to files deleted before completion.

| Output | SHA-256 |
| --- | --- |
| Graph | `e95359fe71e6751167d6c0d21672844f6dca05b80143e861c05a40a0915e728a` |
| Basemap | `cddeeb7a54e53b2ad30e15114c47ab06605717acb83577ac8934497d861c7107` |
| Streets | `742e54d752003af6cfb216ddbbd820aa277163830dccf0460e73e460adfba107` |

### Europe incremental replay

Both graph stores started from the fresh Europe graph and the same prebuilt 4,634,560,167-byte source index. With a 512 MiB sort budget, deleting way 74 read 42 PBF blocks (11,516,272 bytes), recut seven roads and spilled zero sort bytes. The two updated graph files matched byte for byte. The original updater took 144.98 s and the merged updater took 145.89 s. The merged revision retained 2.81 MiB of exclusive Btrfs data. GNU time reported 12,734,408 filesystem output units (6.07 GiB of writes), including temporary work. The cgroup peaked at the 40 GiB limit. This test covers a local synthetic graph edit, without source index construction or tile regeneration.

## Container check

The Linux amd64 musl images built from the original rustile Dockerfile and the merged Dockerfile produced identical Monaco basemap archives. Both differ from the native GNU build in six bytes. The tile diff reported one zoom-14 water polygon with a different floating-point `way_area` value. Use the same target and toolchain for both sides of a byte comparison. The merged container's Monaco graph matched the native graph.

## Incremental tile checks

Use a fresh build of the final OSM snapshot as the reference. The following comparison reads every reference tile in order and looks up the same coordinate in the updated database. It checks encoding, coordinate count and every uncompressed tile byte. The two containers can have different layouts, metadata conventions and compression.

```sh
cargo run --release -p reroute-tile-archive --example check_update -- fresh.pmtiles live.mbtiles
```

For Monaco and Romania, the reference PBF came from applying the same deletion with libosmium. Removing Monaco way 4224972 changed four basemap tiles and five with streets and indoor layers enabled. The basemap used MLT and the detailed build used MVT. Removing Romania way 1759 re-encoded 256 tiles and changed four. All 119,236 resulting Romania tiles matched. SQLite comparisons also matched the stored payloads and metadata against fresh MBTiles builds for both extracts. Repeating the same changes selected zero groups.

The Romania update index occupied 76 KiB. With eight workers, a 128 MiB sort budget and packed nodes, replaying the edit in reverse used about 532 MiB peak RSS. Reapplying it with sorted nodes used about 1,028 MiB. Packed nodes use a temporary file in each pass. The sort budget excludes node storage and parallel rendering. These single runs illustrate the tradeoff between disk and memory.

### Europe basemap refresh

On the Europe PBF above, the first `tile update` used an OSC deleting way 74. Repeating the command with the original PBF restored that road. Both runs used 32 threads, a 1,536 MiB sort budget, packed nodes and a 32 GiB cgroup limit with swap disabled. The reference was the default PMTiles build already compared with the standalone engine. All 6,076,161 stored tile coordinates and their MLT bytes matched after the refresh.

| Measurement | Initialize | Restore way 74 |
| --- | ---: | ---: |
| Wall time | 5m 44s | 5m 29s |
| Peak RSS including mapped files | 31.5 GiB | 29.3 GiB |
| Feature sort files at the end of rendering | 73.64 GiB | 0 |
| Filesystem writes including deleted scratch files | 124.53 GiB | 47.35 GiB |

The refresh selected seven of 122,138 groups, encoded 426 tiles and changed seven. The final archive occupied 26.90 GiB including 3.06 MiB of update tables. The refreshed file had 1.14 MiB of exclusive Btrfs data against a reflink taken before the edit. The command itself needs no snapshot.

Sampling the refresh work directory every second found a peak of 23.67 GiB, mainly packed nodes and relation members. This excludes the archive and SQLite journal. The two renders used the same scratch budget in succession. The expensive part left is scanning and rendering the full source twice, especially for detailed street builds. The Europe test covers the basemap only.

### Europe refresh with the shared OSM index

The [selective mode](content/tiles/updates.mdx#read-only-the-affected-regions) repeats the same way 74 restoration with `tile update --index`. The initial archive used the Europe PBF, the existing 4,634,560,167-byte shared source index and an OSC deleting that way. Restoring the road used the same inputs without the OSC, a 128 MiB sort budget and an 8 GiB cgroup limit with swap disabled. All 6,076,161 tile addresses and MLT payloads matched the reference PMTiles archive.

| Basemap refresh | Fingerprints | Shared index |
| --- | ---: | ---: |
| Wall time | 328.73 s | 57.36 s |
| Peak RSS | 29.3 GiB | 488 MiB |
| Filesystem writes | 47.35 GiB | 4.74 MiB |
| Tiles re-encoded | 426 | 7 |
| Tiles changed | 7 | 7 |
| Archive size | 26.90 GiB | 29.25 GiB |

The archive spends 2,520,981,504 bytes on per-layer contributor lists and byte lengths. The shared index is separate and can serve both engines. The refreshed database occupied 1.79 MiB of exclusive Btrfs data against its pre-edit reflink. Repeating the same overlay took 0.18 s and read no PBF data blocks.

The seven tiles included 120,379 source roots across the affected layers. Fetching the roots, their geometry and relation context required 144,667 compressed block reads totaling 10.94 GiB. This count includes rereads and excludes index pages and filesystem read-ahead. Objects in the same geographic area often occur in different ID ranges. Large or widely dispersed edits can still be expensive. The measurements are single runs with different memory limits and cache conditions.

On Monaco and Romania, the indexed deletions above each rewrote four tiles. Both the deletion and the restoration matched the corresponding reference archives. For Romania the deletion took 1.17 s, used 250 MiB peak RSS and fetched 3,715 PBF blocks totaling 232.33 MiB. The contributor table occupied 28.37 MiB.

### Reusing dense layer inputs

We repeated the same indexed updates with compressed pre-merge features for layers of at least 4,096 pieces and at most 16 MiB before compression. The threshold limits the extra storage to layers where reconstructing thousands of features can require scattered reads. Other layers retain the original ID lists. The shared OSM index is unchanged.

| Europe way 74 restoration | ID lists only | Dense layers cached |
| --- | ---: | ---: |
| Source objects selected for rendering | 120,379 | 5,399 |
| Compressed PBF blocks read | 144,667 | 3,942 |
| Compressed PBF bytes read | 11,742,883,303 | 520,614,425 |
| Wall time | 57.36 s | 3.38 s |
| Peak RSS | 488 MiB | 378 MiB |
| Filesystem writes | 4.74 MiB | 27.72 MiB |
| MBTiles archive | 29.25 GiB | 31.87 GiB |

The update read 95.6% fewer compressed PBF bytes. This counts requested blocks including rereads, excluding the index, SQLite and filesystem read-ahead. Timings are single runs with different filesystem cache conditions. The archive used 5,328,785,408 bytes for layer inputs and byte lengths. The edit changed seven tiles and occupied 7.20 MiB of exclusive Btrfs data against a pre-edit reflink. All 6,076,161 tile addresses and MLT payloads matched the full build. Repeating the overlay took 0.16 s with zero PBF data blocks read.

Deleting way 1759 in Romania read 633 blocks (62.31 MiB), down from 3,715 (232.33 MiB). The layer input table grew from 28.37 to 37.25 MiB. Starting with ID-only records reproduced the original read count on deletion and the reduced count on restoration. Monaco still needed all eight blocks (708,271 bytes) for way 4224972. Both the deletion and restoration matched the reference tiles on each extract.

### Packed objects shared by routing and tiles

We ran [`osm pack`](reroute-engine.md#pack-the-source-for-offline-updates) and `osm verify` on Monaco, Romania and Europe, in that order. Each pair of consumers used the same immutable object file and existing index. Full builds still used the original PBF. The update commands used the object path as `--base` or `--osm`, with no PBF path supplied. A separate automated fixture test removed the original PBF before looking up objects and parents.

| Extract | PBF bytes | Object bytes | Existing index bytes | Object and index bytes |
| --- | ---: | ---: | ---: | ---: |
| Monaco | 708,462 | 673,134 | 187,486 | 860,620 |
| Romania | 336,010,569 | 295,952,335 | 41,800,098 | 337,752,433 |
| Europe | 35,720,126,217 | 31,227,913,482 | 4,634,560,167 | 35,862,473,649 |

Europe conversion took 288.47 s with 1.24 GiB peak RSS under an 8 GiB limit, including source hashing and page compression. The initial tile build ran concurrently for part of that time. The packer staged the new object file beside its destination and produced no additional sort runs. The combined size projects to about 95.4 GB for a 95 GB planet PBF if Europe's ratios hold. This estimate covers only the immutable source and index. It excludes replication history, graph, tiles and scratch space. During conversion allow space for the PBF as well.

Monaco and Romania tile deletions and restorations matched the respective fresh reference tiles. The Romania deletion read 53,982,361 bytes of object pages. In Europe restoring way 74 selected seven tiles and read 470,308,154 bytes across 3,955 object page reads in 2.25 s with 287 MiB peak RSS. These counts include rereads and exclude reverse index and MBTiles reads. The packed reader processes the same ID ranges as the PBF reader and currently skips the small decoded PBF cache. Individual timings depend on filesystem caching.

All 6,076,161 Europe tile addresses and MLT payloads matched the full PMTiles build. Updated graph files matched the corresponding PBF-backed updates byte for byte on all three extracts. The Europe graph deletion read 44 object pages (10,152,147 bytes), recut seven roads and took 193.17 s under a 40 GiB cgroup limit with swap disabled. GNU time reported 50.86 GiB process RSS including shared mappings. Removing the PBF dependency leaves graph-wide work and publication costs in place.

### Unified ingestion and streaming compaction

We ran `osm ingest` on Monaco and Romania with groups of 16 and a 256 MiB sort budget. The object files matched the earlier standalone packing runs byte for byte. Building from the new directories with 512 MiB sort budgets reproduced the complete PBF-based RR and default PMTiles files byte for byte. Romania ingestion took 9.02 s, peaked at 750 MiB RSS and wrote 54,646,037 bytes of compressed sort runs. The resulting directory contained 337,752,433 bytes. The two builds took 12.17 s for routing and 4.84 s for tiles. An automated fixture test removes the PBF before either consumer runs.

For a separate replication test, 31 synthetic batches each modified 32,768 tagged nodes, advancing the start ID by 30,000 each time. This left five current runs. Explicit compaction took 0.79 s at 15.7 MiB peak RSS. An independent reader checked the IDs and latest longitude of all 932,768 records in the output. Total compressed run storage went from 8,335,604 bytes to 16,284,097 bytes while the previous revision still referenced the old files. Applying batch 32 with the same edits as batch 31 released those files and left 8,527,351 bytes. The memory measurement covers compaction alone. At the time of this run, consumer snapshots still held the cumulative changes in memory.

For Europe, the full builds used a directory containing the earlier packed objects and index. GNU cmp confirmed the complete graph and default PMTiles archive matched the original PBF-based builds byte for byte. The graph took 28m 36s and the basemap 7m 57s under separate 40 GiB limits. These are parity runs with overlapping work, so the timings do not isolate throughput.

A separate single-pass Europe import with a 3,072 MiB sort budget, groups of 16 and a 12 GiB memory limit took 17m 33s at 5.42 GiB peak RSS. It wrote 6,234,169,610 bytes of compressed sort runs. The 31,227,913,482-byte object file matched the standalone pack exactly. The new reverse index used 5,494,820,812 bytes versus 4,634,560,167 for the earlier saved copy. An independent comparison verified the same source identity, block directory, rule profile, decompressed context, page ranges and decoded bytes of all 237,888 posting pages. The compressed representations differed. This brings the measured source directory to 36.72 GB, or roughly 97.7 GB for a 95 GB planet if the same ratio holds.

### Streaming snapshot reads

On the same 932,768-node history at sequence 32, `osm probe` for node 20000030000 on the Monaco source returned no parents and read zero base blocks. Peak RSS fell from 862,372 KiB to 20,392 KiB and elapsed time went from 0.73 s to 0.58 s. This isolates the cost of reading the history. The probe still scans the compressed runs for parent references.

Initializing indexed Monaco tiles from sequence 31 with a 128 MiB sort budget peaked at 134,892 KiB RSS. Refreshing to the identical contents of sequence 32 took 1.10 s at 19,428 KiB RSS and read zero base blocks. All 99 tile payloads matched the PBF-based reference at both revisions. The synthetic node tags added no rendered features. A separate shared graph update deleting way 4224972 reproduced the previous Monaco RR file byte for byte.

Deleting way 4224972 on top of that history changed four tiles and read 13 packed blocks (1,356,780 bytes). The resulting 98 tiles matched the earlier edited archive byte for byte. Restoring sequence 32 recovered the original reference payloads. The edit took 7.61 s at 70,140 KiB peak RSS and the rollback took 7.45 s at 73,900 KiB. Both operations made repeated sequential passes over the compressed changes.

For Monaco, Romania and Europe, we applied two successive revisions of a synthetic node and then deleted a real way. With relation expansion limited to multipolygons, the complete `osm impact` JSON matched byte for byte before and after compaction for each region. These checks cover snapshot resolution on the packed regional sources.

### Indexed compressed changes

Compacting the 932,768-node Monaco history at sequence 32 produced 456 gzip pages. The indexed run took 8,297,712 bytes versus 8,237,922 bytes for the same compacted records without pages, an increase of 0.73%. Decompressing both gave identical bytes. The parent probe for node 20000030000 took 6.5 ms inside the CLI, including opening the source and checking the run digest. Its peak RSS was 20,664 KiB.

With a fresh indexed MBTiles archive at sequence 32, an unchanged refresh took 0.01 s. Applying the same way deletion at sequence 33 took 0.10 s at 89,032 KiB peak RSS and rollback took 0.10 s at 90,620 KiB. The earlier streaming runs took 7.61 s and 7.45 s at 70,140 and 73,900 KiB respectively. The edit touched four tiles and read the same 13 base blocks. All 98 remaining tile payloads matched the edited archive and rollback restored the 99 reference tiles. The synthetic node pages were disjoint from the way edit. Overlapping edits require more decoding.

We repeated the way deletion together with a tombstone for node 20000030000 inside an existing page. The edit took 0.11 s and restoring just that node took 0.07 s with zero base blocks read. Both tile comparisons passed and the saved record changed from a tombstone back to the original node. Updating an older unindexed record archive took 3.29 s for the first changed revision, then 0.10 s to roll back using the new index.

A separate Monaco graph update from a reindexed store reproduced the previous RR file byte for byte. The Monaco, Romania and Europe impact reports also matched the earlier unindexed reports before and after compaction.

### Per-page verification and archive writes

On the same 932,768-node Monaco history, the 8,297,712-byte run gained a 34,665-byte compressed directory (0.42%). Upgrading an existing single paged run succeeded under an 8 MiB total run budget and preserved the original run bytes. The parent probe took 2.75 ms inside the CLI, down from 6.5 ms. A corruption test changed the last page and confirmed that an unrelated lookup still succeeded while reading the damaged page or compacting the run failed.

SQLite triggers recorded one 140-byte payload insertion for the way deletion and one 140-byte payload deletion on rollback. All 456 previous payloads stayed in place. These figures exclude tile writes, directory rows, SQLite bookkeeping and the journal. Both operations took 0.04 s, down from 0.10 s, with peak RSS of 84,108 KiB and 88,160 KiB respectively. The archive with audit triggers after rollback occupied 8,937,472 bytes versus 8,712,192 bytes for the earlier chunked archive. Adding a node deletion inside an existing page also replaced one 18,187-byte payload with an 18,190-byte payload. Restoring that node took 0.01 s and read zero base blocks.

The edited and restored tile payloads, including those from an upgraded chunked archive, matched the reference results. The updated Monaco graph and the Monaco, Romania and Europe impact reports also matched the earlier versions byte for byte.

### Shared street and indoor updates

The combined zoom 0–15 MLT tests used packed sources, shared replication snapshots and both `--streets` and `--indoor`. The Monaco and Romania deletions changed five and six stored payloads respectively. After rollback, streaming comparisons matched all 207 Monaco and 468,203 Romania payloads against the initial archives. The encoder can also visit empty tiles that have no stored payload.

The Europe archive contained 22,701,698 stored addresses. Deleting way 74 changed one tile per zoom from 8 to 15. The updater found eight groups, encoded 490 candidate tiles and derived street geometry for 64 of 10,711,669 street tiles. The initial render took 46 min 7 s, the deletion took 16 min 4 s and repeating the edited snapshot took 0.53 s. The two scans of a changed snapshot still include all source objects, building joins and road segmentation. The memory limit was 35 GiB without swap and the sort budget was 1,536 MiB. The initial build overlapped planet ingestion.

On the same Europe deletion, the graph update read 36 packed blocks totaling 8,021,609 bytes and recut seven ways. It took 155.06 s including publication under a 35 GiB memory limit. The reflink writer skipped 32,370,965,224 bytes of the 32,373,899,336-byte file. The result matched the earlier PBF-backed update byte for byte.

### Compressed tile scratch files

With a 128 MiB sort budget, the Romania combined build spilled 1,963 MiB of features in plain runs and 992 MiB with independent LZ4 blocks. Peak RSS was 3,780,628 KiB and 3,802,552 KiB respectively. GNU time reported 10,470,576 and 6,467,688 filesystem output units for the complete commands, including street sorts and the output archive. The runs shared the machine with a planet render, so these timings are unsuitable for speed comparisons. All stored tile addresses and bytes matched the earlier 512 MiB build.

## Planet with streets and indoor layers

The test used the 96.2 GB planet PBF with replication timestamp 2026-11-30 00:59:59 UTC and SHA-256 `8ffa02a31a4035e22349ec0f2d1b95e4afe2ca62985cf436c90ba2b7261853ab`. The host had 32 threads, 61 GiB RAM and Btrfs with transparent compression. Builds ran in separate memory scopes with swap disabled inside each scope. The numbers below are individual wall times and logical file sizes. Some verification, ingestion and comparison jobs overlapped.

The shared ingest used a 3,072 MiB sort budget and groups of 16. In 58 min 58 s it published 75,000,094,411 bytes of packed objects and an 11,444,269,925-byte index. Full source verification passed. Both builds below used that directory without reopening the PBF.

The graph build used a 4,096 MiB sort budget and a 42 GiB memory limit. It took 1 h 32 min 58 s and produced a 92,166,732,036-byte graph. Validation counted 415,748,931 vertices, 538,007,105 segments and 1,071,313,085 usable arcs. Diagnostics counted zero missing references, 78,421 unresolved restrictions and 59,074 unsupported restrictions. The graph sort reported 1.16 TB in cumulative spills. Sampling the named sort directory every 20 seconds found a high of 576 GB. This excludes unlinked working tables.

The initial MLT MBTiles archive used `tile update` with `--streets --indoor --nodes packed --sort-budget 1536` and the shared source at sequence 7394300. Zooms 0 through 15 took 4 h 17 min 22 s under a 42 GiB limit and produced 258,250,747,904 bytes. This first run used uncompressed temporary records and reached 941 GB of named scratch files. The unchanged snapshot took 0.20 s. A full `tile inspect` decoded 215,767,541 stored tiles in 2 h 22 min 27 s. Zoom 15 had 155,026,099 tiles. The archive included 845,989,948 street parts, 317,244,020 lane markings, 5,323,042 lane arrows and 3,274,569 features across all five indoor layers. These are counts of tiled features, including clipped pieces and repeated features.

### Planet replication replay

The first minute straddled the extract timestamp. We retained only events strictly newer than the snapshot from minute 7394301, then used the same filtered OSC for the source, graph and tiles. It contained 1,758 events. The impact report found 1,838 affected IDs including parents. On a separate copy of the source state, applying minutes 7394302–7394304 took 0.03–0.06 s per complete minute. The final impact report was byte-identical before compaction, after checkpointing bucket zero and after compacting all buckets.

The first update read 586 packed blocks totaling 733,777,328 bytes, recut 355 roads and joined 1,479 nodes without a sort spill. The original replay rebuilt the partition and took 62 min 8 s. The memory limit started at 22 GiB and was raised to 42 GiB after the tile build. With geographic restriction resolution and nearby cell placement, a separate 42 GiB run retained the partition, marked 12 leaf cells dirty and took 15 min 6 s. The different memory limits and overlapping jobs prevent a controlled speed comparison. Graph counts, source fingerprint, restrictions and diagnostics matched. The test compared car, bike and walk routes in Monaco and 18 requests near edited roads in Arizona, New York and Greece. The route responses agreed after excluding the search work counter `settled`.

The combined street and indoor update for that minute took 2 h 16 min 11 s under a 42 GiB limit. It found 17 changed groups, generated street detail for 253 tiles, encoded 1,057 candidates and committed 19 payload changes. A comparison of both tile address tables found 215,767,541 entries each and exactly 19 different payload IDs. All 19 payloads differed in bytes and decoded successfully, including 3,479 street parts, 2,141 lane markings, 85 lane arrows and 43 indoor features. Repeating the same sequence took 0.22 s.

With compressed temporary runs, named scratch files peaked at 202,773,504,239 bytes during the refresh. This is a measurement of a sparse refresh. The full planet build has yet to be measured with compressed runs. Linux disables speculative read-ahead for packed node maps of at least 32 GiB. Even so, the refresh recorded about 5.6 TB of filesystem reads. The detailed renderer still runs the source pipeline twice, once to detect changes and once to rebuild groups, including global building joins and street segment collection. The shared store removes the PBF dependency, but the cost of those scans prevents minute-by-minute detailed rendering.

The final graph writer cloned unchanged ranges even when a growing table shifted later sections. The Europe replay took 2 min 20 s and matched the reference update byte for byte. The planet replay took 15 min 51 s under a 42 GiB limit and matched both the validation report and every byte of the preceding 15 min 6 s replay. The writer skipped 88,982,905,038 of 92,166,748,052 bytes, up from 11,830,268,110 bytes before range cloning. These counts describe graph bytes the writer avoided rewriting. They exclude working files and filesystem overhead. That version still scanned all segments for restriction ways. The [later routing replay](#planet-routing-updates) removed this pass.

## Local updates with street and indoor dependencies

New indexed OSM-only archives store contributor IDs for the street network and building outlines alongside the layer inputs. Tests used the same shared snapshots and way deletions as the earlier group fingerprint measurements. The street and indoor layers were enabled together at zoom 15, with basemap tiles at zooms 0 through 15. The measurements below include publication.

Deleting way 4224972 in Monaco changed five payloads and deleting way 1759 in Romania changed six. Fresh full renders matched every tile before and after each deletion, on repeat and after rollback. Romania took 2.11 s and 270,288 KiB peak RSS on the first deletion. It fetched 414,071,421 packed bytes across 3,266 block reads. The indexed archive occupied 1,263,788,032 bytes after rollback, compared with 1,180,950,528 bytes for a fresh fingerprint archive. Block reads include rereading blocks evicted from the cache.

Europe initialized in 53 min 43 s under a 42 GiB memory limit with swap disabled and a 1,536 MiB sort budget. The initial archive occupied 88,041,365,504 bytes. Deleting way 74 took 20.05 s with 394,924 KiB peak RSS. The same edit previously took 16 min 4 s with group fingerprints. The indexed update fetched 5,449,560,328 bytes across 27,502 packed block reads and changed eight tiles, one per zoom from 8 to 15. Repeating the snapshot took 0.34 s without reading source blocks. Rollback took 16.22 s. A streaming comparison checked all 22,701,698 tile payloads and all 23,268,103 contributor records against the initial database. Every row matched. SQLite allocated different internal payload IDs during rollback.

### Indexed planet replay

The same 96.2 GB extract, packed source, shared sequences and filtered change file from the planet test above were used with a fresh archive. The combined build used compressed spills, `--index`, `--nodes packed`, `--streets --indoor`, a 1,536 MiB sort budget and a 42 GiB memory limit with swap disabled. Initialization took 5 h 35 min 1 s. The indexed archive was 282,245,742,592 bytes, about 24 GB larger than the fingerprint archive. Sampling the named scratch directory every 20 seconds found a high of 389,882,776,084 bytes, excluding the archive, input, unlinked files and other processes. The previous 941 GB measurement used uncompressed spills. The encoder visited 239,657,697 addresses including contributor-only records. The archive contained 215,767,541 visible tiles.

Applying the 1,758 events at sequence 7394301 took 10 min 42.37 s with 964,032 KiB peak RSS. The earlier two-scan update took 2 h 16 min 11 s. The indexed update considered 102 candidate tiles in two batches, derived streets for 19 tiles and changed 19 stored payloads. Comparing the complete before and after address tables found exactly the same 19 changed coordinates as the earlier renderer. Each old and new payload at those coordinates matched its reference byte for byte. Repeating the same snapshot took 0.19 s and read no source blocks.

The largest batch had 90,130 root objects. Indexed lookups read 174,208 blocks totaling 229,220,453,841 bytes including repeated reads. The Linux process counters reported about 47.9 GB of filesystem input and 12 MB of output. Block totals measure logical reads, including page cache hits. The remaining cost is gathering scattered contributors and their dependencies, including blocks evicted between lookups. A local update can still read more logical bytes than the size of the packed source.

A separate streaming comparison of the two initial planet databases matched every coordinate and payload ID in all 215,767,541 address rows and every byte of all 128,545,927 deduplicated payload rows. The new dependency records are separate from the public tile data.

## Reducing repeated indexed reads

These runs started with copies of the same indexed street and indoor archives as above and applied the same deletions and the same 1,758-event planet change. The new reader reuses packed objects and reverse lookup results across dependency expansion, old and new footprints and rendering. Street expansion skips junctions and ways already checked. The last column also uses version 3 of the packed source, made directly from version 2 with `osm pack` and the existing index.

| Extract | Original packed bytes read | New reader, original source | New reader, repacked source |
| --- | ---: | ---: | ---: |
| Monaco | 672,905 | 672,905 | 684,623 |
| Romania | 414,071,421 | 205,729,629 | 91,118,121 |
| Europe | 5,449,560,328 | 2,850,601,292 | 757,114,230 |
| Planet | 229,220,453,841 | 112,477,934,915 | 5,240,153,639 |

These are compressed object bytes read by the application, including file cache hits and repeated reads after eviction. They exclude reverse postings, directories and SQLite reads. Monaco already fit in the old cache and the smaller pages cost a little extra space. The repacked sources cut logical object reads by 78% in Romania, 86% in Europe and 97.7% on the planet. On Europe the new reader took 14.31 s on the existing source and 7.07 s after repacking, compared with 20.75 s for the original reader.

Repacking the planet took 9 min 12 s with 2,035,304 KiB peak RSS. The object file grew from 75,000,094,411 to 77,066,461,102 bytes (+2.76%). The 11,444,269,925-byte index was reused. The conversion needed space for the new object file alongside the old one and used no PBF or sort runs. On Monaco and Romania, ingesting the PBF, packing it with the original index and repacking version 2 all produced identical version 3 object files. Fresh graph files, tile payloads and contributor rows also matched the earlier full builds on both extracts.

The planet replay with the new reader on version 2 took 6 min 17.78 s with 1,036,664 KiB peak RSS. The earlier reader took 10 min 42.37 s with 964,032 KiB peak RSS. With version 3 the same update read 126,031 object pages and 626,975,503 bytes of reverse postings. A run shortly after verification took 22.83 s with 1,047,576 KiB peak RSS. Repeating the unchanged sequence took 0.21 s with no source block reads.

A second version 3 replay took 32.36 s with 1,004,212 KiB peak RSS. Immediately before the process started, Linux `fincore` reported zero resident pages for both the packed objects and the index. Other files could still be cached. Linux process counters reported 7.46 GB of filesystem input and 11.92 MB of output. Wall times are single runs with different cache states. Some earlier runs overlapped repacking or comparison jobs. One filtered minute does not establish sustained replication throughput.

Each replay on the original and repacked sources matched the previous updater’s MBTiles file byte for byte on all four extracts. The comparison used shared, uncompressed Btrfs extents at identical physical offsets and compared all other bytes directly. A separate SQLite comparison on Europe matched all 22,701,698 address rows, 20,837,118 payloads and 23,268,103 contributor records. On the planet, both version 3 replays considered 102 candidate tiles and changed the same 19. Separate queries matched the metadata, archived changes and all 19 changed payloads. The reference and replay archives were each 282,246,328,320 bytes.

## Sustained planet tile replication

[The minute replay benchmark](../bench/tile_minutes.py) starts from a stopped, synchronized source store and indexed street and indoor MBTiles archive. It copies the state, makes a reflink of the archive and registers a tile consumer on the copy. Use a new work directory on the same reflink-capable filesystem as the archive. The script needs Linux, GNU time and consecutive local files named by sequence number. For example, with both inputs at sequence 7394301, run

```sh
python3 bench/tile_minutes.py data/out/planet-base data/out/planet-state \
  data/out/live.mbtiles data/out/minutes \
  data/in/changes/7394302.osc.gz data/in/changes/7394303.osc.gz \
  data/in/changes/7394304.osc.gz --verify > data/out/minutes.jsonl
```

The first file arrives immediately. Subsequent files arrive every 60 seconds on a fixed clock, including while an earlier update is running. Each row reports elapsed seconds from starting `osm apply` through the durable tile update and `osm checkpoint`. The time a file waited to start is `wait_s`. The time past the next scheduled arrival at completion is `lag_s`. Set `--interval 0` to drain a backlog without pacing. I/O and peak RSS are for the tile process. The archive size change includes two small tables populated by SQLite triggers that record touched tile addresses and contributor keys.

With `--verify`, the script retries the final sequence and requires an unchanged overlay. It then applies the final state to another copy of the starting archive in one update. It compares metadata, the overlay directory digest, tile bytes and contributor records across the union of touched keys, including deletions. SQLite can assign different internal payload IDs. Both copies and the logs remain in the work directory.

### Planet run

The test used 15 complete OpenStreetMap minutes, sequences 7394302 through 7394316 on 30 November 2026. It started after the earlier partial minute with version 3 packed objects, the same grouped index and the zoom 0–15 archive. Both street and indoor detail were enabled. The OSC files were downloaded beforehand and their sequence numbers and increasing timestamps checked against the matching state files. Timings exclude downloads and routing graph updates.

The first attempt at 7394302 was stopped after 236 seconds before it published a tile. A separate trace started with 52 roads and reached 36,299 roads after 900 hops. A local slip-lane check was following unmarked multi-lane motorways as if turn pockets continued across every junction. The corrected traversal checks the far junction of each such carriageway once. It continues along marked turn pockets and raised roads. All measurements below start again from the original synchronized copies with that fix.

| Sequence | Edits | Candidate tiles | Changed tiles | Object reads (GB) | Peak RSS (MiB) | Update (s) | Lag (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7394302 | 862 | 552 | 58 | 4.09 | 796 | 23.74 | 0.00 |
| 7394303 | 2,710 | 2,516 | 255 | 2.76 | 855 | 23.14 | 0.00 |
| 7394304 | 147 | 639 | 80 | 4.75 | 705 | 25.01 | 0.00 |
| 7394305 | 1,033 | 197 | 35 | 2.22 | 516 | 11.74 | 0.00 |
| 7394306 | 851 | 426 | 137 | 4.88 | 676 | 25.02 | 0.00 |
| 7394307 | 406 | 312 | 43 | 3.75 | 593 | 19.45 | 0.00 |
| 7394308 | 1,352 | 347 | 93 | 7.14 | 862 | 34.51 | 0.00 |
| 7394309 | 298 | 542 | 62 | 10.64 | 1,646 | 54.26 | 0.00 |
| 7394310 | 1,548 | 1,073 | 96 | 6.90 | 957 | 41.91 | 0.00 |
| 7394311 | 655 | 319 | 44 | 2.70 | 579 | 15.21 | 0.00 |
| 7394312 | 727 | 620 | 21 | 3.01 | 713 | 16.75 | 0.00 |
| 7394313 | 17,243 | 3,079 | 113 | 18.49 | 1,104 | 93.34 | 33.34 |
| 7394314 | 13,197 | 1,131 | 533 | 6.01 | 795 | 32.26 | 5.60 |
| 7394315 | 1,462 | 475 | 97 | 5.64 | 711 | 29.57 | 0.00 |
| 7394316 | 1,048 | 336 | 34 | 7.00 | 668 | 33.47 | 0.00 |

The replica applied 43,539 events in 15 updates. It met 13 arrival deadlines, with a median update time of 25.02 s and a mean of 31.96 s. Only sequence 7394313 needed more than 60 seconds of processing. Its 17,243 events included 15,310 deletions. It finished 33.34 s late. Sequence 7394314 took 32.26 s to process but inherited the queue and finished 5.60 s late. The next update caught up. The last checkpoint landed 26.53 s before the next nominal arrival. The 15 updates spent 1.17 s in source publication and 477.79 s in the tile command. This is one 15-minute window on a machine with 64 GB of RAM. It includes file cache hits, and the first attempt had already read some of the first minute’s inputs.

Tile processes read 89.98 GB of compressed objects and 7.24 GB of reverse postings in total. The Linux process counters measured 58.32 GB of filesystem input and 311 MB of output. Peak RSS was 1.61 GiB during 7394309, whose largest batch needed 203,097 root objects. Sampling named scratch files, open unlinked files and the SQLite journal every 250 ms observed a high of 17.63 MB. This sampling can miss short peaks. The archive grew by 3.18 MB. The source store grew from 61,179 to 1,796,164 logical bytes.

There were 1,701 tile writes at 1,559 distinct addresses. Compared with the starting archive, 1,542 payloads changed, 15 tiles appeared and two returned to their starting bytes. All 1,559 final tiles decoded successfully, including 114,887 street parts, 83,263 lane markings, 1,364 lane arrows and 1,898 indoor features. Repeating the final sequence read no source blocks. An independent comparison with the partial starting OSC and all 15 complete files verified the archived changes, including 45,053 distinct object keys and 15,595 tombstones. The earlier Monaco, Romania, Europe and partial planet replays also matched their previous MBTiles files byte for byte after the motorway fix.

For the final cross-check, the ordinary 64-tile cumulative replay was interrupted before committing. A separate validation binary processed all 10,486 candidate addresses in one batch by removing the 64-tile limit in `indexed::apply`. The timed 15-minute run used the normal limit throughout. The single-batch reference took 5 min 19 s and peaked at 5.94 GiB RSS, so budget extra time or memory when validating a large backlog. The two final states agreed on the overlay directory and every tile and contributor byte at all 1,748 locations touched by either replay. The union covered 1,559 tile addresses and 1,634 contributor keys. Internal SQLite payload IDs differed at 1,559 addresses.

### Selecting contributors per batch

The updater used to start each 64-tile batch with the entire edit set, neighboring roads and indoor context. It now records tile, layer and source keys while measuring old and new footprints. Old keys prevent replaying deleted or moved pieces from dense layers. Each batch adds archived contributors for its affected layers. Only street dependency records start a local junction search. This avoids expanding unrelated basemap roads when the batch crosses zoom levels. Tiles that share an indoor element or building in either snapshot form a group. A batch gathers each group it needs once. This keeps floors together across tile boundaries and skips unrelated buildings. The new list of packed pairs is capped at 16 MiB. On saturation, the updater uses the full edit set.

The Monaco, Romania, Europe and partial planet replays matched the previous updater’s MBTiles files byte for byte. On Europe, logical compressed object reads fell from 709,200,577 to 215,735,568 bytes. The 1,758-event partial planet replay fell from 5,240,153,639 to 1,688,136,096 bytes. These replays used the packed version 3 sources and existing archives without rebuilding either.

For the sustained test, both versions replayed the same 15 complete planet minutes above from separate reflinks of the starting archive, using `bench/tile_minutes.py --interval 0` to process each change as soon as the previous checkpoint finished. Both ran with street and indoor detail and the standard 64-tile limit. Each processed 43,539 events across 12,564 candidate tile visits and wrote 1,701 tiles.

| Measurement | Previous updater (`1676963`) | Per-batch selection |
| --- | ---: | ---: |
| Compressed object pages read | 2,008,368 | 1,095,451 |
| Compressed object bytes read | 89.98 GB | 51.57 GB |
| Reverse index bytes read | 7.24 GB | 5.66 GB |
| Peak tile process RSS | 1,648 MiB | 915 MiB |
| Total processing time | 463.06 s | 255.11 s |
| Median update | 22.89 s | 16.46 s |
| Slowest update | 94.40 s | 29.34 s |

Every minute read fewer compressed object bytes and fewer reverse index bytes. Together those reads fell by 41.1%. The largest reduction came on 7394313, whose 3,079 candidate tiles required 49 batches. Object reads fell from 18.49 GB to 5.49 GB. On 7394309, the largest batch went from 203,097 root objects to 36,772 and object reads fell from 10.64 GB to 2.48 GB. The largest remaining batch needed 94,877 roots on 7394313.

Across 167 street batches the renderer processed 446,061 road ways, down from 1,172,323. Across 59 indoor batches it processed 10,863 indoor elements, down from 37,739. Both counts include repeated visits. Grouping indoor tiles made the biggest difference on 7394316, where object reads fell from 6.56 GB with a shared indoor set to 3.27 GB with separate groups.

Linux process counters reported 35.48 GB and 13.97 GB of filesystem input, respectively. Cache conditions varied between runs. Some baseline minutes overlapped builds and development tests, including a second replay of 7394313. The optimized run followed earlier replays of the same inputs. Treat elapsed time and filesystem input as observations for this window. The application read counters include operating system cache hits. Sampling scratch files and the journal every 250 ms observed a high of 17.31 MB on the new run. Short peaks can fall between samples.

The sequential runs matched at all 1,559 touched tile addresses and 1,634 contributor keys. All 282,249,506,816 bytes of the final MBTiles files matched. The comparison checked shared uncompressed Btrfs extents and read the other 182,050,816 bytes directly. Retrying the final sequence read no source blocks.

The ordinary 64-tile updater also completed the cumulative check that previously needed a separate single-batch binary. It processed 10,486 candidate addresses in 164 batches, with peak RSS of 1.49 GiB. Retrying, rendering the cumulative update on a fresh reflink and comparing results took 4 min 14 s in total. The cumulative render used a single SQLite transaction for all 15 minutes. Its journal reached at least 87 MB, so allow more space for a backlog than for a single minute. The sequential and cumulative outputs agreed on every tile and contributor byte at all 1,748 locations touched by either run. The two overlay directories matched, and an independent comparison against the starting partial OSC and all 15 minutes verified 45,053 object keys, including 15,595 deletions.

## Planet routing updates

The [graph update cache](reroute-engine.md#graph-publication) and local table edits keep the existing RR layout. The Monaco and Romania updates matched the pre-change binary byte for byte. The Europe deletion of way 74 matched the 32,373,899,336-byte reference. All three kept connectivity labels for car, bike and walk and checked changed references at publication.

The planet comparison used the same original 92,166,732,036-byte graph, version 2 packed source, shared change store and filtered sequence 7394301 as the earlier range-cloning replay. The updater ran on Btrfs with a 42 GiB memory limit, swap disabled and a 1,024 MiB sort budget. Times include graph publication. They exclude one-time publication of the base graph and the independent byte comparison. The new base publication, including verification and summary generation, took 52.85 s.

| Sequence 7394301 | Previous range-cloning replay | Local update |
|---|---:|---:|
| Wall time | 950.82 s | 50.25 s |
| Peak process RSS | 45.07 GiB | 14.44 GiB |
| Filesystem input | 616.17 GiB | 17.83 GiB |
| Filesystem output | 18.00 GiB | 3.11 GiB |

These are single observations from separate runs. The filesystem figures use GNU time’s Linux counters in 512-byte units and depend on page-cache state. Peak RSS includes mapped pages and can count a physical page in multiple mappings. The update recut 355 roads and joined 1,479 nodes without spilling. It retained the partition and marked 12 leaf cells and three cells at each coarser level dirty. The writer inherited 88,982,908,694 bytes and cloned 2,506,813,440 bytes directly from scratch tables. The latter are changed bytes and still undergo read-back verification.

A full `cmp` against the earlier range-cloning replay matched all 92,166,748,052 bytes. A separate replay of 7394301 with a version 3 packed source also matched, including the output of `reroute validate`. Starting from the byte-identical graph produced with version 2, we applied the next two complete minutes in sequence using the version 3 source. Timings below cover `graph update` through publication and exclude `osm apply`, downloading and independent checks. The first row used an earlier writer without direct scratch cloning.

| Version 3 source | Roads recut | Dirty leaf cells | Wall time | Peak process RSS |
|---|---:|---:|---:|---:|
| 7394301 (partial) | 355 | 12 | 46.16 s | 14.50 GiB |
| 7394302 | 412 | 29 | 51.15 s | 29.13 GiB |
| 7394303 | 281 | 28 | 47.99 s | 16.08 GiB |

Both complete minutes kept connectivity labels for all three modes. In 7394302, a new crossing shifted 5,457,307,892 bytes of packed cell tables. Cloning from scratch reduced filesystem output from 15.73 GiB to 8.26 GiB compared with a replay before that optimization. In 7394303, a removed junction previously triggered a full connectivity pass for each mode. Searching from both ends toward the opposite endpoint and accounting for new links first kept the proof local. Two complete minutes are too short to establish sustained real-time replication.

Both outputs matched their saved replay references byte for byte. For 7394302 the reference was the writer before scratch cloning. For 7394303 it was the replay that rebuilt all three connectivity tables. The comparison checked shared, uncompressed Btrfs extents at identical physical offsets by identity and read all other bytes directly, covering graphs of 92,166,764,680 and 92,166,775,328 bytes respectively.

## Fifteen-minute planet replication

The [live publisher](reroute-engine.md#publish-every-15-minutes) replayed the numbered OpenStreetMap HTTPS minute feed from 30 November 2026 on a separate copy of the planet replica. Rustroute followed the graph directory throughout the test. Martin 2.1.0-full served a read-only mount of the MBTiles directory. The starting checkpoint was sequence 7394301 after the partial minute described above. The replica used a version 3 packed source, the shared index and a zoom 0–15 MLT archive with both street and indoor detail. There was no PBF read during replication.

The publisher ran under a 39 GiB memory limit with swap disabled in its scope and a 1,024 MiB sort budget on the same Btrfs machine. Graph and tile updates ran sequentially. Wall time starts at the source check and includes numbered state and OSC downloads, ingestion, both publications, the local Martin restart and consumer acknowledgements. The server processes and independent comparisons ran outside the update scope. The benchmark drained a backlog without waiting between arrivals. It measures processing capacity once the files are available. Feed delay and the time spent waiting for the fifteenth minute affect the age of the served map.

| Minute sequences | OSM events | Roads recut | Changed tiles | Graph | Tile render | End to end | Time left out of 15 min |
|---|---:|---:|---:|---:|---:|---:|---:|
| 7394302–7394316 | 43,539 | 7,641 | 1,557 | 301.13 s | 309.59 s | 643.96 s | 256.04 s |
| 7394317–7394331 | 46,178 | 11,621 | 3,473 | 212.22 s | 365.05 s | 590.14 s | 309.86 s |

Graph and tile columns time the two update commands. The remaining elapsed time covers the feed, archive staging, publication hooks, checkpoints and recovery. Each row is a separate invocation of the publisher using the same two consumers and running services. The test did not wait for the real-time head. Both windows finished within 900 seconds on this machine. Two historical samples cannot establish a sustained deadline. The maximum measured graph RSS was 39.67 GiB and tile RSS was 1.58 GiB. See [disk and memory measurements](scale.md#live-replication-in-batches) for cache and shared-page accounting.

Two development attempts stopped before graph publication. The first attempted full boundary rebuilds for both car and bike after encountering an empty leaf. The second ruled out overflow in that leaf, then encountered the same ambiguity in its parent. The timed replay started again at 7394301 with the occupancy check at all four levels. The first window still required a full car boundary pass at a different top-level cell, and walking connectivity needed rebuilding. These fallbacks can make a batch substantially more expensive than a small local update. Some source pages were warm from those attempts, and workspace checks overlapped part of the first render.

For the first window, Martin still returned its previously served bytes for tile `15/743/17655` after the archive path changed. A request immediately after restarting the container encountered a connection reset. The publisher withheld the tile acknowledgement. The new server returned exactly the reference bytes on the next probe. We changed the readiness test to retry connection resets and resumed the same batch. The graph stayed at its published revision, the tile command read no source blocks and both consumers reached 7394316. The first elapsed time includes the failed readiness request, the manual delay and the successful 5.91 s retry.

The first window changed 1,557 of 10,486 candidate addresses. A comparison with the [minute-by-minute replay](#sustained-planet-tile-replication) checked every tile payload and contributor list at the 1,748 locations touched by either run. All bytes agreed, including at the two addresses that reverted to their initial contents within the window. SQLite payload IDs and compressed overlay page boundaries differed. The batched overlay used 82 pages instead of 90. Decoding the pages and comparing them with the original partial change and the 15 minute files verified 45,053 distinct object keys including 15,595 deletions.

The second window removed the root of a connected component, so all three mode label tables were rebuilt. All three kept their previous cell partitions and patched their boundary tables. Both RR publications verified the changed chunks. The first graph inherited 74,244,012,182 bytes and the second inherited 75,630,490,510 bytes from the previous revision. The source store grew from about 61 kB to 2.35 MB of logical files over the two windows.

The running server reloaded each graph automatically. The source fingerprints on `/health` and sample car, bike and walk routes matched an independent parse of the starting partial OSC and all complete change files through the relevant sequence. For each window we selected 23 newly created roads with pairs of newly mapped nodes. All 46 live car routes between points one quarter and three quarters along the selected spans used the expected OSM way. On ways 1586636408 and 1586640764 the previous graph found no origin road within 2 m. The updated server routed 35.306 m and 41.756 m respectively.

The second render changed 3,473 of 14,427 candidates. Decoding the published archive confirmed all 91,190 changed object keys against the partial OSC and all 30 complete minutes, including 16,376 deletions. The same test tile changed again. Its HTTP response still matched the first window immediately before the second Martin restart, then matched the new archive bytes after restart. The second publication completed on the first attempt. Only the first window had an independent minute-by-minute tile replay for comparison.

After both publications, full `reroute validate` checks passed on the two 92.17 GB graphs in 90.58 s and 93.45 s. Both source hashes matched the independent reconstruction and both graphs reported zero missing references. These offline checks are outside the publication times.

### Eight consecutive windows with parallel updates

Starting from a verified copy at 7394331, the [publisher](reroute-engine.md#publish-every-15-minutes) replayed the next 120 complete planet minutes from the HTTPS feed. The source timestamps cover 01:31:03 to 03:33:33 UTC on 30 November 2026. Each invocation used `--minutes 15`, the packed source, a 1,024 MiB sort budget per command and a single 39 GiB memory limit with swap disabled for the publisher and its children. The running routing server followed the graph store. The tile hook restarted a dedicated Martin container and waited for its catalog after each publication.

The graph and tile columns are the publisher's overlapping `graph_s` and `tiles_s` intervals. Tile time includes the private archive clone and the serving hook. Elapsed time includes fetching and applying the feed, publication and both checkpoints. Separate correctness probes between invocations and offline file comparisons are excluded.

| Minute sequences | OSM events | Roads recut | Changed tiles | Graph | Tiles | Elapsed | Time left out of 15 min |
|---|---:|---:|---:|---:|---:|---:|---:|
| 7394332–7394346 | 52,761 | 11,202 | 2,928 | 289.29 s | 177.31 s | 310.77 s | 589.23 s |
| 7394347–7394361 | 56,014 | 10,123 | 2,213 | 410.61 s | 178.98 s | 420.88 s | 479.12 s |
| 7394362–7394376 | 37,406 | 5,118 | 1,270 | 148.13 s | 172.20 s | 179.32 s | 720.68 s |
| 7394377–7394391 | 85,001 | 18,194 | 4,459 | 213.68 s | 166.65 s | 224.46 s | 675.54 s |
| 7394392–7394406 | 74,948 | 14,129 | 2,880 | 208.36 s | 160.51 s | 219.46 s | 680.54 s |
| 7394407–7394421 | 24,430 | 4,658 | 1,402 | 234.07 s | 146.55 s | 245.35 s | 654.65 s |
| 7394422–7394436 | 28,040 | 8,776 | 2,263 | 234.57 s | 147.18 s | 255.52 s | 644.48 s |
| 7394437–7394451 | 90,207 | 20,909 | 5,544 | 170.10 s | 201.03 s | 208.42 s | 691.58 s |

All eight batches completed on the first attempt. The publisher processed 448,807 events in 34 min 24 s, with a median of 234.90 s and a maximum of 420.88 s. The most expensive window, ending at 7394361, previously required 657.26 s for the successful graph command and 368.55 s for the successful tile command alone. Those earlier commands ran sequentially. Even excluding a failed attempt and operator recovery, their combined time exceeded 900 s. This replay measures backlog throughput on one machine. Large component splits, changes that require repartitioning, storage pressure and feed delays can still cause overruns.

The source fingerprint on every published graph and every sampled car, bike and walking route matched an independent reconstruction from the changes. Rustroute reloaded all eight revisions. All 301 sampled car routes on newly created roads used the expected OSM way. Replacing the private test executable during the first render also confirmed that an in-flight update survives a deployment.

All four first-hour RR files matched the previous implementation at the same sequence byte for byte. The first two references were regenerated with `4f80e88` and the last two came from the earlier replay. The comparison covered 368,691,341,496 bytes, reading 256,682,162,360 directly and checking 112,009,179,136 by identical shared, uncompressed Btrfs extents. A separate Romania rebuild produced byte-identical graph files and `bench/routing.py --compare` found no differing answers.

The final 92.18 GB graph passed full `reroute validate` in 90.98 s. It contained 415,754,999 live vertices, 538,015,075 segments and 1,071,328,934 arcs. The diagnostics reported zero missing references, 78,420 unresolved restrictions and 59,077 unsupported restrictions. Both restriction counts were unchanged from the reference at 7394391. See [disk and memory measurements](scale.md#live-replication-in-batches) for the publisher's memory limit and shared storage.

At 7394391 the reference and replay had identical tile payloads and contributor lists at all 15,315 locations in the union of their audit tables. The archived change pages agreed with each other and with 321,513 object keys reconstructed from the feed. SQLite payload IDs can differ. The final archive at 7394451 matched all 538,045 keys since the base snapshot, including 31,432 deletions. Repeating that update read zero source blocks.

Across the additional hour, 11,209 tiles changed, 141 were created and one was removed. Decoding the 11,350 resulting payloads found both street and indoor layers. Ten sampled changed tiles served by Martin matched the final archive byte for byte. The second hour used new feed data and had no separate reference render.
