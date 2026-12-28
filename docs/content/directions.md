---
title: Directions and lane fields
---

The [route request](/reference) accepts `steps` and `lanes` independently. Use `steps` for instructions and junction hints, `lanes` for the offset line, or both for a navigation display.

## Steps

Every leg includes `depart` and `arrive` steps, even when consecutive identical locations produce a zero-length leg.

| Step field | Meaning |
| --- | --- |
| `instruction` | Display text using the road type when the name is missing |
| `name`, `ref` | Road name and route reference at the manoeuvre |
| `maneuver.type`, `maneuver.modifier` | Action and optional direction, such as `turn` and `slight right` |
| `maneuver.location` | Longitude and latitude of the manoeuvre |
| `maneuver.bearing_before`, `maneuver.bearing_after` | Approach and departure headings in degrees clockwise from north |
| `distance_mm`, `duration_ms` | Distance and travel time covered by the step |
| `geometry_range` | Inclusive indices into the full route's `geometry.coordinates` across all legs |

Adjacent steps share a boundary coordinate, with the final `arrive` step covering a single point.

### Manoeuvre types

| Type | Interpretation |
| --- | --- |
| `turn`, `continue`, `new name` | Car directions group routine bends and straight crossings into the current step. Walking and cycling retain name changes as orientation cues. |
| `fork` | A choice between similar branches can require a keep-left or keep-right instruction even on the same street. |
| `roundabout` | `maneuver.exit` counts exits open to the mode. The step names the exit road. |
| `ferry`, `disembark` | Boarding time includes the wait. Neither action has a directional modifier. |
| `dismount`, `remount` | Transitions between riding and pushing a bicycle |

## Intersections

A step's `intersections` include junctions without a separate instruction. Each `geometry_index` locates the junction on the route, while `in` and `out` index its outward `bearings` in degrees clockwise from north. For each bearing, `entry[i]` indicates whether the incoming approach permits that exit.

## Lanes

Where the approach has mapped turn arrows, `intersections[].lanes` lists lanes from left to right in travel order.

| Field | Meaning |
| --- | --- |
| `indications` | Mapped arrows on this lane |
| `valid` | Matches the best available arrow category for the routed movement |
| `recommended` | Valid lane preferred for the next manoeuvre. A turn within 250 m favours the valid lane nearest its side. |

For a slight right, matching prefers `slight_right` over `right`, with `through` or `none` as fallbacks. If no lane matches, the intersection reports `lane_conflict: true` and all lanes remain invalid.

## Lane geometry

At street scale, draw the GeoJSON line in `lanes.geometry` and read its [lane choices](/lanes) from `lanes.traversals`, one per `trace` entry.

| Field | Meaning |
| --- | --- |
| `strip` | Zero-based index across the street, left to right in OSM way order |
| `lane`, `lanes` | Zero-based index and count of usable strips in travel order, left to right |
| `offset_m` | Offset from the OSM line in metres, positive to the right of travel |
| `tagged` | Whether the lane count comes from OSM tags |

## Speed limits

Car routes and car legs of [trips](/trips) include `speed_limits` independently of `steps`. Each range indexes the original route geometry, so applying it to `lanes.geometry` can place signs incorrectly.

```json
{"speed_limits": [{"geometry_range": [0, 41], "kph": 50}, {"geometry_range": [41, 58], "kph": 30}]}
```

The posted limit reflects travel direction and applicable [conditions](/policies#trip-context), with mph and recognised zone codes converted to km/h. Suppress the sign outside the supplied ranges because gaps indicate an unknown or unspecified limit.
