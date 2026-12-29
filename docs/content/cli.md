---
title: Command line
---

Use `reroute COMMAND --help` for command-specific flags. Query results go to stdout or `-o FILE`, with logs on stderr.

| Operation | Commands and options |
| --- | --- |
| [Vector tiles](/tiles) | `tile build`, `tile inspect`, `tile diff` |
| OSM sources | `osm inspect`, `osm index`, `osm apply`, `osm impact` |
| [Graph preparation](/serve) | `inspect`, `build`, `validate` |
| [Route](/reference) | `route GRAPH --mode MODE --from LON,LAT --to LON,LAT` with repeatable `--via` |
| Guidance | `route --steps`, `--lanes`, `--explain` |
| JSON requests | `route`, `matrix` and `trip` take `GRAPH --request FILE` using the corresponding HTTP body |
| [Graph exports](/exports) | `export GRAPH --view base` or `--view evaluated --mode MODE` |
| [Traffic revisions](/live) | `live publish`, `status`, `show`, `rollback` |
| [HTTP service](/http) | `serve GRAPH --listen HOST:PORT` or `openapi` for the standalone specification |

## Docker

This alias mounts the working directory at `/data` for file-based commands. Use [separate port mappings](/serve#make-the-graph-available) for the HTTP server.

```sh
alias reroute='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/reroute-engine'
reroute route data/out/monaco.rr --mode walk --from 7.4212,43.7379 --to 7.4281,43.7412 --steps
```

## Native binary

Build from a [source checkout](https://github.com/frozenbug-dev/rustroute) with Rust installed.

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
reroute --help
```

## Graph inspection

| Command | Scope |
| --- | --- |
| `inspect MAP.osm.pbf --survey` | Source elements and tag counts |
| `inspect GRAPH.rr --way ID` | Geometry, retained tags and speeds for one OSM way |
| `validate GRAPH.rr` | File integrity and internal references |
