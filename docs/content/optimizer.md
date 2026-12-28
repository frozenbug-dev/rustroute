---
title: Compare travel times between stops
description: Build a travel-time matrix for a dispatch or delivery planner.
---

Use a [matrix](/concepts#matrices) to price independent journeys between service stops. For a continuous path through ordered via points, send one [route request](/reference).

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

## Read the result

The depot-to-port journey occupies cell `[0][1]` because the port, stop 2, is the second entry in `destinations: [1, 2]`. The response echoes the selected stop IDs in row and column order.

| `status[0][1]` | Solver input |
| --- | --- |
| `ok` | Use `duration_ms[0][1]` for time or `distance_mm[0][1]` for distance along the same path. |
| `no_snap` | Check the coordinates, mode and radius for the unmatched stop. |
| `unreachable` | Exclude this direction. The reverse journey may still be legal. |

Exclude missing costs from the solver to avoid treating an impossible journey as a zero-cost connection.
