---
title: Get started
description: Build a graph of Monaco and get turn-by-turn directions over HTTP.
---

You'll need Docker, curl and two terminals. Run the commands in an empty directory. We'll use Monaco because its OpenStreetMap extract is small enough to build quickly.

## 1. Download the map

```sh
mkdir -p data/in data/out
curl -fL -o data/in/monaco.osm.pbf https://download.geofabrik.de/europe/monaco-latest.osm.pbf
```

The PBF contains raw map data. To find a walk, rustroute needs to know which paths meet and which ones pedestrians can use.

## 2. Build the graph

```sh
docker run --rm -v "$PWD/data:/data" --user "$(id -u):$(id -g)" \
  quay.io/frozenbug/rustroute build in/monaco.osm.pbf -o out/monaco.rr
```

Look for `data/out/monaco.rr`. This graph contains the road network for walking, cycling and driving. You can reuse it for every request.

## 3. Start the server

```sh
docker run --rm --name monaco-router -p 127.0.0.1:8091:8091 -p 127.0.0.1:8090:8090 -v "$PWD/data:/data" \
  quay.io/frozenbug/rustroute serve out/monaco.rr --listen 0.0.0.0:8091
```

Port 8091 serves the API. Port 8090 is reserved for the optional map viewer. Leave this terminal running. In your second terminal, check that the server is ready.

```sh
curl -sS http://localhost:8091/health
```

Look for `"status": "ok"` in the response.

## 4. Ask for a walk

The first pair is the start and the second is the destination. Each pair puts longitude before latitude.

```sh
curl -sS http://localhost:8091/route -d '{
  "schema": 1,
  "mode": "walk",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "connected": true,
  "steps": true
}'
```

Find `distance_mm` and divide it by 1,000 to get metres. Divide `duration_ms` by 60,000 to get minutes. Read the first `instruction` in `legs[0].steps`. That's where the walk begins. The exact instructions can change as the map changes.

## See the route on a map (optional)

Leave the server running. In your second terminal, start the viewer. It shares the router's network and uses a hosted base map.

```sh
docker run --rm --network container:monaco-router \
  -e RUSTROUTE_SERVE=http://127.0.0.1:8091 \
  -e RUSTROUTE_PUBLIC_API=http://localhost:8091 \
  -e RUSTROUTE_BASE=positron quay.io/frozenbug/rustroute-viewer
```

Open [the Monaco walk](http://localhost:8090/?graph=monaco&mode=walk&a=7.4212,43.7379&b=7.4281,43.7412). The link uses the same two points as your API request. Select cycling to see how the path and travel time change when you switch modes.

## Where to go next

- [Serve your own region](/serve) using a different OpenStreetMap extract.
- [Explore the route response](/reference) to use the geometry and directions in your app.

When you're finished, press Ctrl+C in the viewer terminal first, then in the server terminal. Next time you can reuse the graph and start at step 3.
