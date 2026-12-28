---
title: Routes, trips and matrices
description: Choose an operation based on waypoint order, mode changes and the result your application needs.
---

All three operations use the same road network and access rules. They differ in what the caller specifies and what the router optimises.

| Operation | Input | Result |
| --- | --- | --- |
| [`POST /route`](#routes) | Ordered coordinates and one mode | A continuous path through every coordinate |
| [`POST /trip`](#trips) | Origin, destination, two modes and candidate transfer points | The selected transfer, both legs and costs for each candidate |
| [`POST /matrix`](#matrices) | Stops and optional source and destination indices | Pairwise costs and reachability |

## Routes

A route connects 2 to 25 locations in the supplied order. Each intermediate location is a **via point**. With `steps` enabled, the response groups directions into one **leg** per consecutive pair of locations.

For a route through A, B and C, the search accounts for how the vehicle arrives at B when evaluating departures towards C. A turn restriction at B can make a more expensive approach from A optimal for the entire route. Two independent requests for A–B and B–C would lose that turn history.

The response includes a GeoJSON LineString, distance, duration and weight. Optional [directions and lane geometry](/directions) describe the selected path without changing its cost.

[Example request](/quick-start#4-ask-for-a-walk) · [Route fields](/reference)

## Trips

A trip selects a single **transfer point** between two travel modes. For each available candidate, the router combines the first leg's weight, the transfer cost and the second leg's weight. It chooses the lowest total among feasible candidates.

For a park-and-walk request, parking time contributes to both weight and duration. A fee contributes only to weight, converted using `value_of_time_per_hour`. A walking limit such as `max_second_leg_m` constrains the length of the actual walking route.

The caller supplies locations, fees and availability. The response includes candidate statuses, so an application can distinguish an unavailable car park from one with no legal walking route.

[Park-and-walk example](/trips) · [HTTP endpoints](/http#endpoints)

## Matrices

A matrix evaluates independent journeys from each source to each destination. With M sources and N destinations, each output table has M rows and N columns. Cell `[i][j]` refers to `sources[i]` and `destinations[j]`. Directional restrictions can make the costs asymmetric.

For each reachable pair, `weight`, `duration_ms` and `distance_mm` describe the same selected path. Check `status` before using a cost. A missing value can indicate a failed snap or an unreachable destination.

The `reset_at_service` stop behaviour starts each leg with a fresh turn history. This suits a delivery optimiser that chooses a visit order from pairwise costs. To obtain geometry, request routes for the selected legs. Use one continuous route when intermediate points must preserve turn restrictions.

[Matrix example](/optimizer) · [HTTP endpoints](/http#endpoints)
