---
title: Your first walking route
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

Port 8091 serves the API. Port 8090 is reserved for the viewer in the next tutorial. Leave this terminal running. In your second terminal, check which graph the server opened.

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

## 5. Try a different mode

Repeat the request with `"mode": "bike"`. Compare the first instruction and the duration. Both requests used the same graph, but a cyclist can use different roads and travels at a different speed.

Keep the server running for [the map tutorial](/viewer). When you're finished, press Ctrl+C in the server terminal. Next time you can start at step 3.
