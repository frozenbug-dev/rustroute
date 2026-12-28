---
title: Plan for a departure time
description: Estimate arrival using a weekly speed pattern and optional live observations.
---

## Define a rush hour

Save this [weekly speed pattern](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/typical-v1.json) as `typical.json` to model secondary roads at 65% of their usual speed during Monaco’s weekday morning peak.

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
  "highways": {"secondary": "morning"}
}
```

## Compare two departures

Start a [native server](/cli#native-binary) with the Monaco graph and speed file on port 8091, stopping any previous server on that port.

```sh
rustroute serve data/out/monaco.rr --listen 127.0.0.1:8091 --typical typical.json
```

Compare this Monday morning request with `"depart_at": "2027-04-12T12:00:00+02:00"`, keeping the coordinates and mode fixed.

```sh
curl -sS http://localhost:8091/route -d '{
  "schema": 1,
  "mode": "car",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "depart_at": "2027-04-12T08:00:00+02:00"
}'
```

## Interpret the estimate

For a route using secondary roads, expect a higher `duration_ms` at 08:00 and a corresponding shift in `arrive_at`. If durations match, inspect `prediction.typical_classes` for graph-wide matches and use `"explain": true` to check whether the route crosses a matching road during the band.

For [live traffic](/live), publish a revision before querying a server configured with `--live`. The [forecast horizon](/conditions#departure-time-routing) defaults to 60 minutes and applies independently of the weekly patterns.
