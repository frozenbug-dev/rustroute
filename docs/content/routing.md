---
title: How a route is chosen
description: Why two nearby points can lead to different roads, detours or no route at all.
---

Imagine a café beside a divided road. The nearest line on the map might be the far carriageway, the sidewalk might have its own line, and a driver may need to pass the café before turning back. Three decisions shape the result.

## Where a route starts

The router first projects each coordinate onto a road the chosen mode can use. This is called **snapping**. A pedestrian generally stays on the near side of a street. A car needs a road open to motor traffic. The same pin can therefore give different starting points.

The `snaps` in the [response](/reference) show the actual locations and distances. Check them first if a route starts on a parallel street. The walk from the pin to the road is outside the reported distance and time.

## Which movements are legal

A connection on the map is only a possibility. A one-way street, barrier or turn restriction can rule out a movement. A destination-only road may reach the café but cannot provide a shortcut through the block.

With `connected` enabled, rustroute looks for a network shared by all your points. That check ignores direction, turns and barriers. Two points can share a network and still have no legal route in the requested direction.

## Why a longer route can win

Rustroute compares legal routes by **weight**. Travel time contributes to weight, and a preference can add more. A bike route can take a quieter cycle path even when a busy road would save time. The reported duration remains the estimate of time spent travelling.

For equal weight, the faster route wins, then the shorter one. A [departure-time request](/prediction) changes the goal to earliest arrival. To investigate a choice, [ask for an explanation](/customize) and compare the rules applied along each road.

## What the map can miss

A bridge crossing another road only forms a junction if the mapped ways share a node. Missing connections, an extract boundary or an unresolved restriction can change the answer. Regional traffic rules and ferry timetables are outside the model.

Review diagnostics when you [build a graph](/serve). Only resolved restrictions are enforced. Once the route is chosen, [lane guidance](/lanes) can describe it but cannot change the roads it follows.
