# Europe and planet builds

For the current MBTiles commands, see the [planet guide](../content/tiles/planet.mdx). The [Romania comparison](../build-parity.md) measures the new full-build path, including the three separate archives. Its planet peak has not been measured.

The following results are historical measurements from one 64 GB machine in December 2026. They predate the compressed, segmented tile sort and the new MBTiles page sizing.

## Machine and inputs

| | |
|---|---|
| CPU | AMD Ryzen 9 7950X3D, 16 cores / 32 threads |
| Memory | 61 GiB RAM, 8 GiB swap; planet runs capped at 60 GB with `systemd-run --user --scope -p MemoryMax=60G -p MemorySwapMax=0` (page cache included) |
| Disk | NVMe, btrfs |
| Europe | Geofabrik `europe-latest.osm.pbf`, 35.7 GB, 3.91 billion nodes (2026-12-09) |
| Planet | `planet-261130.osm.pbf`, 96.2 GB, 11.03 billion nodes, 1.24 billion ways, 2026-11-30T00:59:59Z |
| Settings | MLT (default target), z0–14, water polygons, simplified water polygons, Natural Earth, `--sort-budget 1024` for the planet |

## Results

### Planet

| | |
|---|---|
| Build, capped at 60 GB | **21:00**, 15.6M major page faults |
| Archive | 270,461,884 tiles, 70.3 GB PMTiles (85.4 GB as MBTiles) |
| Peak heap (RSS anon) | about 19 GiB; the rest of the 60 GB is the memory-mapped node file and the page cache |
| Disk at peak, besides the PBF | about 250 GB of temporary data (55 GB node file, 193 GB of sort runs), then the archive |

| Phase | Time |
|---|---|
| Pass 1: nodes and relations (packed node file written) | 2:01 |
| Pass 2: ways | 7:10 |
| Pass 3: relations (multipolygons) | 1:34 |
| Shapes: water polygons, Natural Earth | 0:15 |
| Encoding 3.07 billion features into tiles and writing the archive | 9:48 |

The same build took 37:10 with the `MADV_RANDOM` node file (item 3 below), 25:41 without it, and 21:00 once the PBF was read with drop-behind.

### Europe

| | before this work | now |
|---|---|---|
| Build | 11:36 (dense node store, 47M major page faults) | **6:00**, byte-identical PMTiles, 13k major page faults |

## What changed to get here

In the order they were found, with what each one measured.

1. **Packed node store** (`crates/reroute-tile-osm/src/packed.rs`): node coordinates delta-coded in groups of 64 ids, about 4.5 bytes per node, in a file written once and memory-mapped. Europe: 18 GB instead of 50 GB touched of a 108 GB sparse file; 6:00 instead of 11:36. `auto` picks it above 10 GB.
2. **Spill sort memory bound**: records with no feature bytes were not counted against the budget, so one writer could hold 28 GB. Now bounded by the sort budget.
3. **Spill runs leave the page cache**: the first planet run stalled at 68% of pass 2, with 95% of CPU time in the kernel reclaiming pages, because sort runs written at 100 MB/s pushed the node file out of the cache. Now each run is `fdatasync`ed and dropped with `POSIX_FADV_DONTNEED`, and the planet runs use a 1 GiB sort budget. Reading the node file with `MADV_RANDOM` made things worse, not better: with MGLRU the kernel ignores accessed bits of such mappings and evicts them first (Europe: 13k → 9.6M major faults; planet 25:41 → 37:10). It was removed.
4. **The PBF is read with drop-behind** (`POSIX_FADV_DONTNEED` every 64 MiB behind the reader): each pass reads the 96 GB file once, and its fresh pages otherwise push the node file out of the cache. Planet: 25:41 → 21:00, pass 2 702 s → 430 s.

## Since then

In January 2027 the node store got a tighter format, and pass 2 began to announce its lookups and to read the file itself once it is not all in memory (see [the packed node store](../tile-development.md#sorting-storage-and-memory)). Passes 2 and 4 also skip the blocks of nodes, two thirds of the file, and street tiles are drawn several times as fast.

Europe, Geofabrik's extract of 1 January 2027 (35.9 GB), on the same machine with 40 GB of memory, no swap and OSM input alone:

| | Before | Now |
|---|---|---|
| Base map | 4:49 | **4:18**, byte-identical |
| With `--streets` | 50:40 (December 2026, extract of 35.7 GB) | **12:04** |
| Passes 2 and 3 of the base map with 24 GB of memory | stopped after ten minutes, with 15% of the ways read | **2:22** |

The base map takes 4:52 right after another program has written 26 GB. The node file (18 GB) then does not stay in memory as a whole, although it would fit.

The planet has not been built since. By a sample of its blocks, its node file shrinks from 56 GB to 51 GB, and skipping the blocks of nodes saves about 37 s in each of the two passes. In a store of planet size, the lookups of pass 2 took half the time with 36 GB of memory, and a third to a quarter with 10 GB and 5 GB.

## Screenshots

From the planet archive (`data/out/planet.mbtiles`, built from the 2026-11-30 planet with days 5193–5197 of changes applied), served by Martin and drawn by `viewer/index.html`. Taken with `bench/screenshots/shoot.sh planet docs/planet/screenshots docs/planet/views.json`.

| | |
|---|---|
| ![World, z1](screenshots/01-world-z1.png) World, z1 | ![Europe, z4](screenshots/02-europe-z4.png) Europe, z4 |
| ![East Asia, z5](screenshots/03-east-asia-z5.png) East Asia, z5 | ![Nile delta, z7](screenshots/04-nile-delta-z7.png) Nile delta, z7 |
| ![Himalaya, z8](screenshots/05-himalaya-z8.png) Himalaya, z8 | ![Alps, z9](screenshots/06-alps-z9.png) Alps, z9 |
| ![San Francisco Bay, z10](screenshots/07-san-francisco-bay-z10.png) San Francisco Bay, z10 | ![Tokyo, z11](screenshots/08-tokyo-z11.png) Tokyo, z11 |
| ![Rio de Janeiro, z12](screenshots/09-rio-de-janeiro-z12.png) Rio de Janeiro, z12 | ![Cape Town, z13](screenshots/10-cape-town-z13.png) Cape Town, z13 |
| ![Manhattan, z14](screenshots/11-manhattan-z14.png) Manhattan, z14 | ![Sydney Harbour, z15](screenshots/12-sydney-harbour-z15.png) Sydney Harbour, z15 (overzoomed) |
| ![Paris, z16](screenshots/13-paris-z16.png) Paris, z16 (overzoomed) | |

## Next steps

- **Pass 2 under memory pressure.** The node file (51 GB) and the heap do not both fit in 64 GB, so pass 2 reads the node file back as it goes. Shrinking the heap (kept relations with interned roles, the member-way index as a sorted vector) or storing coordinates at 1e-6 degrees (about 9 GB less, but it changes the output) would help.
- **Pass 1 decodes the ways only to skip them,** about 37 s on the planet. The file is sorted by type, so a search for the first block with relations would save that.
