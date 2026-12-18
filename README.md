# rustroute

A Rust library and CLI for static routing on OpenStreetMap extracts. Build one graph and query it by car, bicycle or on foot. The returned GeoJSON line can be drawn over tiles made by [rustile](https://github.com/frozenbug-dev/rustile).

**Prototype.** The current router uses fixed speeds and a subset of OSM rules. Check the graph diagnostics before using a route. Unresolved restrictions can leave prohibited turns available. This version does not provide live conditions, lane guidance, turn instructions or transfers between modes.

## Try Monaco

```sh
mise install
mise run data:monaco
cargo build --release --locked
target/release/rustroute inspect data/in/monaco.osm.pbf
target/release/rustroute build data/in/monaco.osm.pbf -o data/out/monaco.rr
target/release/rustroute validate data/out/monaco.rr
target/release/rustroute route data/out/monaco.rr \
  --mode bike --from 7.4212,43.7379 --to 7.4281,43.7412 --connected \
  -o data/out/route.json
```

Coordinates are **longitude,latitude** in WGS84 degrees. Use `--mode car` (default), `bike` or `walk`. Without `-o`, a route is written as JSON to stdout. Log messages go to stderr and follow `RUST_LOG`.

You can pass the same trip as `--request trip.json` in place of the route flags. The JSON reader requires schema 1, exactly two locations and a mode. The radius and connected option are optional. Unsupported fields are rejected.

```json
{
  "schema": 1,
  "locations": [[7.4212, 43.7379], [7.4281, 43.7412]],
  "mode": "bike",
  "radius_m": 100,
  "connected": true
}
```

### See it on a map

```sh
mise run viewer          # builds the release binary, then serves http://127.0.0.1:8090/
```

The [route viewer](viewer/index.html) lists the graphs in `data/out/`. Click to place A and B, drag the pins to reroute, and switch between car, bike and walk. It shows the snaps, distance, duration, graph diagnostics and the OSM ways on the route. You can also drop a JSON file written by `rustroute route -o` onto the map. The base map is OpenFreeMap. Pass `?style=<url>` to use another MapLibre style. [`viewer/serve.py`](viewer/serve.py) runs the CLI once per request, so every route reopens the graph (about a second for Romania).

### How points are matched

The router projects each point onto the nearest eligible segment within `--radius-m` (default 100). A disconnected path, one-way road or barrier can make that pair unreachable. With `--connected`, the router chooses the pair with the smallest total snap distance on a shared weakly connected component. It keeps exact contacts fixed. Component membership ignores direction and barriers, so a legal route may still be impossible. Check both reported snaps, especially around bridges, tunnels and parallel streets. Heading and level disambiguation are not implemented.

The result includes the following fields.

| Field | Meaning |
|---|---|
| `geometry` | GeoJSON LineString between the snapped locations, including intermediate shape points |
| `distance_mm`, `duration_ms`, `weight` | On-network length and estimated time. The static objective is duration in milliseconds. Off-network snap distances are excluded. |
| `snaps` | Projected coordinates, distance from input in metres, segment ID and station in millimetres |
| `trace` | Directed arcs in order, OSM way and inclusive source reference indices, start and end stations in way order and each traversal's duration |
| `source_sha256`, `diagnostics` | Input PBF fingerprint and graph-wide import diagnostics. Internal IDs are scoped to one graph. |
| `settled` | Number of search states settled before the goal |

### Inspect and build

```sh
target/release/rustroute inspect data/in/monaco.osm.pbf --survey
target/release/rustroute inspect data/out/monaco.rr --way 4227277
```

Plain PBF inspection logs element counts. The survey counts tag presence, including negative values. Graph inspection returns graph counts, with optional per-way geometry and directional speeds in km/h. Each speed array holds car, bike and walk, in that order. The first array follows OSM way direction, the second is reversed. Zero indicates unavailable travel.

The importer sorts node occurrences and resolved way references, spilling to private files under the output directory or `--tmp-dir`. Use `--sort-mib` (default 256) to budget the sort buffers. The final graph, PBF block, merge buffers and restrictions need additional memory. Allow disk space for temporary runs. Complete graphs replace the destination by rename.

The versioned graph uses a checked, buffered reader. Opening it verifies the checksum and rebuilds adjacency and turn tables. The spatial index is built on first use. Both graph and query state live in memory. Regional extracts are the current target. The format is experimental and may require rebuilding from the PBF after upgrades.

### Routing coverage

- Static speed estimates depend on road class, mode and numeric car speed limits, including directional limits and mph. There is no traffic, elevation, signal or turn delay model.
- Access checks cover common mode, direction, one-way, roundabout, contraflow and barrier tags. Access requiring private permission, delivery or destination context is conservatively excluded. Dismounting and walking a bike are outside this model. Regional laws and vehicle dimensions are not modeled.
- Routing follows mapped lines and shared OSM nodes. It retains partial edges, disconnected networks, repeated refs and original way geometry. It does not infer a junction from a geometric crossing or route across open areas.
- Turn-aware Dijkstra tracks the arrival arc and active restriction prefixes. It handles supported `no_*` and `only_*` relations with a via node or ordered via ways, including mode exceptions. Generic vehicle restrictions do not apply to walking. The importer does not infer legal turns from lane markings.
- `missing_refs` counts omitted node references. The importer never draws a line across a missing reference. `conditional_objects` counts encountered conditional tags by object on nodes, highway ways and restriction relations. Affected access, one-way and car speed conditions can exclude travel. Conditional turn clauses are not evaluated. Applicable unconditional rules still apply.
- `unresolved_restrictions` and `unsupported_restrictions` count incomplete or unrecognized relations. Only resolved sequences are enforced. Use `build --strict` to fail on any nonzero diagnostic. `validate` checks file integrity and structural consistency. It cannot certify completeness of the source data.

## Development

```sh
mise run check           # formatting, clippy, dependency checks and offline fixtures
mise run smoke:monaco    # survey, compare two builds, reopen and route in all modes
mise run bench:romania   # measure a larger build and three Bucharest routes
```

The extract tasks need Python 3 on Linux or macOS and download missing data. The [benchmark harness](bench/measure.py) measures separate release CLI processes, including graph loading and index construction. It checks pinned survey counts when the source digest matches. To reuse an existing extract directly, run the following command.

```sh
python3 bench/measure.py ../rustile/data/in/romania.osm.pbf 26.0975,44.435 26.0874,44.446 --compare
```

The [fixture generator](crates/rustroute-cli/tests/fixtures/generate.py) produces the synthetic PBF used by the integration tests. See [AGENTS.md](AGENTS.md) for the workspace layout.

## License and data

The software is MIT licensed. Example extracts are from [Geofabrik](https://download.geofabrik.de/) and contain © OpenStreetMap contributors data under the [ODbL](https://www.openstreetmap.org/copyright). Preserve the required attribution when sharing maps or graph data.
