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

On the Romania input of 336,010,569 bytes, deleting way 1760 with a group-16 index produced identical graph bytes in the original and merged builds. The new revision occupied 7.11 MiB of exclusive Btrfs space. This measures a single synthetic deletion. Tile archives still require a fresh build.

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
