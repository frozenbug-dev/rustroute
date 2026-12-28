---
title: Publish a road closure
description: Close one direction of a road for a limited time and verify the change.
---

## Enable updates

Configure the same `RUSTROUTE_API_KEY` in the [native server](/serve) and publishing client environments. Keep it out of browser code and use TLS for remote writes.

```sh
rustroute serve data/out/region.rr --listen 127.0.0.1:8091 --live data/out/region.live
```

If the store already has a revision, record `store.current` from `GET /live` for rollback.

## Identify the road

Use `trace[].span.way` from a [route](/reference#route-fields) and check the OSM node order with `rustroute inspect data/out/region.rr --way WAY_ID`. A `forward` closure follows that order, while `backward` covers traversals with `reverse: true`.

Save the feed as `closure.json`, substituting your way ID, publication time and work window. Reusing an observation ID replaces that observation across the store.

```json
{
  "schema": 1,
  "source": "roadworks",
  "issued_at": "2027-04-12T06:00:00Z",
  "observations": [{
    "id": "bridge-repair",
    "type": "closure",
    "modes": ["car"],
    "way": 231253159,
    "direction": "forward",
    "valid_from": "2027-04-12T07:00:00Z",
    "valid_until": "2027-04-12T18:00:00Z"
  }]
}
```

## Publish and verify

```sh
curl -sS http://localhost:8091/live/feeds \
  -H "Authorization: Bearer $RUSTROUTE_API_KEY" --data-binary @closure.json
curl -sS http://localhost:8091/live
curl -sS http://localhost:8091/live/features
```

Compare the published revision with `live.revision`. During the work window, the affected direction should appear in `/live/features` and disappear from eligible car routes. If it does not, check `live.pending`, `live.expired` and `live.quarantined` for timing or matching problems.

## Undo an update

| Scope | Action |
| --- | --- |
| Scheduled reopening | Allow the closure to expire at `valid_until`. |
| One observation | Publish a [feed](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/live-feed-v1.json) containing `{"id":"bridge-repair","delete":true}` in `observations`. |
| Entire store | Send the saved revision, for example `{"revision":3}`, to `POST /live/rollback` with the same bearer token. This restores all observations as of that revision. |
