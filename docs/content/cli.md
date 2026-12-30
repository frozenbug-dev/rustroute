---
title: Command line
---

Use `reroute COMMAND --help` for command-specific flags. Query results go to stdout or `-o FILE`, with logs on stderr.

| Operation | Commands and options |
| --- | --- |
| [Vector tiles](/tiles) | `tile build`, [`tile update`](/tiles/updates), `tile inspect`, `tile diff` |
| [Shared OSM source](/replication) | `osm ingest`, `osm index`, `osm init`, `osm apply`, `osm impact`, `osm status`, `osm checkpoint`, `osm compact` |
| [Graph revisions](/replication) | `graph --store DIR publish`, `update`, `status`, `rollback` |
| [Graph preparation](/serve) | `inspect`, `build`, `validate` |
| [Route](/reference) | `route GRAPH --mode MODE --from LON,LAT --to LON,LAT` with repeatable `--via` |
| Guidance | `route --steps`, `--lanes`, `--explain` |
| JSON requests | `route`, `matrix` and `trip` take `GRAPH --request FILE` using the corresponding HTTP body |
| [Graph exports](/exports) | `export GRAPH --view base` or `--view evaluated --mode MODE` |
| [Traffic revisions](/live) | `live publish`, `status`, `show`, `rollback` |
| [HTTP service](/http) | `serve GRAPH --listen HOST:PORT` or `openapi` for the standalone specification |

## Docker

The Quay image contains the static `reroute` binary for Linux on amd64 and arm64. Use the same image tag to build, update and serve graphs. The examples pin a commit. The `latest` tag follows builds of the default branch.

This alias mounts the working directory at `/data` for file-based commands. Use [separate port mappings](/serve#make-the-graph-available) for the HTTP server and a [host wrapper](/replication#follow-the-minute-feed) for the Python publisher.

```sh
docker pull quay.io/frozenbug/reroute-engine:sha-0663c82
alias reroute='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/reroute-engine:sha-0663c82'
reroute --version
reroute route data/out/monaco.rr --mode walk --from 7.4212,43.7379 --to 7.4281,43.7412 --steps
```

## Matching source checkout

The [source repository](https://github.com/frozenbug-dev/rustroute) is named `rustroute`. The engine image is named `reroute-engine`. To get the publisher scripts and source code for the image used in these guides, start in a fresh directory.

```sh
git clone https://github.com/frozenbug-dev/rustroute.git
cd rustroute
git switch --detach 0663c82
```

To build the same revision locally for the host architecture, run `docker buildx build --load -t reroute:local .` here and substitute `reroute:local` for the Quay image in the examples.

## Native binary

With Rust installed, run these commands from the checkout.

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
