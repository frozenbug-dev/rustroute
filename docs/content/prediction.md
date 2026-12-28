---
title: Plan for a departure time
description: Estimate arrival using a weekly speed pattern and optional live observations.
---

## Define a rush hour

Save this as `typical.json`. Choose the time zone of your road network. In this example, weekday traffic runs at 65% of the usual speed on primary roads during the morning peak. Supply factors from your own observations.

```json
{
  "schema": 1,
  "timezone": "Europe/Monaco",
  "modes": ["car"],
  "profiles": {
    "morning": [
      {"days": ["mo", "tu", "we", "th", "fr"], "from": "07:00", "to": "09:30", "speed_factor": 0.65}
    ]
  },
  "highways": {"primary": "morning"}
}
```

## Compare two departures

Start the native server with `rustroute serve data/out/monaco.rr --listen 127.0.0.1:8091 --typical typical.json`. Stop any server already using that port first.

```sh
curl -sS http://localhost:8091/route -d '{
  "schema": 1,
  "mode": "car",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "depart_at": "2027-04-12T08:00:00+02:00"
}'
```

Repeat with noon as the departure time. Compare `duration_ms` and `arrive_at`. If the duration stays the same, check the matched patterns in `prediction` and whether the route uses primary roads during the band.

## Interpret the estimate

The router aims for the earliest arrival. Speed caps and real delays count. Preference penalties don't. Roads can slow down partway through the journey, while conditional OSM access is evaluated at departure.

If the server uses `--live`, [publish a revision](/live) before sending departure-time requests. The field `horizon_min` controls how far ahead to use it. The default is 60 minutes. A closure that starts during the forecast stays closed for the rest of the search. With a [matrix](/optimizer), every source starts at the same instant.

See the [typical speeds schema](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/typical-v1.json) for additional road classes and individual ways.
