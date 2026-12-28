---
title: Viewer configuration
---

Set these environment variables when starting the viewer. The browser and viewer container can use different addresses for the same routing server.

| Variable | What it sets | Default |
|---|---|---|
| `RUSTROUTE_SERVE` | The servers the viewer asks, comma separated, one graph each (`URL`, or `NAME=URL` to rename a graph). The viewer's server calls them, so use addresses reachable from inside the container | `http://127.0.0.1:8091` |
| `RUSTROUTE_PUBLIC_API` | The same servers as the browser reaches them, in the same order. Only the API docs page uses it, to send requests from the browser | `RUSTROUTE_SERVE` |
| `RUSTROUTE_TILES` | A [Martin](https://martin.maplibre.org/) serving rustile street tiles, as the browser reaches it | the viewer's host on port 3001 |
| `RUSTROUTE_BASE` | The initial base map. Martin serves `reroute-light` and `reroute-dark` and supplies street detail for `rustile`. The other options are `positron` and `liberty` | `reroute-light` |
| `RUSTROUTE_SEARCH` | An [open-geocode](https://search.frozenbug.dev/openapi.json) server for the point fields' address search and the names of clicked points, as the browser reaches it. Empty turns search off | `https://search.frozenbug.dev` |
| `RUSTROUTE_OUT` | Where review reports are written (`reports/`) and overlay files are read; mount a volume here to keep them | `/data` |
| `PORT` | The port it listens on | `8090` |

The graph list comes from the servers: each one's `/health` names the graph it serves, and `?graph=<name>` in the URL picks one.

## Street tiles

Use `positron` or `liberty` for a hosted map without local street tiles. To show individual lanes, run `mise run data`, `mise run build` and `mise run serve` in a [reroute-styles checkout](https://github.com/frozenbug-dev/reroute-styles). Set `RUSTROUTE_TILES` to the Martin URL reachable from the browser, then choose `reroute-light`, `reroute-dark` or `rustile` and zoom to level 16.

[Follow a route in the viewer](/quick-start#see-the-route-on-a-map-optional) or read [how lane guidance works](/lanes).
