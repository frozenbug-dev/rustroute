---
title: Directions and lane fields
---

Set `"steps": true` for turn-by-turn instructions and intersection hints. Set `"lanes": true` for a line drawn inside the chosen lane. Either option can be used on its own.

## Steps

- A route through via points (`--via`, or more than two `locations`) has one leg per pair of consecutive points. Each leg starts with `depart` and ends with `arrive`. The search chooses the best legal approach to each via point for the trip as a whole. A via point can mark a legal turn back, and it preserves the incoming turn restrictions and access rules. Repeating a point gives a zero-length leg.
- `geometry_range` gives inclusive indices into the route `geometry` (the whole route, also for later legs). Consecutive steps share their boundary point. The final `arrive` step has a zero-length range.
- Maneuver types: `depart`, `turn`, `continue`, `new name`, `fork`, `roundabout` (with `exit`), `ferry`, `disembark` and `arrive`. Modifiers are `straight`, `slight left|right`, `left|right`, `sharp left|right` and `uturn`. They come from the signed angle between the bearing in and the bearing out.
- Car directions group straight crossings and ordinary bends into the current step, even when the street name or route number changes. The step names the road at the maneuver. Later junctions and their lane hints stay in `intersections`.
- At a fork, car directions compare the legal branches with the direction of approach. If the route goes straight and a similar road branches off at 10°, for example, you can still get a “Keep left” or “Keep right” on the same street. Passing a ramp or service road on the main road usually needs no instruction. Taking the ramp and joining a motorway or trunk road still get directions.
- Walking and cycling directions keep street name changes as orientation cues.
- Roundabout exits count only the exits this mode may legally take, and the step is named after the exit road. A roundabout is a road tagged `junction=roundabout` or `junction=circular`, or `roundabout=yes`, an old spelling still found on a few roads. A ring with none of these tags is announced as ordinary turns.
- Going on board a ferry is a `ferry` step ("Take the ferry Dover - Calais"), whose duration includes the wait, and going ashore is a `disembark` step. Neither has a modifier. Where lines meet at sea there is no step. In the trace, traversals on board carry `"ferry": true`.
- Unnamed roads are described by kind: "the service road", "the footway", "the ramp".

## Intersections

Each step lists the junctions it passes. `bearings` are the outward bearings of every road at the junction. `entry` says whether this mode may legally leave along each one from the incoming arc. `in` and `out` index into `bearings`. Legality comes from replaying the route's search states through `Policy::transition`, so turn restrictions, access and oneway rules match the router exactly.

## Lanes

`lanes` appear at decision junctions and maneuvers whose approach has `turn:lanes`, `turn:lanes:forward` or `turn:lanes:backward`. They are listed left to right as tagged.

- `valid`: the lane's arrows include the routed movement. Matching uses tiers. A slight right first looks for `slight_right`, then `right`, then `through`/`none`, and stops at the first tier that matches any lane.
- `recommended`: a subset of the valid lanes. When the next maneuver is within 250 m, only the valid lane closest to that side is recommended, so the driver is already in position.
- `lane_conflict: true`: no lane's arrows allow the routed movement.

Turn restrictions determine legality. If the arrows conflict with the route, no lane is marked valid.

## Lane geometry

`lanes.geometry` is the offset GeoJSON line. The array `lanes.traversals` contains one entry per item in `trace`.

- `strip`: index in the way's cross-section, left to right **along the way**, the same numbering rustile uses for its strips.
- `lane` / `lanes`: index among the strips this mode can use, left to right **along travel**.
- `offset_m`: distance from the OSM line to the strip centre, positive to the right of travel.
- `tagged`: whether the lane count came from lane tags rather than defaults.

See [how lane guidance works](/lanes) for the distinction between the route and the drawn line.

## Speed limits

Every car route carries `speed_limits`, with or without `steps`, and so does a car leg of a [trip](/trips). Bike and walking routes have no such field.

```json
{"speed_limits": [{"geometry_range": [0, 41], "kph": 50}, {"geometry_range": [41, 58], "kph": 30}]}
```

- `kph` is the posted limit for a car in the direction of travel, from `maxspeed:forward|backward`, `maxspeed` or `maxspeed:type`. Zone codes such as `RO:urban` become numbers and mph become km/h. It is not the speed the route expects to drive, which is lower ([policies](/policies)).
- `geometry_range` gives inclusive indices into the route `geometry` (the whole route, also with via points), not into the line drawn in the lanes. Neighbouring stretches with the same limit are one entry.
- A stretch without a known limit is left out, so show no sign there. That covers roads without a tag, `maxspeed=signals` and roads without a general limit such as `DE:motorway`.
- Conditional limits apply when the request's `context` (`instant` with `timezone`, `wet`) or `depart_at` settles the condition. Otherwise the general limit is returned.
