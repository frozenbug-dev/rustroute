---
title: Command line
---

Run `rustroute COMMAND --help` for flags and defaults. Coordinates use `longitude,latitude`. JSON results go to stdout and logs to stderr. Use `-o FILE` to save a result.

| Command | What it does |
|---|---|
| `build` | Build a graph from a PBF |
| `route` | A route, from flags or `--request file.json` (the same body as `POST /route`) |
| `matrix` | A matrix from `--request` |
| `trip` | A combined trip from `--request` |
| `export` | CSV tables of the graph for external solvers |
| `live` | Publish, inspect and roll back live feeds |
| `serve` | The HTTP server |
| `openapi` | Print the OpenAPI document |
| `inspect`, `validate` | Look inside a PBF or a graph |

## Docker

This alias mounts the working directory at `/data`. Use relative paths inside it. For HTTP port mapping see [serve your own region](/serve).

```sh
alias rustroute='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/rustroute'
rustroute route data/out/monaco.rr --mode walk --from 7.4212,43.7379 --to 7.4281,43.7412 --steps
```

## Native binary

With Rust installed, run these commands from a [source checkout](https://github.com/frozenbug-dev/rustroute).

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
rustroute --help
```

## Graph inspection

`inspect MAP.osm.pbf --survey` counts tags in the source. `inspect GRAPH.rr --way ID` returns the retained tags, geometry and speeds of an OSM way. `validate GRAPH.rr` checks the stored tables and references.
