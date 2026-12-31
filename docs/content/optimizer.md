---
title: Compare travel times between stops
description: Build a travel-time matrix for a dispatch or delivery planner.
---

Use a [matrix](/concepts#matrices) to compare onward journeys from service stops. For a continuous path through ordered via points, send one [route request](/reference).

## Select the stops

This 1 × 2 request on the [Monaco graph](/quick-start) selects one source and two destinations by zero-based index into `stops`.

```sh
curl -sS http://localhost:8091/matrix -d '{
  "schema": 1,
  "mode": "car",
  "stop_behavior": "reset_at_service",
  "stops": [
    {"id": "depot", "location": [7.4212, 43.7379]},
    {"id": "casino", "location": [7.4281, 43.7412]},
    {"id": "port", "location": [7.4236, 43.7351]}
  ],
  "sources": [0],
  "destinations": [1, 2]
}'
```

Omitting both index lists gives an all-pairs matrix. For requests above four million cells, split the source rows into batches.

## Continue in the direction of arrival

Keep `reset_at_service` when the stop order is unknown or a vehicle can leave freely. Choose `continue_on_arrival` when you know how the vehicle reached the source. Using the same three stops above, set these fields to compare leaving the casino for the depot or the port after driving in from the depot.

```json
{
  "stop_behavior": "continue_on_arrival",
  "sources": [1],
  "destinations": [0, 2]
}
```

The router finds a route from the previous distinct stop in `stops` to each source independently. It uses the actual approach and any active turn restrictions, then prefers to [continue forward](/routing#continuing-through-via-points). An unreachable destination can retry with other legal departures without changing any other cell. The first stop has no incoming direction. Consecutive stops snapped to the same position share their approach.

Keep `stops` in the same order when selecting or batching rows. Only the journey from the source to the destination contributes to each cell. With `depart_at`, each source departs at the requested time. For a continuous journey that carries elapsed time across stops, use [one ordered route](/reference).

If the previous stop cannot snap, the row reports `no_snap`. If it cannot reach the source, the row reports `unreachable`.

## Read the result

The depot-to-port journey occupies cell `[0][1]` because the port, stop 2, is the second entry in `destinations: [1, 2]`. The response echoes the selected stop IDs in row and column order.

| `status[0][1]` | Solver input |
| --- | --- |
| `ok` | Use `duration_ms[0][1]` for time or `distance_mm[0][1]` for distance along the same path. |
| `no_snap` | Check the coordinates, mode and radius for the unmatched stop. |
| `unreachable` | Exclude this direction. The reverse journey may still be legal. |

Exclude missing costs from the solver to avoid treating an impossible journey as a zero-cost connection.
