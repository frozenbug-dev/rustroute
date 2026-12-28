---
title: Serve your own region
description: Replace the Monaco example with a map of your service area.
---

## Choose an extract

Download a regional `.osm.pbf` from [Geofabrik](https://download.geofabrik.de/). Include a margin around your service area so that a route can leave it and come back. Save the file as `data/in/region.osm.pbf`.

## Build and check the graph

Use the [rustroute CLI](/cli) from the directory containing `data/`.

```sh
mkdir -p data/out
rustroute build data/in/region.osm.pbf -o data/out/region.rr
rustroute validate data/out/region.rr
```

Review the build diagnostics for missing nodes and unresolved turn restrictions. Validation checks the file's integrity. It cannot detect missing roads in the source map. Use `build --strict` if incomplete input must stop the build.

If temporary disk space is tight, set `--tmp-dir` to a directory on a larger disk. See [graph size and memory](/scale) for sizing guidance.

## Make the graph available

With a native binary, run the following command.

```sh
rustroute serve data/out/region.rr --listen 127.0.0.1:8091
```

With Docker, publish the port and point the server at the mounted graph.

```sh
docker run --rm -p 127.0.0.1:8091:8091 -v "$PWD/data:/data" \
  quay.io/frozenbug/rustroute serve out/region.rr --listen 0.0.0.0:8091
```

Check [server health](http://localhost:8091/health) for the graph name, then [request a route](/reference) using two points inside your extract. To switch to newer map data, rebuild the file and restart the server. Existing processes keep serving the graph they opened.

For a service with a viewer, adapt the [Docker Compose example](https://github.com/frozenbug-dev/rustroute/blob/main/examples/docker/compose.yaml). Set `REGION=region` to match the file name above.
