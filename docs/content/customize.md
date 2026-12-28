---
title: Use custom profiles
description: Adjust road preferences, speeds and access rules for a request without rebuilding the graph.
---

Use a [running server](/serve) and two points inside its graph. The coordinates here are in Monaco.

## Prefer quieter roads by bike

Save this as `bike.json`. Set the profile's `base` to the request mode. The rule matches major roads by their OpenStreetMap `highway` tag.

```json
{
  "schema": 1,
  "mode": "bike",
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "connected": true,
  "explain": true,
  "profile": {
    "schema": 1,
    "base": "bike",
    "push": {"speed_kph": 4, "dismount_ms": 15000},
    "rules": [{
      "id": "prefer-quieter-roads",
      "when": {"field": "highway", "in": ["primary", "secondary"]},
      "weight_factor": 1.8
    }]
  }
}
```

Including `push` lets the rider dismount where walking a bike is allowed. Omit it to keep a custom profile on the cycling network apart from pedestrian crossings.

## Check the effect

```sh
curl -sS http://localhost:8091/route --data-binary @bike.json
```

Look for the rule ID in `trace[].explanation`. The rule multiplies the usual travel weight on matching roads by 1.8. The estimated travel time stays the same for those roads.

Repeat with `"rules": []` and compare the geometry and duration. If the route stays the same, check whether the alternatives require a large detour or have access restrictions. Use `forbid` only if you would accept no route at all.

See [profile fields and actions](/policies) for surface rules, speed caps, turn delays and zones.
