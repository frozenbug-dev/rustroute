# Directions

`reroute route --steps` (or `"steps": true` in a schema 1 request) adds `legs` to the route response. Guidance describes a route that is already fixed and never changes it.

```sh
target/release/reroute route data/out/romania.rr --from 26.0707,44.4700 --to 26.0707,44.4800 \
  --mode car --connected --steps
```

```json
"legs": [{
  "distance_mm": 2693818, "duration_ms": 331567,
  "steps": [..., {
    "maneuver": {"type": "roundabout", "modifier": "sharp left", "exit": 4,
                 "location": [26.0777248, 44.4672017], "bearing_before": 119, "bearing_after": 319},
    "instruction": "At the roundabout, take the 4th exit onto Piața Arcul de Triumf",
    "name": "Piața Arcul de Triumf", "ref": "DN1",
    "distance_mm": 1377917, "duration_ms": 138344,
    "geometry_range": [28, 75],
    "intersections": [{"location": [26.0777248, 44.4672017], "geometry_index": 28,
                       "bearings": [182, 299], "entry": [true, false], "in": 1, "out": 0}, ...]
  }, ...]
}]
```

## Steps

- A route through via points (`--via`, or more than two `locations`) has one leg per pair of consecutive points. Each leg starts with `depart` and ends with `arrive`. The search chooses the best legal approach to each via point for the trip as a whole. The route prefers to continue along the same road at an interior via and to leave within 90° of the incoming direction at a junction. It can turn back when necessary, preserving turn restrictions and access rules. Repeating a point gives a zero-length leg and keeps the direction of arrival.
- `geometry_range` gives inclusive indices into the route `geometry` (the whole route, also for later legs). Consecutive steps share their boundary point. The final `arrive` step has a zero-length range.
- Maneuver types: `depart`, `turn`, `continue`, `new name`, `fork`, `roundabout` (with `exit`), `ferry`, `disembark` and `arrive`. Modifiers are `straight`, `slight left|right`, `left|right`, `sharp left|right` and `uturn`. They come from the signed angle between the bearing in and the bearing out.
- Car directions group straight crossings and ordinary bends into the current step, even when the street name or route number changes. The step names the road at the maneuver. Later junctions and their lane hints stay in `intersections`.
- At a fork, car directions compare the legal branches with the direction of approach. If the route goes straight and a similar road branches off at 10°, for example, you can still get a “Keep left” or “Keep right” on the same street. Passing a ramp or service road on the main road usually needs no instruction. Taking the ramp and joining a motorway or trunk road still get directions.
- Walking and cycling directions keep street name changes as orientation cues.
- Roundabout exits count only the exits this mode may legally take, and the step is named after the exit road. A roundabout is a road tagged `junction=roundabout` or `junction=circular`, or `roundabout=yes`, an old spelling still found on a few roads. A ring with none of these tags is announced as ordinary turns.
- Going on board a ferry is a `ferry` step ("Take the ferry Dover - Calais"), whose duration includes the wait, and going ashore is a `disembark` step. Neither has a modifier. Where lines meet at sea there is no step. In the trace, traversals on board carry `"ferry": true`.
- Unnamed roads are described by kind: "the service road", "the footway", "the ramp".
- A cleanup pass removes noise from dual carriageways and squares. A step shorter than 35 m that is followed by a turn back onto the same road, or onto the road before it, becomes one maneuver with the combined angle. A U-turn through a median opening reads "Make a U-turn onto …". A short name change just before a roundabout is folded away.

## Speed limits

Every car route carries `speed_limits`, with or without `steps`, and so does a car leg of a [trip](trips.md). Bike and walking routes have no such field.

```json
"speed_limits": [{"geometry_range": [0, 41], "kph": 50}, {"geometry_range": [41, 58], "kph": 30}]
```

- `kph` is the posted limit for a car in the direction of travel, from `maxspeed:forward|backward`, `maxspeed` or `maxspeed:type`. Zone codes such as `RO:urban` become numbers and mph become km/h. It is not the speed the route expects to drive, which is lower ([policies](policies.md)).
- `geometry_range` gives inclusive indices into the route `geometry` (the whole route, also with via points), not into the line drawn in the lanes. Neighbouring stretches with the same limit are one entry.
- A stretch without a known limit is left out, so show no sign there. That covers roads without a tag, `maxspeed=signals` and roads without a general limit such as `DE:motorway`.
- Conditional limits apply when the request's `context` (`instant` with `timezone`, `wet`) or `depart_at` settles the condition. Otherwise the general limit is returned.

## Intersections

Each step lists the junctions it passes. `bearings` are the outward bearings of every road at the junction. `entry` says whether this mode may legally leave along each one from the incoming arc. `in` and `out` index into `bearings`. Legality comes from replaying the route's search states through `Policy::transition`, so turn restrictions, access and oneway rules match the router exactly.

## Lanes

`lanes` appear at decision junctions and maneuvers whose approach has `turn:lanes`, `turn:lanes:forward` or `turn:lanes:backward`. They are listed left to right as tagged.

- `valid`: the lane's arrows include the routed movement. Matching uses tiers. A slight right first looks for `slight_right`, then `right`, then `through`/`none`, and stops at the first tier that matches any lane.
- `recommended`: a subset of the valid lanes. When the next maneuver is within 250 m, only the valid lane closest to that side is recommended, so the driver is already in position.
- `lane_conflict: true`: no lane's arrows allow the routed movement.

**Turn restrictions win.** `turn:lanes` is often stale, so lane tags never make a turn legal or illegal. The route is computed from access, oneway and restriction relations first. If the tagged arrows then disagree with it, the lanes are still shown, none is valid and `lane_conflict` is set. Lane-aware routing (choosing a route because of the lane you are in) is M7.

## Viewer

The [viewer](../viewer/) requests steps for every route. The panel lists the steps with arrows, and clicking one zooms to its maneuver and shows the lanes (valid lanes filled, recommended ones highlighted). The search parameter `step=N` opens a step and `view=z/lat/lon` pins the camera.

The `rustile` base draws rustile's z15 street detail, including lane markings, sidewalks and crossings, on top of positron. It needs the street tiles from [reroute-styles](https://github.com/frozenbug-dev/reroute-styles) on `127.0.0.1:3001` and a running server:

```sh
mise run serve:romania  # the server the viewer asks for routes
mise run viewer         # open http://127.0.0.1:8090/?base=rustile
```

![Roundabout exit over rustile streets](screenshots/m5-roundabout.png)
![Lane recommendation before a fork](screenshots/m5-fork-lanes.png)
![Bike steps](screenshots/m5-bike-steps.png)
