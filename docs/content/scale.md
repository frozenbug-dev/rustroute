---
title: Graph size and memory
description: Disk space and memory requirements for building and serving a graph.
---

## Building the graph

Graph size depends on road segments, junctions, shape points and restrictions. During the build, `--sort-mib` limits the buffers for sorting road references, while the graph and its partitions require additional memory.

Smaller buffers can increase temporary disk traffic as the builder writes and merges sorted chunks. Allow space for these files and the new graph. If a running server has the old graph mapped, the old file also occupies disk space until you [restart the server](/serve#replace-the-map).

## Serving the graph

The server memory-maps the graph, allowing requests in the same area to reuse resident pages. Geographically dispersed requests can trigger more disk reads.

The graph also stores crossing costs for nested groups of roads called **cells**. When the stored costs match the request, the search can cross a cell in one step.

| Request | Stored crossing costs |
| --- | --- |
| Built-in rules | Usable across the network |
| Live traffic | Usable outside affected cells |
| Custom profile, context or departure time | Bypassed because costs can change throughout the graph |

## Planning capacity

Size the [search budget](/http#server-limits) for concurrent requests, including [matrices](/optimizer) with unreachable stops. Proving a destination unreachable can require searching an entire connected component.

[Benchmark notes](https://github.com/frozenbug-dev/rustroute/blob/main/docs/scale.md) include hardware and historical measurements.
