---
title: Graph size and memory
description: What determines disk space, build memory and the cost of a request.
---

Graph size depends on the number of road segments, junctions, shape points and restrictions in the extract. Peak build memory also includes sort buffers and partitioning work. At query time, memory use depends on the graph pages accessed and the search state retained by concurrent requests.

## Building the graph

The builder sorts road references to find junctions. When the sort buffers fill, it writes sorted chunks to disk and merges them later. A smaller `--sort-mib` trades memory for disk activity. This budget covers the sort buffers only. The graph and the work needed to partition it require additional memory.

Allow room for temporary files and a new graph alongside the old one. The new file replaces the old graph after a successful build.

## Serving the graph

The server maps the graph file into memory. The operating system brings in the pages a query touches. Repeated trips in one city tend to reuse those pages. Requests scattered across a continent may spend more time waiting for disk reads.

The builder also stores the cost of crossing groups of roads called cells. With default routing rules the search can cross a cell in one step. A closure invalidates shortcuts in affected cells. A custom profile, trip context or departure time can change costs across the map, so those queries explore individual roads.

## Planning capacity

Test the mix your users will send, including long journeys, unreachable stops and concurrent [matrices](/optimizer). A failed search can explore much more of the network than a successful one. The [server limits](/http#server-limits) control simultaneous work and search memory.

For hardware details and historical measurements, see the [benchmark notes](https://github.com/frozenbug-dev/rustroute/blob/main/docs/scale.md).
