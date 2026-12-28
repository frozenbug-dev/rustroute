---
title: Compare travel times between stops
description: Build a travel-time matrix for a dispatch or delivery planner.
---

Use a matrix when the visit order is still open. If the order is fixed and the vehicle passes through each point without stopping, send one [route request](/reference) with all the points.

[How matrices work](/concepts#matrices)

## Select the stops

Give each stop a stable ID. Here the depot is the only source. The two delivery addresses are destinations. Replace the Monaco coordinates with points on your graph.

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

Omit both index lists for a square matrix. Keep the two directions separate because a one-way street can make the return journey longer. Split requests above four million cells into batches of source rows.

## Read the result

Check `status[0][1]` for the trip from the depot to the port. The column index refers to the second entry in `destinations`.

| Status | What to do |
| --- | --- |
| `ok` | Read `duration_ms[0][1]` for travel time and `distance_mm[0][1]` for distance along that same path. |
| `no_snap` | Check the coordinates, mode and search radius. |
| `unreachable` | Exclude this direction from the solver. Both stops matched roads, but there is no legal connection. |

Never replace a missing cost with zero. Once the solver selects a visit order, request each leg separately to draw it. This matches the fresh start at every service stop.

For a solver that needs the road network itself, see [graph exports](/exports).
