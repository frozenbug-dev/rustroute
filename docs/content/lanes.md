---
title: How lane guidance works
description: Junction-level lane recommendations and lane-level route geometry.
---

Rustroute computes lane guidance after the road search. The `steps` option adds lane hints at decision points. The `lanes` option selects a strip for each traversal and returns a separate GeoJSON line. Both use the same sequence of roads.

## Lane validity and recommendations

The [directions](/directions) mark a lane as **valid** when its mapped `turn:lanes` arrows match the next manoeuvre. A **recommended** lane also accounts for subsequent manoeuvres. For example, if two lanes permit a right turn followed by an immediate left, the inner lane may be preferable.

![Lane guidance approaching a fork](../screenshots/m5-fork-lanes.png)

A mapped turn restriction determines whether the turn is legal. Arrows can be incomplete or out of date. When none of them matches a legal turn, guidance reports `lane_conflict` and keeps the route.

## Lane continuity

A **strip** represents one element of a street cross-section, such as a driving lane, cycle track or sidewalk. The router selects a sequence of strips across the route, balancing lane changes, turn alignment and connections at junctions. This lets a car keep its lane through a bend even if another lane opens beside it.

On a roundabout, the route can follow mapped connections between lanes. Without them, the router estimates continuity from the shape of the roads. A pedestrian follows the outside of the roundabout and uses a sidewalk when one is available.

## Drawing at different zoom levels

The ordinary `geometry` follows the road network. At street scale the [viewer](/maps) switches to `lanes.geometry`, which follows the chosen strip and curves between strips. A line shifted to one side of the road can therefore represent exactly the same route, distance and travel time.

Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).
