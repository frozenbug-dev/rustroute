# Departure-time routes

A route or matrix with `depart_at` finds the **earliest arrival** for that departure. Every road is costed at the moment it is reached: typical speeds by local time of week, live observations up to a forecast horizon, and closures that start during the trip.

```sh
target/release/rustroute route data/out/romania.rr --from 26.0418,44.4475 --to 26.1520,44.4120 \
  --mode car --depart-at 2026-12-16T06:15:00Z --typical examples/predict/bucharest-typical.json \
  --live data/out/romania.live
```

| Same Bucharest trip | Duration | Distance |
|---|---|---|
| Snapshot (no departure time) | 13.7 min | 11.18 km |
| Wednesday 03:00 local | 13.7 min | 11.18 km |
| Wednesday 08:15 local, morning rush | 26.4 min, by another road | 12.03 km |
| Friday 17:30 local | 28.2 min | 12.16 km |

Each took 1.38 s cold at about 730 MB resident, the same as a snapshot route.

| 03:00 | 08:15 |
|---|---|
| ![night](screenshots/m10-night.png) | ![rush](screenshots/m10-rush.png) |

## Request

| Field | Meaning |
|---|---|
| `depart_at` | RFC3339 departure. Switches the response to `"time_model": "time_dependent"` |
| `horizon_min` | Live observations count up to this many minutes after departure (default 60, at most a week) |

The CLI takes the same as `--depart-at` and `--horizon-min`. `--typical FILE` (also on `matrix` and `serve`) loads typical speeds. `--live DIR` and `--live-revision` select the live store as usual. `--live-at` does not apply, because the live store is read as a timeline.

The response adds `arrive_at` and a `prediction` section: departure, horizon end, live revision and number of snapshots, closures that start inside the horizon, and how many typical patterns matched. `weight` equals `duration_ms`.

A matrix with `depart_at` starts every source at that instant. Its `objective` is `arrival`, and each cell equals the departure-time route between the two stops.

## Typical speeds

[`typical-v1.json`](../schemas/typical-v1.json) describes weekly patterns as fractions of the profile speed, in one IANA zone ([example](../examples/predict/bucharest-typical.json)):

```json
{
  "schema": 1,
  "timezone": "Europe/Bucharest",
  "modes": ["car"],
  "profiles": {
    "arterial": [
      {"days": ["mo", "tu", "we", "th", "fr"], "from": "07:00", "to": "09:30", "speed_factor": 0.45}
    ]
  },
  "highways": {"primary": "arterial", "secondary": "arterial"},
  "ways": [{"way": 4227277, "direction": "forward", "profile": "arterial"}]
}
```

- Patterns apply to the listed `modes` (car by default).
- They are assigned by `highway` value or by oriented way span, matched like live observations. Way patterns win.
- Factors are in (0, 1]: typical traffic only slows roads below the profile speed. Overlapping bands take the lowest factor.
- Bands are local times. Each query lays them out as UTC intervals for 48 hours from departure, so daylight saving changes move them correctly. A Bucharest 07:00 band starts at 05:00 UTC in winter and 04:00 UTC in summer. After 48 hours the profile speed applies.

## The model, and why it is exact

The search is Dijkstra (or A*) on arrival time. That is exact when every arc's arrival function `A(t) = t + elapsed(t)` never decreases: leaving later never gets you there sooner (the FIFO property). Each input keeps that property:

- **Speeds** are integrated over the time bands an arc is driven through. A car that enters a road at 06:59 drives the first minute at night speed and the rest at rush speed. Speed buckets applied at the moment of entry would let a later departure overtake an earlier one.
- **Closures** apply from the moment they start and then stay closed for the rest of the query. Waiting for a closure to lift is not modelled, and a road that opened up later would break FIFO.
- **Turn delays** from live data never let a later arrival leave earlier. A vehicle arriving just before a queue clears leaves no later than one arriving after.
- **Live observations** apply inside the horizon. A speed observed now says little about the road in three hours, so after the horizon only typical speeds and the profile apply. Closures seen inside the horizon stay closed.
- **OSM time conditions** (see [conditional coverage](policies.md#trip-context)) are evaluated once, at departure. The response says so with `"conditions_at": "departure"`. Evaluating them at each traversal is open.
- **Via points** share one departure, live revision and forecast horizon. The clock advances by the exact elapsed milliseconds across all legs. OSM conditions stay fixed at the original departure. Passing a via point partway along a road keeps the original entry time and charges entry delays once.
- **Preferences** do not steer departure-time routes: the objective is arrival time. Profile speed factors, caps and delays still shape travel time. Weight factors and penalties do not, because minimising them together with arrival needs several labels per state.

Live observations and typical patterns can only lower speeds. A* uses a lower bound for each remaining leg that accounts for rounding on short segments.

## Tests

- [Core test](../crates/rustroute-core/src/predict.rs) sweeps 80 departures, one a minute through a turn delay, a weekday rush, a deeper Wednesday band and a closure that starts mid-sweep. Each sweep is checked against an independent oracle. The oracle walks every simple path in 100 ms steps, reads local time from the zone at each step, and samples later arrivals for turn delays. The search agrees within 1 ms, arrival times never decrease and the route changes three times.
- Daylight saving: 04:30 UTC is outside the 07:00 band in January (06:30 local) and inside it in July (07:30 local). Saturdays are free.
- Without patterns or live data, a departure-time route equals the snapshot route.
- [CLI test](../crates/rustroute-cli/tests/predict.rs):
  - typical speeds flip a bike route only on weekday mornings;
  - patterns for other modes are ignored;
  - a closure that starts 20 s after departure applies, one after the trip and one past the horizon do not;
  - matrix cells equal routes;
  - invalid departures, mismatched `context.instant` and out-of-range factors are rejected.

## Open

- Typical speeds come from a hand-written file. Building them from probe data, and per-arc weekly speed tables in the graph, are open.
- Static OSM conditions at traversal time, waiting at closures, and preferences combined with arrival time.
- Time-dependent evaluated exports: the successor API stays a static snapshot.
