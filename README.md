# rustroute

Routing on OpenStreetMap data, in Rust. A companion to [rustile](https://github.com/frozenbug-dev/rustile), which turns the same OSM extracts into vector tiles.

> Early scaffold: for now it only reads a PBF and counts its elements.

## Usage

```sh
mise install            # Rust, taplo, cargo-deny
mise run data:monaco    # download a small extract into data/in/
cargo run --release -- inspect data/in/monaco.osm.pbf
```

## Development

```sh
mise run check   # format, lint, deny, test
mise run fix     # auto-fix clippy lints and format
```

See [AGENTS.md](AGENTS.md) for the codebase layout and conventions.

## License

MIT
