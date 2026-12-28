---
title: How lane guidance works
description: Junction recommendations and lane-level geometry describe the same fixed road route.
---

## Lane validity and recommendations

With `steps` enabled, the router compares each approach lane's mapped arrows with the planned manoeuvre. Among valid lanes, the next turn can narrow the recommendation. Two lanes may permit a right turn, for instance, while only the inner one positions the driver for an immediate left.

![Lane guidance approaching a fork](../screenshots/m5-fork-lanes.png)

Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).

A legal turn can conflict with every mapped arrow. In that case the junction reports [`lane_conflict`](/directions#lanes) and the route retains the turn.

## Lane continuity

A **strip** represents one element of a street cross-section, such as a driving lane, cycle track or sidewalk. With `lanes` enabled, rustroute selects a sequence of strips across the entire route, balancing lane changes against upcoming turns and junction alignment.

On roundabouts, mapped lane connections guide the driving line where available, with road geometry providing a fallback. Pedestrian routes follow the outside of the ring and use sidewalks where available.

## Drawing at different zoom levels

The [viewer](/maps) switches from `geometry` to `lanes.geometry` at zoom 16. The offset line curves between strips and can contain extra points, so [step and speed-limit ranges](/directions#speed-limits) always index the original geometry.
