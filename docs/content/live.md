---
title: Publish a road closure
description: Close one direction of a road for a limited time and verify the change.
---

## Enable updates

Start the [native server](/serve) with a writable store. Set `RUSTROUTE_API_KEY` in the server and publishing client's environments. Keep the key out of browser code. Use TLS for remote access.

```sh
rustroute serve data/out/region.rr --listen 127.0.0.1:8091 --live data/out/region.live
```

Check `GET /live` and record the current revision before publishing.

## Identify the road

Find the OSM way ID in a [route trace](/reference). Check its node order with `rustroute inspect data/out/region.rr --way WAY_ID`. Forward follows that order. Use `both` only if the closure affects both directions.

Save the following as `closure.json`. Replace the way ID and timestamps with the actual road, publication time and work window. Each observation needs a stable ID so a later feed can update it.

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

Check the revision and the active, pending and expired counts. A quarantined observation didn't match the graph. Correct the ID or direction and republish. During the closure, check the affected geometry in the GeoJSON response and repeat the original car route.

## Undo an update

Let a temporary closure expire normally. To undo an entire publication, send the previously recorded revision to `POST /live/rollback` with the same authorization header and a body such as `{"revision": 3}`. This restores the whole revision, including other observations. To remove just one observation, publish its ID with `"delete": true` in a new feed.

See the [feed schema](https://github.com/frozenbug-dev/rustroute/blob/main/schemas/live-feed-v1.json) for speed reports, turn delays and weather.
