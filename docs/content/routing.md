---
title: How a route is chosen
description: The difference between matching a coordinate, finding a legal path and ranking the alternatives.
---

## Where a route starts

**Snapping** projects each coordinate onto an eligible road within `radius_m` (100 metres by default). For pedestrians and cyclists, a path on the near side of a street can outrank a closer road across it.

The [response](/reference#route-fields) reports the actual offset of each snap in metres. Only travel between snapped positions contributes to the route's distance and duration.

## Which movements are legal

A shared network is necessary for a route, but `connected: true` checks connectivity without considering direction, turn restrictions or barriers. A successful snap at both ends can still yield `no_path`.

At each junction the [approach](/concepts#routes) determines which exits are legal. The search also tracks access to destination-only streets so they can serve an endpoint without providing a shortcut through the area.

## Why a longer route can win

Snapshot routing minimises **weight**, breaking ties by duration and finally distance. Built-in preferences can favour a cycle track over a faster road in mixed traffic even without a custom profile. The reported duration estimates travel time along the chosen path, excluding preference penalties.

Set [`explain: true`](/customize) to inspect the rules and costs per traversal. A [departure time](/conditions#departure-time-routing) changes the objective to earliest arrival.

## What the map can miss

A crossing requires a shared OpenStreetMap node to form a junction. Missing nodes or a narrow extract can disconnect roads, while unresolved turn restrictions can leave prohibited turns available.

Review the diagnostics from the [graph build](/serve) for incomplete coverage. The model omits regional traffic laws and ferry timetables.
