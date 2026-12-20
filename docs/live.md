# Live costs

Traffic speeds, closures, turn delays and rain change routes, matrices and evaluated exports without rebuilding the graph. Every result stays a **frozen snapshot**: a query pins one revision and one evaluation instant and reports both.

```sh
target/release/rustroute live publish examples/live/bucharest.json --store data/out/romania.live --graph data/out/romania.rr
target/release/rustroute route data/out/romania.rr --from 26.0975,44.435 --to 26.0874,44.446 --mode car \
  --live data/out/romania.live --live-at 2026-12-19T08:00:00Z --steps
target/release/rustroute live status --store data/out/romania.live
target/release/rustroute live rollback --store data/out/romania.live --to 1
target/release/rustroute live show data/out/romania.rr --live data/out/romania.live -o data/out/live.geojson
```

`--live`, `--live-revision` and `--live-at` work the same on `route`, `matrix` and `export --view evaluated`. The instant defaults to the trip context's `instant`, then to the current time. Responses carry a `live` report (`snapshot.live` for matrices, `live` in the export manifest):

```json
"live": {"revision": 1, "effective_time": "2026-12-19T08:00:00Z", "active": 3, "pending": 0, "expired": 0,
         "closed_arcs": 3, "speed_arcs": 1, "turn_effects": 0, "wet_segments": 122549, "quarantined": []}
```

## Feeds

A feed ([schema](../schemas/live-feed-v1.json), [example](../examples/live/bucharest.json)) is a replayable batch of observations from one source:

| `type` | Location | Value | Effect |
|---|---|---|---|
| `closure` | span | — | removes the arcs for the listed modes |
| `speed` | span | `speed_kmh` in (0, 300] | lowers the arc's speed; never raises it above the static estimate |
| `turn_delay` | turn | `delay_s` in [0, 3600] | adds time and weight to one movement |
| `turn_closure` | turn | — | forbids one movement |
| `weather` | `bbox` | `precipitation_mm_h` | rain slows outdoor arcs (not tunnels, covered or indoor ways) |

- A **span** is an OSM `way` with `from_node` → `to_node` (both junction nodes of that way), or the whole way with an explicit `direction` of `forward`, `backward` or `both`. A bare way id is rejected, so a report for one direction never silently closes a two-way road.
- A **turn** is `from_way`, `via_node` and `to_way`.
- `modes` restricts the effect; empty means all modes. `valid_from` and `valid_until` bound it in time; open ends are unbounded.
- Zero speed is rejected: say `closure` for a blocked road.
- Observations match OSM ids, not graph arc ids, so a feed keeps working across graph rebuilds. Anything that does not match (unknown way, a node that is not a junction on the way, ways that do not meet) is **quarantined** and listed in the report, never guessed.

## Precedence

1. Access, oneway and turn restrictions from OSM decide what exists. Live data never grants access.
2. A valid closure wins over everything else.
3. An observed speed replaces the static estimate when lower. It already reflects weather, so rain is not applied on top.
4. Otherwise rain multiplies the speed: car 90 %, bike 85 % (70 % on unpaved surfaces), walk 90 %. These are placeholders until calibrated against observed speeds.
5. Among speeds for the same arc, the latest `observed_at` (else `valid_from`) wins, then the larger id.

## Store and publication

A store is a directory of numbered, complete revisions (`rev-00000001.json`, …) and a `CURRENT` pointer.

- `live publish` (or `POST /live/feeds` on `rustroute serve`, with the API key; see [serving](serve.md#live-updates-over-http)) validates the whole feed first; an invalid feed publishes nothing. It merges the feed into the current revision by id (`"delete": true` removes one), drops observations already expired at `issued_at`, writes the next revision, then atomically replaces `CURRENT`.
- A query reads `CURRENT` once and compiles that revision. A publication during the query does not affect it. Old revisions stay on disk, so `--live-revision N` replays any of them and `live rollback --to N` is a pointer change.
- In process, `live::Shared` holds an `Arc<Live>`. Readers `pin()` it for a whole query; `publish()` swaps in the next one. A pinned snapshot is never mutated.
- `Live::compile` turns a revision into sparse per-arc and per-movement tables for one graph and instant. Attach it with `Policy::with_live`. Closures change connectivity, so a live policy keeps a private component cache for connected snapping.

## Viewer

`mise run viewer` shows a **live traffic** checkbox when its server has a published live snapshot. It draws `GET /live/features`: closed arcs as red dashes and slowed arcs in orange, under the route. Routes use the server's snapshot whether or not the layer is shown. The URL accepts `live=1`.

![Before: the static route along Strada Berzei](screenshots/m6-before.png)
![Live: roadworks close Strada Berzei, the route detours](screenshots/m6-live-closure.png)

## Not yet

Polyline map matching for feeds without OSM ids, wind and temperature, lane-level closures (M7), typical historical speeds, time-dependent prediction (M10), sharded publication and feed staleness alerts.
