---
title: Command line
---

Use `reroute COMMAND --help` for command-specific flags. Query results go to stdout or `-o FILE`, with logs on stderr.

| Operation | Commands and options |
| --- | --- |
| [OSM extract](#graph-inspection) | `osm inspect MAP.osm.pbf`, optionally with `--survey` |
| [Graph preparation](/serve) | `graph build`, `graph inspect`, `graph validate` or their shorter forms `build`, `inspect`, `validate` |
| [Vector tiles](/tiles) | `tile build`, `tile inspect`, `tile diff` |
| [Separate archives](/tiles/formats#three-independent-files) | Run `tile build` once for the basemap, once with `--indoor-only` and once with `--streets-only`. Give each run its own output path. |
| [Route](/reference) | `route GRAPH --mode MODE --from LON,LAT --to LON,LAT` with repeatable `--via` |
| [Rerouting](/routing#rerouting-while-moving) | Add `--heading-deg 90` for an eastbound start. The shorter spelling `--heading 90` also works. |
| Guidance | `route --steps`, `--lanes`, `--explain` |
| JSON requests | `route`, `matrix` and `trip` take `GRAPH --request FILE` using the corresponding HTTP body |
| [Graph exports](/exports) | `export GRAPH --view base` or `--view evaluated --mode MODE` |
| [Traffic revisions](/live) | `live publish`, `status`, `show`, `rollback` |
| [HTTP service](/http) | `serve GRAPH --listen HOST:PORT` or `openapi` for the standalone specification |

## Docker

The Quay image contains the static `reroute` binary for Linux on amd64 and arm64. Use the same image tag to build, validate and serve graphs. The examples pin a commit. The `latest` tag follows builds of the default branch.

This alias mounts the working directory at `/data` for file-based commands. Use [separate port mappings](/serve#make-the-graph-available) for the HTTP server.

```sh
docker pull quay.io/frozenbug/reroute-engine:sha-0663c82
alias reroute='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/reroute-engine:sha-0663c82'
reroute --version
reroute route data/out/monaco.rr --mode walk --from 7.4212,43.7379 --to 7.4281,43.7412 --steps
```

## Source checkout

Clone the [source repository](https://github.com/frozenbug-dev/rustroute) to build the engine or viewer locally.

```sh
git clone https://github.com/frozenbug-dev/rustroute.git
cd rustroute
```

To build a Docker image for the host architecture, run `docker buildx build --load -t reroute:local .` from the repository root. Substitute `reroute:local` for the Quay image in the examples.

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
| `osm inspect MAP.osm.pbf` | Counts of nodes, ways and relations in the log |
| `osm inspect MAP.osm.pbf --survey` | Road, lane, cycleway and turn-restriction tag counts as JSON |
| `inspect GRAPH.rr --way ID` | Geometry, retained tags and speeds for one OSM way |
| `validate GRAPH.rr` | File integrity and internal references |
