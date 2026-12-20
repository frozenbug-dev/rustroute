# Combined trips

Two kinds of mode change: pushing a bike where riding is not allowed, and leaving a vehicle at a transfer point to continue on foot.

## Pushing a bike

The built-in bike pushes by default (4 km/h, 15 s per dismount), so a short gap in the cycling network costs a dismount instead of a detour: at Piața Spitalului in Arad a cycle path ends 24 m against a one-way, and walking that stretch saves 260 m round the roundabout. A profile file opts in, with its own pace and penalty:

```json
{"schema": 1, "base": "bike", "push": {"speed_kph": 4, "dismount_ms": 15000}}
```

Where riding is not allowed but walking is, the bike is pushed at `speed_kph`. Each pushed stretch costs `dismount_ms` once, when the rider dismounts. Pushing follows pedestrian access, with these exceptions:

- A road that explicitly bans bicycles (`bicycle=no` on anything that is not a footway, path, pedestrian street, sidewalk, corridor or living street) stays closed.
- Steps with `ramp:bicycle=yes`, `ramp=yes` or `ramp:stroller=yes` allow up to 3 km/h. Other steps drop to 1 km/h because the bike is carried. Rebuild older graphs from the PBF to pick up ramp tags.
- Bicycle turn restrictions, profile rules and live observations still apply. A walkway with destination-only access can serve an endpoint and cannot provide a shortcut between public roads.

Pushed traversals carry `"push": true` in the trace. The directions add `dismount` and `remount` steps:

```
Head east on Push Street
Dismount and push your bike along the footway
Get back on your bike along Ride Street
You have arrived
```

A profile file without `push` never leaves the cycling network, except to cross the road at pedestrian crossings ([policies](policies.md)). With pushing allowed, a destination may also snap to a footway.

![Walking the bike 24 m against a one-way at Piața Spitalului](screenshots/bike-push-gap.png)

## Park and walk

`rustroute trip` plans a one-way trip with one transfer ([request schema](../schemas/trip-request-v1.json), [example](../examples/trip/old-town.json)):

```sh
target/release/rustroute trip data/out/romania.rr --request examples/trip/old-town.json \
  --geojson data/out/trip-old-town.geojson
```

- `modes`: the vehicle (car or bike), then the mode after the transfer, usually walk.
- `transfers`: candidate points with `park_s` (time to park and leave; adds to duration and weight), `fee` (converted to weight with `value_of_time_per_hour`) and `available` (from an availability snapshot).
- `max_second_leg_m` sets a nonnegative distance limit on the second leg. If the cheapest route is too long, the router looks for the cheapest one that fits. A transfer is `too_far` only if no route fits.
- `profiles`, `context`, `steps` and `lanes` work as for routes, and `--live` applies to both legs.

The router minimises `first(origin → point) + transfer + second(point → destination)` over the available transfer points. It prices both legs with matrices. Where the second leg exceeds the distance limit, a separate search keeps shorter alternatives even when they cost more. The returned legs must match the priced costs exactly. Every candidate has a status (`ok`, `unavailable`, `no_snap`, `unreachable` or `too_far`) and the available costs.

The response names the transfer, totals both legs and records custody: `"vehicle": {"mode": "car", "left_at": "unirii"}`. The vehicle stays where it was left; a later trip must start from there to use it.

In the example, Unirii wins over Universitate, which is nearer the destination, because its fee and parking time cost less than the extra walk. Picking the car park closest to the destination would miss that. The [test](../crates/rustroute-cli/tests/combined.rs) checks the choice against routing every candidate's legs separately.

![Park at Unirii, walk into the old town](screenshots/m8-park-and-walk.png)

## Not yet

- Transfer points from OSM (`amenity=parking`, bicycle parking) instead of the request.
- Round trips that return to the vehicle.
- More than one transfer, or public transport.
- Multi-criteria labels for money against time beyond a fixed value of time.
