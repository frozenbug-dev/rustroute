---
title: Profiles and trip context
---

A [custom profile](/customize) specifies a `base` matching the request mode and a list of rules, each pairing one `when` condition with one or more actions.

## Example profile

```json
{
  "schema": 1,
  "base": "bike",
  "zones": {
    "slow": [[7.423, 43.738], [7.425, 43.738], [7.425, 43.740], [7.423, 43.740]]
  },
  "rules": [
    {"id": "slow-zone", "when": {"field": "zone", "eq": "slow"}, "speed_cap_kph": 12},
    {"id": "gravel", "when": {"field": "surface", "eq": "gravel"}, "weight_factor": 1.4},
    {"id": "avoid-uturn", "when": {"field": "turn", "eq": "uturn"}, "penalty_ms": 15000},
    {"id": "steps", "when": {"field": "highway", "eq": "steps"}, "forbid": true}
  ]
}
```

Bike profiles can include `push` to allow dismounting where walking a bike is legal. The built-in bike profile enables pushing at 4 km/h with a 15-second dismount delay. Custom profiles must opt in with `"push": {}` or set `speed_kph` (1–10) and `dismount_ms` inside `push`.

## Matching rules

A profile accepts up to 64 ordered rules with unique, nonblank IDs of at most 64 UTF-8 bytes. Omitted IDs default to `rule-1`, `rule-2` and so on.

Each condition takes exactly one operator, either `eq`, `in` (1–64 values) or `missing: true`. Text matches are case-sensitive and limited to 128 UTF-8 bytes.

| Field | Match |
| --- | --- |
| `highway`, `route`, `surface`, `smoothness`, `tracktype`, `toll`, `lit`, `junction` | OSM tag value or `missing: true`. For example, `{"field":"route","missing":true}` matches roads without a retained `route` tag. |
| `way` | Integer OSM way ID, covering all segments in both directions |
| `facility` | Way-level classification in priority order of `cycleway`, `track`, `lane`, `mixed_traffic` |
| `turn` | `straight` below 30°, `uturn` from 150°, otherwise `left` or `right`. The first traversal has no incoming turn. |
| `zone` | Named polygon touching or intersecting the segment, including when only part of the segment is traversed |

Only the tag fields accept `missing`. Define up to 16 simple polygons with 3–256 WGS84 positions each. Rings close automatically. Validation rejects holes, self-intersections, antimeridian crossings and unused or undefined zones.

## Cost and access

All matching rules contribute unless a prohibition excludes the movement. A profile cannot override an access restriction.

| Action | Snapshot | With `depart_at` |
| --- | --- | --- |
| `forbid: true` | Exclude movement. Must stand alone. | Same |
| `speed_factor` | Multiply estimated speed by 0.001–1 | Same |
| `speed_cap_kph` | Cap speed at 1–255 km/h, lowest cap wins | Same |
| `delay_ms` | Add time to duration and weight | Adds elapsed time |
| `penalty_ms` | Add to weight only | Ignored |
| `weight_factor` | Multiply travel weight by 0.001–100 | Ignored |

Factors multiply in rule order with six decimal places, rounded half up. Every possible combination must keep speed and weight factors at or above 0.001 and weight factors at or below 1,000.

Delays and penalties are unsigned 32-bit milliseconds per matching directed segment, including partial traversals. Passing a via point within a segment preserves the original entry charge.

### Access exceptions

- Destination-only roads can serve either endpoint. Delivery access requires `purpose: "delivery"`, while private access requires a more specific permission for the mode.
- Car U-turns at junctions and dead ends incur a weight penalty of 20,000. Where a road simply continues, a refused reversal appears as `u_turn` in the explanation.

## Trip context

```json
{
  "purpose": "general",
  "instant": "2026-06-08T06:30:00Z",
  "timezone": "Europe/Monaco",
  "wet": false,
  "strict": false
}
```

| Field | Interpretation |
| --- | --- |
| `purpose` | `general` by default, or `delivery` |
| `instant` | RFC 3339 timestamp with offset. Omit it or match `depart_at` when requesting earliest arrival. |
| `timezone` | IANA zone required with `instant`. For `depart_at`, a typical speed file can supply the zone. A mapped OSM time zone takes precedence locally. |
| `wet` | Omission leaves weather unknown. |
| `strict` | Rejects missing references, incomplete or unsupported turn relations and unresolved conditions for the mode anywhere in the graph. |

### Conditional tags

Conditions support wet weather, weekday ranges and a single time interval. The start is inclusive and the end exclusive, with overnight intervals assigned to the starting weekday. The last matching clause wins. Public holidays and full opening-hours syntax are unsupported.

| Unresolved condition | Behaviour |
| --- | --- |
| Access or direction | Close the affected movement. |
| Turn restriction | Keep the restriction active if the graph resolved its sequence. |
| Car speed limit | Use the unconditional limit. |

Inspect `coverage` for unresolved conditions and `diagnostics` for import problems. The separate `build --strict` check rejects any nonzero import diagnostic, including the presence of conditional tags.

## Ferries

Ferries follow mapped access permissions on ways tagged `route=ferry`, with crossing times taken from the mapped duration or estimated from length. Rustroute ignores timetables and adds a boarding wait equal to the crossing time, bounded to 5–30 minutes.

### Exclude ferries from car routes

```json
{"schema": 1, "base": "car", "rules": [{"id": "no-ferries", "when": {"field": "route", "eq": "ferry"}, "forbid": true}]}
```
