---
title: Choose a car park and walk
description: Compare parking options by the cost of the whole journey.
---

Supply the car parks you want to compare. Rustroute plans the drive and the walk for each available option. Your application supplies prices and availability.

[How trips work](/concepts#trips)

## Set the trade-offs

Choose a value of time in the same currency as the parking fees. At 30 per hour, a fee of 5 counts like ten extra minutes when ranking candidates. Only actual parking time adds to the trip duration.

The following example uses Bucharest. Use a Romania graph or replace all four coordinates with points on your map.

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

Read `vehicle.left_at` to identify the car park. Show each leg's directions separately and save the parking location for the return journey.

If a candidate is missing from consideration, check its status. A full car park can be marked `"available": false`. A status of `too_far` means no walking route fits the distance limit. For `no_snap` or `unreachable`, check whether both modes can reach the entrance.

See the [trip request schema](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/trip-request-v1.json) for additional options.
