---
title: How a route is chosen
description: The difference between matching a coordinate, finding a legal path and ranking the alternatives.
---

## Where a route starts

**Snapping** projects each coordinate onto an eligible road within `radius_m` (100 metres by default). For pedestrians and cyclists, a path on the near side of a street can outrank a closer road across it.

The [response](/reference#route-fields) reports the actual offset of each snap in metres. Only travel between snapped positions contributes to the route's distance and duration.

## Rerouting while moving

When a mobile client has a reliable course over ground, send it as `heading_deg` in [`POST /route`](/reference). Use degrees clockwise from true north, from 0 inclusive to 360 exclusive. North is 0°, east is 90°, south is 180° and west is 270°. Omit the field when the direction of travel is unknown.

This example requests an eastbound start with a 1 km snap radius.

```json
{
  "schema": 1,
  "mode": "car",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "heading_deg": 90,
  "radius_m": 1000,
  "connected": true
}
```

Only the origin uses the heading. The router compares it with the closest legal direction along each nearby road at the projected position. Each 6° of mismatch adds 1 m to the snap score, up to 30 m for the opposite direction. A parallel carriageway 10 m away can therefore beat a wrong-way lane under the GPS fix. Alignment alone cannot justify jumping hundreds of metres.

The first traversal must leave within 90° of the heading. This also applies when starting partway along a curved road. The restriction ends after departure. Via points and the destination use ordinary snapping, and legal U-turns at the next junction keep their normal cost.

If there is no path with that heading, the router retries with ordinary origin snapping and departure. This lets it recover from a stale heading or a parallel road that leads nowhere. Access rules, turn restrictions, closures and the request deadline still apply.

## Continuing through via points

The router uses the direction of travel into each intermediate location automatically, even when you omit `heading_deg`. It considers the last part of the road before the via, so a curve just before arrival matters. Repeating a location gives a zero-length leg and keeps the previous direction.

Partway along a road, the router first tries continuing along that road. At a junction it tries exits within 90° of the incoming direction, including ordinary right and left turns. If the destination is behind you, a legal U-turn at the next junction carries its usual penalty. A dead end can require turning back at the via itself.

If these preferences leave no path, the router allows other legal departures at vias before relaxing any heading at the origin. The final destination has no departure to constrain. For costs to multiple destinations from one approach, use a [matrix with ordered stops](/optimizer#continue-in-the-direction-of-arrival).

## Which movements are legal

A shared network is necessary for a route, but `connected: true` checks connectivity without considering direction, turn restrictions or barriers. A successful snap at both ends can still yield `no_path`.

At each junction the [approach](/concepts#routes) determines which exits are legal. The search also tracks access to destination-only streets so they can serve an endpoint without providing a shortcut through the area.

## Why a longer route can win

Snapshot routing minimises **weight**, breaking ties by duration and finally distance. Built-in preferences can favour a cycle track over a faster road in mixed traffic even without a custom profile. The reported duration estimates travel time along the chosen path, excluding preference penalties.

Set [`explain: true`](/customize) to inspect the rules and costs per traversal. A [departure time](/conditions#departure-time-routing) changes the objective to earliest arrival.

## What the map can miss

A crossing requires a shared OpenStreetMap node to form a junction. Missing nodes or a narrow extract can disconnect roads, while unresolved turn restrictions can leave prohibited turns available.

Review the diagnostics from the [graph build](/serve) for incomplete coverage. The model omits regional traffic laws and ferry timetables.
