---
title: How a route is chosen
description: How snapping, access restrictions and path costs determine the selected route.
---

Rustroute projects the requested coordinates onto the road network, then searches for a legal path between the resulting positions. The search tracks the incoming road and active turn restrictions because the legal exits at a junction depend on the approach.

## Where a route starts

**Snapping** projects each coordinate onto an eligible road within `radius_m` (100 metres by default). For walking and cycling, the router also considers which side of the road the point lies on. A separately mapped sidewalk can therefore be a better match than a closer road centreline.

The `snaps` in the [response](/reference) report the matched positions and their distances from the input coordinates. Route totals exclude these offsets.

## Which movements are legal

A road can be accessible in one direction only, reachable through a restricted turn or blocked by a barrier. Destination-only roads can serve an endpoint while remaining unavailable to through traffic.

With `connected` enabled, rustroute looks for a network shared by all your points. That check ignores direction, turns and barriers. Two points can share a network and still have no legal route in the requested direction.

## Why a longer route can win

Rustroute compares legal routes by **weight**. Travel time contributes to weight, and a preference can add more. A bike route can take a quieter cycle path even when a busy road would save time. The reported duration remains the estimate of time spent travelling.

For equal weight, the faster route wins, then the shorter one. A [departure-time request](/prediction) changes the goal to earliest arrival. To investigate a choice, [ask for an explanation](/customize) and compare the rules applied along each road.

## What the map can miss

A bridge crossing another road only forms a junction if the mapped ways share a node. Missing connections, an extract boundary or an unresolved restriction can change the answer. Regional traffic rules and ferry timetables are outside the model.

Review diagnostics when you [build a graph](/serve). Only resolved restrictions are enforced. Once the route is chosen, [lane guidance](/lanes) can describe it but cannot change the roads it follows.
