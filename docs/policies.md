# Routing policies

A trip fixes the graph, mode, profile and context for the entire search. The default objective is elapsed time. A bike also prefers its own infrastructure: each second weighs 1.0 on cycleways, tracks and ways designated for bicycles, 1.1 in a cycle lane or on paths, footways, living streets and tracks, 1.2 on residential, unclassified and service roads, and 1.4 in other mixed traffic, so a cycleway wins over a road up to about 40 % shorter. A car keeps to main roads: each second weighs 1.0 on motorways, trunk, primary and secondary roads, 1.2 on tertiary roads and 1.3 on residential, unclassified, service and living streets and tracks. In town all of them share one speed limit, so by time alone a side street without lights would beat the main road beside it. This changes the choice of road, never `duration_ms`, and a departure-time route (`depart_at`) ignores it, since it looks for the earliest arrival. A pedestrian keeps to sidewalks: each second weighs 1.0 on footways, paths, pedestrian streets, steps and living streets and on roads tagged with a sidewalk (`sidewalk=both|left|right|yes`), 1.1 on minor roads and 1.3 on other roads with no sidewalk tags, 1.2 and 1.5 where `sidewalk=no`, 1.6 on a road whose sidewalk is mapped separately (`sidewalk=separate`) and 2.0 where `foot=use_sidepath`, so the route takes the separately mapped sidewalk and only crosses the road. Profile weight factors multiply on top. Pedestrian crossings (`footway=crossing`) are open to bikes at walking pace (6 km/h) unless tagged `bicycle=no`; one tagged `bicycle=yes` or `designated` is ridden at the normal speed. The router minimizes weight, breaking ties by duration and then distance. Changing a profile or the weather input requires a new query. The same graph file serves all of them.

A car drives each road at the average speed of its class or at 80% of the road's `maxspeed`, whichever is lower. The 80% stands for bends, slower vehicles and other roads joining: `maxspeed=130` averages 104, 90 averages 72 and 50 averages 40 km/h. OSRM uses the same share. Class averages are motorways 104 (the usual European limit of 130), trunk roads 80, primary 65, secondary 55, tertiary and links 45 (motorway links 50), residential and unclassified 30 km/h. `base_kph` in an explanation is this average, not the limit. A car also loses time at junctions: 8 s at a traffic light (`highway=traffic_signals`, an average that counts the green ones; main roads have the most lights but also the most green, and a longer wait sends cars round them through side streets), 8 s at a stop sign (`highway=stop`), 3 s for a right turn and 6 s for a left turn or turning back. A bend under 45° is not a turn. A light or stop sign only holds the direction it is tagged for, and a light within 70 m of the previous one, measured along the road whatever joins in between, belongs to the same junction and costs nothing more. Lights at pedestrian crossings are ignored, since most stand next to a junction's own light, and so are give-way signs. The turn times assume right-hand traffic. These waits count in `duration_ms` and weight and show in `delay_ms` of an explanation. Lights and stop signs need a graph built with format 3 or later; older graphs still open and only charge turns. Times assume no congestion: use live data or a departure time for that. Zone codes in `maxspeed`, or in `maxspeed:type` when no number is tagged, stand for the country's statutory limit: `RO:urban` is 50, `RO:rural` 90, `RO:trunk` 100 and `RO:motorway` 130 km/h, `*:urban` is 50 and `*:living_street` 20 everywhere, and rural, trunk and motorway limits are known for Romania, its neighbours (RS, HU, BG, MD, UA) and DE, AT, FR and IT. A tagged number wins over a zone, and an unknown code leaves the class speed. Speeds come from the tags when the graph is opened, so a speed change needs no graph rebuild. A car keeps off tracks and rough roads wherever a paved road serves. Rough roads are driven slower whatever their limit: at most 50 km/h when firm (`surface=compacted|fine_gravel`, `tracktype=grade2`, `smoothness=bad`), 40 when loose (`gravel`, `unpaved`, `pebblestone`, `grade3`, `very_bad`) and 25 when soft (`dirt`, `ground`, `grass`, `mud`, `sand`, `grade4`, `grade5`, `horrible` and worse); the worst of the three tags counts. Each second on them also weighs 1.5, 2 and 3 times as much. Each second on a track weighs 5 times as much, or 2 on a paved or `grade1` track, so a car takes a paved local road up to five times as long instead. Tracks and rough roads stay open, so a trip can start or end on one and use one where nothing else connects.

Start with the [Monaco bicycle example](../examples/monaco-bike.json) and the [build instructions](../README.md#quick-start-with-docker). On the pinned Monaco extract the default bike trip takes 229,289 ms with a weight of 309,785. The example reduces travel on secondary streets and adds five left-turn waits. It takes 266,991 ms and has a weight of 393,636. These are illustrative estimates.

![A bike crossing Calea 13 Septembrie on the zebra crossings between two cycle paths](screenshots/bike-crossing.png)

## Supplying a policy

Pass a [schema 1 request](../schemas/route-request-v1.json) with `--request trip.json`. Alternatively, pass the nested `profile` and `context` objects as separate JSON files with the coordinate flags.

```sh
target/release/reroute route data/out/monaco.rr \
  --from 7.4212,43.7379 --to 7.4281,43.7412 --connected \
  --profile bike.json --context trip-context.json --explain
```

Each JSON file is limited to 1 MiB. The inline request requires a mode. With flags, the mode defaults to the profile base or to car when both are omitted. An explicit mode must match the profile base. A Rust caller can deserialize `Profile` and `TripContext`, call `graph.policy(&profile, &context)?` once and reuse the result for multiple `route`, `route_vertices` and `snap` calls.

A standalone `bike.json` can include named polygons. The example coordinates use longitude first.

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

## Ferries

Ways tagged `route=ferry` are part of the network for every mode, so routes reach islands and cross straits.

- **Who may board** follows the usual access tags. Without any, a ferry takes everyone. One that only lists `foot` or `bicycle` takes no cars, because most of those are passenger lines, and bikes need `bicycle=yes` or `dismount`, a car ferry, or a line that does not mention `foot`.
- **Speed** comes from `duration` and the length of the way, worked out when the graph is built. Without a `duration`, or with one that makes no sense, it is 10 km/h up to 4 km, 15 up to 15 km, 20 up to 30 km and 30 beyond.
- **Waiting** is added each time a ferry leaves a port: as long as the crossing takes, but at least 5 and at most 30 minutes. Timetables, `interval`, `opening_hours` and seasons are not used, so check that a ferry runs.
- **Weight.** A car takes a ferry when that saves time. On foot or by bike, a metre on a ferry weighs at least as much as a metre on the best path, so a walk uses a ferry to cross water and not to save its legs along a coast. With a departure time only time counts, for every mode.
- Trips never start or end at sea: points snap to roads only.

To avoid ferries, forbid them, or give them a `penalty_ms` or a `weight_factor`:

```json
{"schema": 1, "base": "car", "rules": [{"id": "no-ferries", "when": {"field": "route", "eq": "ferry"}, "forbid": true}]}
```

Ferry routes mapped only as a relation, with no `route=ferry` on their ways, are not found, and neither are car trains.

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

**Turning back by car.** A car never turns back on the same road where the road simply continues, that is where the vertex has only one other exit the car may take: a node where OSM splits a street into two ways, a tram or rail crossing, a footway crossing. Nobody turns round in the middle of a street, and allowing it let routes dodge a turn restriction at the junction just before (a `no_left_turn` into a median crossing was once avoided by driving 25 m up a side street and back). Turning back at a real junction or a dead end is allowed and adds 20,000 to the weight (a preference, as in OSRM's car profile; duration is unchanged). Profile `turn` rules add to this. Explanations list a refused turn back with the reason `u_turn`. Walkers and cyclists can turn round anywhere. At an interior via, the router first tries continuing along the same road. If no path exists, it can reverse there subject to profile rules.

Factors multiply in rule order using six decimal places, rounded half up. Validation assumes any subset might match. The minimum combined speed and weight factors are 0.001, and the maximum combined weight factor is 1,000. Delays and penalties are nonnegative 32-bit integer milliseconds, summed once per matching directed segment traversal, including partial traversals. A way can be split at several junctions. Passing a via point inside a segment does not repeat the entry costs.

A* accounts for the rounding of individual segment costs. Snapshot profiles with any `weight_factor` below 1 use Dijkstra because a discount can round a traversal’s weight down to zero. Departure-time routes minimise elapsed time and can still use A*.

For a uniform segment, compute travel time from distance and effective speed. Compute travel weight from that time before rounding. Take differences of rounded cumulative values at the two stations for each component, then add delays to both and penalties to weight. At 36 km/h, 100 m takes 10,000 ms. A factor of 1.4 gives 14,000 weight units. A further 2,000 ms physical wait produces 12,000 ms duration and 16,000 weight.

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

## Reading results and errors

A successful result includes a GeoJSON line, snaps and per-traversal costs. See the [response fields](../README.md#route-fields). With `explain: true` or `--explain`, each traversal includes source facts, matching rule IDs, turn class, destination-only status, base and effective speeds, weight factor, delay and penalty. At junctions on the chosen route, `rejected` lists outgoing graph arcs excluded by the current policy or turn history and any matched ban IDs.

After CLI argument parsing, a failed route exits with a nonzero status and writes a [schema 1 error](../schemas/route-error-v1.json) to stdout. Failed searches leave any existing output file intact. Use the code for program logic. Human-readable messages can change.

```json
{"schema": 1, "error": {"code": "no_path", "message": "finding route: no path between locations"}}
```

| Code | Meaning |
|---|---|
| `invalid_request` | Invalid input file, schema, coordinates, profile or context |
| `graph_error` | Graph could not be opened or validated |
| `rebuild_required` | A policy needs attributes absent from an RR v1 file |
| `incomplete_coverage` | Strict routing rejected the graph or context |
| `no_origin_snap`, `no_destination_snap` | No eligible segment within the requested radius at that end |
| `no_path` | No legal connection between the selected endpoints |
| `search_error` | Search failed, for example on arithmetic overflow |
| `output_error` | Could not safely publish the requested output |
