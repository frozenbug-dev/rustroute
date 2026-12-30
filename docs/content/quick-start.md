---
title: Get started
description: Build a routing graph from OpenStreetMap and request walking directions over HTTP.
---

Use Docker and curl in two terminals, starting in an empty directory with local ports 8091 (API) and 8090 (optional viewer) available.

## 1. Download the map

The [Monaco extract](https://download.geofabrik.de/europe/monaco.html) contains a small road network suitable for a local build.

```sh
mkdir -p data/in data/out
curl -fL -o data/in/monaco.osm.pbf https://download.geofabrik.de/europe/monaco-latest.osm.pbf
```

## 2. Build the graph

The container mounts the local `data/` directory at `/data`, so the output graph appears on the host as `data/out/monaco.rr`.

```sh
docker run --rm -v "$PWD/data:/data" --user "$(id -u):$(id -g)" \
  quay.io/frozenbug/reroute-engine:sha-13b1a45 build in/monaco.osm.pbf -o out/monaco.rr
```

## 3. Start the server

One graph supports all three travel modes and remains available across requests.

```sh
docker run --rm --name monaco-router \
  -p 127.0.0.1:8091:8091 -p 127.0.0.1:8090:8090 \
  -v "$PWD/data:/data" \
  quay.io/frozenbug/reroute-engine:sha-13b1a45 serve out/monaco.rr --listen 0.0.0.0:8091
```

With the server running in the first terminal, check for `"status": "ok"` in the second.

```sh
curl -sS http://localhost:8091/health
```

## 4. Ask for a walk

The request supplies two `[longitude, latitude]` pairs in travel order and enables turn-by-turn instructions.

```sh
curl -sS http://localhost:8091/route -d '{
  "schema": 1,
  "mode": "walk",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "connected": true,
  "steps": true
}'
```

A selection of [response fields](/reference#route-fields) for this walk shows about 774 metres in 9 minutes 18 seconds. Values vary with the extract.

```json
{
  "distance_mm": 774442,
  "duration_ms": 557598,
  "legs": [{"steps": [{"instruction": "Head north on the footway"}]}]
}
```

## See the route on a map (optional)

In the second terminal, start the viewer on the router's Docker network using a hosted base map. The viewer is a separate image. If you cannot pull it, run `docker build -t quay.io/frozenbug/reroute-viewer ./viewer` from the [matching checkout](/cli#matching-source-checkout) first.

```sh
docker run --rm --network container:monaco-router \
  -e RUSTROUTE_SERVE=http://127.0.0.1:8091 \
  -e RUSTROUTE_PUBLIC_API=http://localhost:8091 \
  -e RUSTROUTE_BASE=positron quay.io/frozenbug/reroute-viewer
```

Open [the Monaco walk](http://localhost:8090/?graph=monaco&mode=walk&a=7.4212,43.7379&b=7.4281,43.7412) to see the same coordinates on the map or switch modes to compare routes. When finished, stop the viewer before the router with Ctrl+C in each terminal.

## Where to go next

Reuse the graph from [step 3](#3-start-the-server) to [try a custom profile](/customize), [serve your own region](/serve) with another extract or [keep routing and tiles in sync](/replication) with a matching OSM feed.
