---
title: Use custom profiles
description: Adjust road preferences, speeds and access rules for a request without rebuilding the graph.
---

## Prefer quieter roads by bike

On primary and secondary roads, `weight_factor: 1.8` raises the travel contribution to weight by 80% without changing the estimated time on those segments. A different path can still change the total duration.

Save the [Monaco](/quick-start) request as `bike.json`, with `base` matching the request mode and `push` enabling dismounts where legal.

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

## Check the effect

```sh
curl -sS http://localhost:8091/route --data-binary @bike.json
```

For a baseline with identical access to walking paths, repeat the request with `"rules": []` and leave `push` unchanged.

| Observation | Interpretation |
| --- | --- |
| Same geometry, higher weight | The rule matched, but no alternative had a lower total weight. |
| Different geometry | Compare `duration_ms` and `distance_mm` to quantify the detour or time saving. |
| No rule ID in `trace[].explanation.rules` | Check `explanation.facts.highway` on the baseline path. The preferred path may already avoid the matched roads. |

Use [`forbid`](/policies#cost-and-access) for a hard exclusion only when a failed route is acceptable.
