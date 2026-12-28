---
title: Choose a car park and walk
description: Compare parking options by the cost of the whole journey.
---

## Set the trade-offs

For a [park-and-walk trip](/concepts#trips), supply the entrances, fees and availability of candidate car parks. Express `value_of_time_per_hour` in the same currency as `fee`. At 30 per hour, a fee of 6 adds 12 minutes to the ranking cost while `park_s` adds actual parking time.

This Bucharest request requires a [Romania graph](/serve) and limits the walk to 1,500 metres.

```sh
curl -sS http://localhost:8091/trip -d '{
  "schema": 1,
  "from": [26.086, 44.45],
  "to": [26.0998, 44.4318],
  "modes": ["car", "walk"],
  "value_of_time_per_hour": 30,
  "max_second_leg_m": 1500,
  "steps": true,
  "transfers": [
    {"id": "universitate", "location": [26.1012, 44.4355], "park_s": 240, "fee": 8},
    {"id": "unirii", "location": [26.103, 44.4268], "park_s": 180, "fee": 6}
  ]
}'
```

## Use the chosen transfer

Display the two legs separately, retaining `vehicle.left_at` and `transfer.location` for the return journey.

| `candidates[].status` | Interpretation |
| --- | --- |
| `ok` | Compare `total.weight` across feasible transfers. |
| `unavailable` | The request marked this location as unavailable. |
| `too_far` | No walking path meets `max_second_leg_m`. |
| `no_snap`, `unreachable` | Check that both modes can access the entrance. |

If every candidate fails, the server returns [`422 no_path`](/http#status-codes). Check availability and the walking limit before changing the search radius.
