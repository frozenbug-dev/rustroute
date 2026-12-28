---
title: Profiles and trip context
---

The profile's `base` must match the request mode. A rule contains an ID, a condition and one or more actions. See [Use custom profiles](/customize) for a complete cycling request.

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

## Matching rules

A profile has up to 64 ordered rules. IDs are unique, nonblank and at most 64 UTF-8 bytes. Omitted IDs become `rule-1`, `rule-2` and so on. Each `when` uses exactly one of `eq`, `in` (1–64 values) or `missing: true`. Matching is exact and case sensitive. Text values are limited to 128 UTF-8 bytes.

| Field | Values |
|---|---|
| `highway`, `surface`, `smoothness`, `tracktype`, `toll`, `lit`, `junction` | OSM tag strings. Only these fields support `missing`. |
| `route` | `ferry` on a ferry line. Missing on every road, so `missing: true` matches those. |
| `way` | Integer OSM way ID, covering all its segments and directions |
| `facility` | `cycleway` for a dedicated way, then `track` or `lane` for recognized cycleway tags on either side. The fallback is `mixed_traffic`. This is a coarse way classification without lane or side selection. |
| `turn` | `straight`, `left`, `right` or `uturn` at entry to the outgoing arc. The angle comes from adjacent shape pieces. Under 30° counts as straight and 150° or more counts as a U-turn. The first traversal has no turn. |
| `zone` | A named simple polygon. A rule applies to the whole graph segment if any part of its shape intersects or touches the polygon, even on a partial traversal. |

Use up to 16 zones, each with 3–256 WGS84 positions. The last point connects to the first automatically. Holes, self-intersections and edges crossing the antimeridian are unsupported. Each zone must be used. Supplying an undefined name fails validation.

## Cost and access

| Action | Effect |
|---|---|
| `forbid: true` | Remove the movement. This action must stand alone. |
| `speed_factor` | Multiply estimated speed by a factor from 0.001 to 1. |
| `speed_cap_kph` | Cap the resulting speed at 1–255 whole km/h. The lowest matching cap wins. |
| `weight_factor` | Multiply the travel contribution to weight by a factor from 0.001 to 100. |
| `delay_ms` | Add a physical wait to duration and weight. |
| `penalty_ms` | Add a preference penalty to weight only. |

All matching rules contribute. A prohibition wins, and no rule can grant access. Snapping and component selection filter out ineligible roads. The search also checks arrival history, barriers and legal turns. A trip can begin or end inside a destination-only network. It may use contiguous restricted segments before its first public segment and after its last public segment. Delivery access requires `purpose: "delivery"`. Private access remains closed unless a more specific OSM mode tag grants it.

Cars can turn back at junctions and dead ends. A reversal adds 20,000 to weight without changing duration. At a point where the road simply continues, a refused reversal appears as `u_turn` in the explanation.

Factors multiply in rule order using six decimal places, rounded half up. Validation assumes any subset might match. The minimum combined speed and weight factors are 0.001, and the maximum combined weight factor is 1,000. Delays and penalties are nonnegative 32-bit integer milliseconds, summed once per matching directed segment traversal, including partial traversals. A way can be split at several junctions. Passing a via point inside a segment does not repeat the entry costs.

## Trip context

A standalone `trip-context.json` can contain any of the following options. Supply the instant and time zone together.

```json
{
  "purpose": "general",
  "instant": "2026-06-08T06:30:00Z",
  "timezone": "Europe/Monaco",
  "wet": false,
  "strict": false
}
```

- `purpose` defaults to `general`. The other supported value is `delivery`.
- `instant` is an RFC 3339 timestamp with offset. The bundled IANA database converts it to civil time in `timezone`. An explicit OSM `timezone` tag on a relevant object takes precedence. The router does not infer time-zone boundaries.
- `wet` is an optional observation. Missing weather and clock inputs mean unknown. All conditions use one fixed snapshot, including on long routes.
- Supported conditions include `wet`, weekdays and ranges such as `Mo-Fr,Su`, a single time interval such as `22:00-06:00`, or both weekday and time. Time ranges include the start and exclude the end. An overnight interval belongs to the weekday it starts on. In semicolon-separated clauses the last matching value wins.
- Supported keys cover common access tags on ways and gates, one-way direction, car speed limits and switching a single turn restriction on or off with `none`. For example, `access:conditional=no @ (wet)` and `restriction:conditional=no_left_turn @ (Mo-Fr 07:00-09:00)`. Full opening-hours syntax, public holidays and changes between different turn kinds are outside this subset.
- Unknown conditions on supported access and direction keys close the affected movements. A speed limit never closes a road: when its condition is unknown, as `maxspeed:conditional=80 @ wet` is without `wet` in the context, the unconditional `maxspeed` applies. Only `maxspeed` and its `:forward` and `:backward` forms bind cars; `maxspeed:hgv` and other variants are ignored. An uncertain turn rule stays active if its sequence was resolved. Check `coverage` for counts and example OSM IDs. Road counts use shared classes, and turn counts use resolved sequences. Graph diagnostics separately count incomplete imports, including unsupported relations that cannot be enforced.
- `strict: true` rejects the entire query for missing references, incomplete or unsupported turn relations or unresolved conditions for the selected mode anywhere in the graph. The separate `build --strict` check rejects any nonzero import diagnostic, including the presence of conditional tags.

## Ferries

Ferry ways use `route=ferry`. Access depends on the mode and the mapped permissions. Crossing time comes from the mapped duration or an estimate based on length. Boarding adds a wait equal to the crossing time, bounded between 5 and 30 minutes. Confirm sailing times separately.

To exclude ferries, use the following profile.

```json
{"schema": 1, "base": "car", "rules": [{"id": "no-ferries", "when": {"field": "route", "eq": "ferry"}, "forbid": true}]}
```
