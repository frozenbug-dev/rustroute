---
title: Serve your own region
description: Replace the Monaco example with a map of your service area.
---

## Choose an extract

Download a [Geofabrik extract](https://download.geofabrik.de/) to `data/in/region.osm.pbf`, allowing a margin for routes that cross the boundary of your service area.

## Build and check the graph

From the directory containing `data/`, use the [CLI](/cli) to build the graph and verify its integrity.

```sh
mkdir -p data/out
reroute build data/in/region.osm.pbf -o data/out/region.rr
reroute validate data/out/region.rr
```

Review import diagnostics for missing nodes and unresolved turns, which file validation cannot detect. Use `build --strict` to reject any nonzero import diagnostic and `--tmp-dir` to relocate [temporary sort files](/scale#building-the-graph).

## Make the graph available

**Native server**

```sh
reroute serve data/out/region.rr --listen 127.0.0.1:8091
```

**Docker**

```sh
docker run --rm -p 127.0.0.1:8091:8091 -v "$PWD/data:/data" \
  quay.io/frozenbug/reroute-engine:sha-0663c82 serve out/region.rr --listen 0.0.0.0:8091
```

Check the graph name and `source_sha256` in [server health](http://localhost:8091/health) if [requests](/reference) still use old map data.

| Change | Required action |
| --- | --- |
| New extract or updated import rules | Rebuild the graph. Restart a server opened on a single file to load it. |
| New OSM edits | [Publish a graph revision](/replication) and use `serve --graph-store` to follow updates. |
| Different profile or trip context | Supply the new values in the request. |
| Temporary closure | [Publish a live update](/live) to a server with a live store. |

The [Compose example](https://github.com/frozenbug-dev/rustroute/blob/main/examples/docker/compose.yaml) runs the server and viewer together. Set `REGION=region` for the file names above.
