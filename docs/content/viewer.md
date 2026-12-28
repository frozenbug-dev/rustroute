---
title: Follow the route on a map
description: See the same walk, then move the destination and compare travel modes.
---

Leave the [Monaco server](/quick-start) running. We'll connect the viewer to it and use a hosted base map so you can see the streets without running a tile server.

## Connect the viewer

Run this in a second terminal. The viewer shares the router’s network, so it can reach the API on localhost.

```sh
docker run --rm --network container:monaco-router \
  -e RUSTROUTE_SERVE=http://127.0.0.1:8091 \
  -e RUSTROUTE_PUBLIC_API=http://localhost:8091 \
  -e RUSTROUTE_BASE=positron quay.io/frozenbug/rustroute-viewer
```

## Follow the walk

Open [the Monaco walk](http://localhost:8090/?graph=monaco&mode=walk&a=7.4212,43.7379&b=7.4281,43.7412). The pins mark the two coordinates you sent to the server. Compare the distance and duration in the panel with the values you converted in the first tutorial.

Drag the destination to a nearby street. Watch the line and directions update together. Switch to cycling, then driving, keeping the pins in place. Look for a one-way street or footpath that changes the approach.

## Keep a route

Copy the address and open it in a new tab. The URL stores the points and mode, so someone with access to the same server can repeat the request.

To see individual lanes, [configure street tiles](/maps). If the route starts on a parallel road, read [how points snap to the map](/routing#where-a-route-starts).
