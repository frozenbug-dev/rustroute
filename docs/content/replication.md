---
title: Keep routing and tiles in sync
description: Ingest an OSM extract once, follow a minute feed and check which revision the router and tile server are serving.
---

Use one packed OpenStreetMap source for the routing graph and the tile archives. Each batch adds changes to a shared store. The graph updater and tile renderer can then read the same revision without reopening the PBF.

| Output | How to update it |
| --- | --- |
| Graph and one MBTiles archive with the basemap, streets and indoor features | Run the [15-minute publisher](#follow-the-minute-feed). |
| Graph and three MBTiles archives for the basemap, indoor features and streets | [Apply each batch once](#apply-a-batch-for-separate-archives) and refresh all three files at that sequence. |
| Static PMTiles | [Build a replacement](/tiles/formats) and switch readers to it. |

Use an extract and replication feed covering **the same region**. Find the last complete sequence included in the extract from the provider. Reconcile any partial minute first. A planet feed applied to a regional extract can introduce objects outside the extract and references to missing nodes.

## Prepare the shared source

Start at the root of a [matching source checkout](/cli#matching-source-checkout) with the [command line](/cli) available and a fresh output directory. In the example, `data/in/region.osm.pbf` includes all changes through sequence 100. Substitute your sequence and choose a stable source label. Keep the same shell for the update commands. Stop on any error before recording a checkpoint.

```sh
mkdir -p data/out
base=data/out/base
idx="$base/base.idx"
src=data/out/state
graphs=data/out/graphs
label=region
seq=100

reroute osm ingest data/in/region.osm.pbf "$base"
reroute osm init "$base" "$idx" "$src" --source "$label" --sequence "$seq"
reroute build "$base" -o data/out/region.rr
reroute graph --store "$graphs" publish data/out/region.rr \
  --source "$label" --sequence "$seq"
reroute osm checkpoint "$src" routing "$seq"
```

Keep the packed directory immutable. The source store and the graph store each need their own writable directory. Retain the original extract separately for recovery.

## Choose the tile layout

For **three archives**, [initialise each file and checkpoint the set](/tiles/updates#refresh-three-separate-archives), then continue with [manual batches](#apply-a-batch-for-separate-archives). Skip the combined archive and the automatic publisher.

For **one combined archive**, initialise it with `tile update`. An archive created with `tile build` lacks the contributor index needed for this workflow.

```sh
archive=data/out/live.mbtiles
reroute tile update --osm "$base" --index "$idx" --source-store "$src" \
  --sequence "$seq" --nodes packed --streets --indoor -o "$archive" &&
  reroute osm checkpoint "$src" tiles "$seq"
```

## Follow the minute feed

Run the [publisher](https://github.com/frozenbug-dev/rustroute/blob/13b1a45/examples/updates/replicate.py) from a matching source checkout on Linux. It uses Python 3, GNU `cp` and a filesystem supporting reflinks for the archive. Keep `catch_up.py` beside `replicate.py`. Use a single writer for these stores and the archive.

With a native build, set `engine=target/release/reroute`. With Docker, run Python on the host. The engine image contains just the static executable. The publisher needs an executable path for `--bin`, so use a wrapper that preserves absolute paths to the temporary files as well as relative paths. Keep the inputs and outputs under the mounted directory.

```sh
export REROUTE_IMAGE=quay.io/frozenbug/reroute-engine:sha-13b1a45
cat >reroute-docker <<'SH'
#!/bin/sh
set -eu
exec docker run --rm --user "$(id -u):$(id -g)" \
  -v "$PWD:$PWD" -w "$PWD" "$REROUTE_IMAGE" "$@"
SH
chmod +x reroute-docker
engine=./reroute-docker
```

Set `feed` to the provider's numbered HTTPS minute feed or a local mirror such as `file://$PWD/mirror`. With an existing tile server, add `--after-tiles /absolute/path/to/reload-tiles` to wait for the [server to reopen the archive](#check-what-is-being-served) before acknowledging tiles.

```sh
python3 examples/updates/replicate.py "$base" "$src" "$graphs" "$archive" \
  "${feed:?Set feed to the matching minute feed}" --source "$label" \
  --bin "$engine" --minutes 15 --follow
```

Omit `--follow` to process at most one complete batch. The publisher downloads 15 consecutive minute files, applies them once and starts routing and rendering together. Use `--serial` if the jobs compete for memory or disk bandwidth. The archive stays private until routing succeeds. A change early in a window waits for the remaining files and the processing time.

Compare `seconds` in each JSON report with the actual arrival interval. The `graph_s` and `tiles_s` times can overlap. A feed with a backlog advances one complete batch at a time.

## Apply a batch for separate archives

Start with the graph and all three [indexed archives](/tiles/updates#refresh-three-separate-archives) at the same sequence. In this example the next three files cover sequences 101 to 103. Use the same files in the same order for ingestion and routing.

```sh
seq=103
set -- data/in/101.osc.gz data/in/102.osc.gz data/in/103.osc.gz
reroute osm apply "$src" "$@" --source "$label" --sequence "$seq" &&
  reroute graph --store "$graphs" update "$@" --base "$base" --index "$idx" \
    --source-store "$src" --source "$label" --sequence "$seq" &&
  reroute osm checkpoint "$src" routing "$seq"
```

Now [refresh the three archives](/tiles/updates#refresh-three-separate-archives) at `seq=103` from the shared store. Acknowledge `tiles` once all three updates succeed. Each database commits separately. For a coordinated cutover, stage all three copies in a new directory and switch to a ready tile server serving that directory.

## Check what is being served

In another terminal, run `reroute serve --graph-store data/out/graphs` with the native binary, or mount the graph **directory** in Docker. A server started on a single `.rr` file keeps its original graph.

```sh
docker run --rm --user "$(id -u):$(id -g)" -p 127.0.0.1:8091:8091 \
  -v "$PWD/data:/data" quay.io/frozenbug/reroute-engine:sha-13b1a45 \
  serve --graph-store out/graphs --listen 0.0.0.0:8091
```

Check `curl -fsS http://127.0.0.1:8091/health` for `source_sequence` and `graph_reload_error`. Compare the sequence with `result.current.sequence` and `result.consumers` from `reroute osm status data/out/state`.

Mount the archive's parent directory in Martin. An open file or cache can keep serving old tiles after the publisher replaces the path. The optional host hook receives the archive path and sequence as arguments. Reopen the archive, refresh caches and verify a changed tile before returning success. Restarting a single Martin instance can briefly interrupt requests.

## Resume an interrupted batch

If a checkpoint is behind, finish that batch before moving the source forward. Only the current and previous source revisions are retained.

- For the automatic publisher, rerun the same command. A graph failure discards any staged tiles. If the graph succeeded and rendering or the hook failed, the publisher can finish from the local source store. Make the hook safe to repeat.
- For separate archives, retry the same sequence and settings on every unfinished archive. Keep the original OSC files until routing has succeeded. Check both consumer checkpoints before starting the next batch.
