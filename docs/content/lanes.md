---
title: How lane guidance works
description: Why the recommended lane and the line drawn on the map answer different questions.
---

Approach a junction with two lanes that both allow a right turn. Either lane works for the turn. If the route needs a left turn shortly afterwards, the inner lane may leave more room to prepare.

## Arrows describe the next movement

The [directions](/directions) distinguish **valid** lanes, whose painted arrows match the next movement, from **recommended** lanes, which also suit what comes afterwards.

![Lane guidance approaching a fork](../screenshots/m5-fork-lanes.png)

A mapped turn restriction determines whether the turn is legal. Arrows can be incomplete or out of date. When none of them matches a legal turn, guidance reports `lane_conflict` and keeps the route.

## The line follows the whole journey

A street has a cross-section of driving lanes, parking, cycle tracks and sidewalks. The router picks a suitable strip for each part of the route, considering upcoming turns and how adjacent lanes connect. This lets a car keep its lane through a bend even if another lane opens beside it.

On a roundabout, the route can follow mapped connections between lanes. Without them, the router estimates continuity from the shape of the roads. A pedestrian follows the outside of the roundabout and uses a sidewalk when one is available.

## Drawing at different zoom levels

The ordinary `geometry` follows the road network. At street scale the [viewer](/maps) switches to `lanes.geometry`, which follows the chosen strip and curves between strips. A line shifted to one side of the road can therefore represent exactly the same route, distance and travel time.

Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).
