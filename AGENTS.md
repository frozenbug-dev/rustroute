# AGENTS.md

Guidance for coding agents (and humans) working on rustroute. The README is for users; this file is for whoever changes the code. Open work is tracked in local, git-ignored plan files under `.agents/plans/`. They may be missing in a fresh clone.

## What rustroute is

A single Rust binary for routing on OpenStreetMap data. It complements [rustile](../rustile) (OSM PBF → vector tiles): rustile draws the map, rustroute finds the way across it. The two share conventions (workspace layout, lints, tooling) so code and habits carry over.

Priorities, in order:

1. throughput and predictable memory, up to the planet;
2. correct routing semantics from OSM tags (access, oneway, turn restrictions).

## Codebase structure

Cargo workspace, edition 2024, MSRV 1.90 (`rust-version`), `publish = false` everywhere. Shared dependencies are declared once in the root `Cargo.toml` under `[workspace.dependencies]`; crates use `dep.workspace = true`.

| Crate | Role |
|---|---|
| `rustroute-core` | Graph model and shared types (`Coord`) |
| `rustroute-osm` | PBF reading (`osmpbf` on rayon) and, later, graph extraction |
| `rustroute-cli` | The `rustroute` binary (clap): `inspect` |

Outside `crates/`:

- `.github/workflows/`: `ci.yml` (`mise run check`), `docker.yml` (the image).
- `data/`: git-ignored. Holds `in/` (downloads) and `out/`.

## Tooling

Tools are pinned through mise (`mise.toml`, `mise.lock`).

- `mise run check`: fmt check, taplo, clippy with `-D warnings`, `cargo deny`, tests. CI runs this.
- `mise run fmt` / `mise run fix`: format, or auto-fix clippy lints then format.
- `mise run data:monaco`: the small extract for quick runs; `mise run inspect:monaco` to try it.

## Conventions

- Clippy pedantic is on workspace-wide; numeric casts are allowed (see the root `Cargo.toml`). Fix lints rather than `#[allow]` them, and justify any `allow` with a comment.
- No `println!`/`eprintln!`: log with `tracing`. `RUST_LOG` controls the level (default `info`).
- `unsafe` needs a `// SAFETY:` comment.
- New dependencies go in `[workspace.dependencies]` and must pass `cargo deny` (licenses in `deny.toml`).
