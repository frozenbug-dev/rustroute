# Comparing full builds

## MBTiles and graph builds from one snapshot

Save a release binary from the previous engine as `/path/to/previous`. The comparison builds four MLT archives and one routing graph per version. It checks SQLite integrity on the candidate and compares the metadata and every coordinate and tile payload through the standard `tiles` view. SQLite page sizes and page placement may differ. The graph must match byte for byte.

```sh
cargo build --release --locked
python3 bench/build_parity.py data/in/romania.osm.pbf data/out/parity-romania --previous /path/to/previous --sort-mib 64
```

On December 31, 2026 the input was a 335,605,561-byte Romania PBF (SHA-256 `1954ad915d5b62887aeab26bb6144a708cbb22bed3f9c79f6636dec6ecccf286`). Both builds used packed tile nodes, 64 MiB sorts and no external layers. The reference was `7ed390e`. All 749,058 stored tiles matched and `bench/routing.py --compare` found no differing answers on the identical graphs.

| Output | Tiles | Peak MB before | Peak MB now | Output MB before | Output MB now |
| --- | ---: | ---: | ---: | ---: | ---: |
| Basemap | 119,229 | 888.18 | 609.64 | 408.67 | 374.54 |
| Indoor only | 780 | 279.93 | 235.88 | 0.65 | 0.65 |
| Streets only | 160,861 | 702.32 | 380.57 | 411.16 | 380.57 |
| Combined | 468,188 | 2,263.73 | 1,096.22 | 1,180.21 | 1,096.22 |
| Routing graph | — | 2,806.27 | 599.31 | 355.63 | 355.63 |

Peak is the largest observed sum of named file sizes in each fresh working directory, including the archive under construction. The script samples every 40 ms and checks the final size. Short peaks can be missed. These decimal MB figures exclude the PBF, previously completed outputs, filesystem overhead and unlinked graph tables. The last of those reached another 417 MB in both graph builds, sampled separately. When building three archives sequentially, add the sizes of already finished files to each stage. The combined build includes extra z15 basemap features.

The tile sort compresses key and source deltas and feature data in independent Zstandard blocks. It releases segments while encoding unless the build is checkpointed. Street geometry and member references use integer deltas. Larger MBTiles archives use 64 KiB SQLite pages to reduce overflow without a second copy for repacking. The routing joins use byte-shuffled deltas in LZ4 blocks and release input files during merging.

## Original standalone binaries

The reference binaries are release builds of rustroute at `dcf74af` and rustile at `90cd740`. Use the same input bytes, compiler, worker count and sort budget for each pair. The archive writer retains its original generator field so existing tiles and archive metadata can compare byte for byte.

### Reproduce the merger comparison

From the repository root, build the candidate once and point the comparison script at the two saved reference binaries. Each run needs a fresh output directory. The script runs builds sequentially, stops on a failed build or a differing byte, and only removes a reference output after comparison succeeds. It keeps both logs and records the SHA-256 of each verified output. Use Python 3.11 or later on Linux with GNU cmp.

```sh
cargo build --release --locked
python3 bench/build_parity.py data/in/monaco.osm.pbf data/out/parity-monaco --rustroute /path/to/rustroute --rustile /path/to/rustile --streets
python3 bench/build_parity.py data/in/romania.osm.pbf data/out/parity-romania --rustroute /path/to/rustroute --rustile /path/to/rustile --streets
systemd-run --user --scope -p MemoryMax=40G -p MemorySwapMax=0 python3 bench/build_parity.py data/in/europe.osm.pbf data/out/parity-europe --rustroute /path/to/rustroute --rustile /path/to/rustile --sort-mib 3072
```

The two budgets cover different things. Routing sorts fixed-width rows in memory and compresses the temporary files. Tile rendering can fill one feature buffer while sorting a second one. The cgroup covers all allocations, mapped pages and charged page cache. The script samples Linux process counters and filesystem space every 100 ms. Short peaks can be missed. Volume growth includes the output and any other writes on the filesystem. Use a quiet volume and keep enough space for the reference file while the second build runs.

## Shared code

`reroute-osm::pbf` decodes blocks for both engines. Routing reads in order and fingerprints the original bytes. Tile callbacks run in parallel with file offsets for progress. The tile reader drops already-read pages to protect its mapped node store, and reads only the blocks with ways after its first pass. A graph build and a tile build remain separate operations with independent scratch directories.

`reroute-streets` parses direct lane connectivity and checks ordered continuations. The tile adapter converts driver-relative positions to the junction's outward view at a split. The two products also share the straight continuation test and slip lane length. Cross-section parsing and the two external sort implementations are still separate.

## Europe results at the workspace merger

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

## Container check

The Linux amd64 musl images built from the original rustile Dockerfile and the merged Dockerfile produced identical Monaco basemap archives. Both differ from the native GNU build in six bytes. The tile diff reported one zoom-14 water polygon with a different floating-point `way_area` value. Use the same target and toolchain for both sides of a byte comparison. The merged container's Monaco graph matched the native graph.
