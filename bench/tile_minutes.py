#!/usr/bin/env python3
"""Replay numbered OSM minutes against disposable copies of a stopped tile replica.

Use a Linux filesystem supporting reflinks for the archive and work directory.
Inputs must already be downloaded. The state and indexed MBTiles must start
at the same revision. Keep both inputs immutable throughout the run.
"""
import argparse
from contextlib import closing
import gzip
import json
import math
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import time
import xml.etree.ElementTree as ET


def clone(archive, target):
    # A full planet copy can cost hundreds of GB. Refuse an accidental byte copy.
    subprocess.run(["cp", "--reflink=always", archive, target], check=True)
    # Keep a complete set of touched keys for comparison against a single
    # cumulative render. Payload IDs need not agree across SQLite histories.
    with closing(sqlite3.connect(target)) as db, db:
        # A previous replay can supply the starting archive for another window.
        db.execute("CREATE TABLE IF NOT EXISTS bench_addresses(z,x,y,PRIMARY KEY(z,x,y)) WITHOUT ROWID")
        db.execute("CREATE TABLE IF NOT EXISTS bench_sources(tile INTEGER PRIMARY KEY)")
        for table, audit, keys in [
            ("tiles_shallow", "bench_addresses", ["zoom_level", "tile_column", "tile_row"]),
            ("reroute_sources", "bench_sources", ["tile"]),
        ]:
            db.execute(f"DELETE FROM {audit}")
            for op in ("INSERT", "UPDATE", "DELETE"):
                side = "old" if op == "DELETE" else "new"
                values = ",".join(f"{side}.{k}" for k in keys)
                db.execute(f"""CREATE TRIGGER IF NOT EXISTS {audit}_{op} AFTER {op} ON {table}
                               BEGIN INSERT OR IGNORE INTO {audit} VALUES ({values}); END""")


def compare(sequential, direct):
    """Compare every address and contributor touched on either copy, including deletions."""
    def uri(path):
        return path.resolve(strict=True).as_uri() + "?mode=ro"

    with closing(sqlite3.connect(uri(sequential), uri=True)) as db:
        db.execute("ATTACH DATABASE ? AS direct", (uri(direct),))
        counts = {}
        for keys, query in [
            ("bench_addresses", """SELECT tile_data FROM {}.tiles
                                   WHERE zoom_level=? AND tile_column=? AND tile_row=?"""),
            ("bench_sources", "SELECT ids FROM {}.reroute_sources WHERE tile=?"),
        ]:
            count = 0
            for key in db.execute(f"SELECT * FROM main.{keys} UNION SELECT * FROM direct.{keys}"):
                left, right = (db.execute(query.format(schema), key).fetchone()
                               for schema in ("main", "direct"))
                if left != right:
                    raise ValueError(f"{keys} mismatch at {key}")
                count += 1
            counts[keys] = count
        # Both renders publish the exact same source revision.
        for table in ("metadata", "reroute_settings", "reroute_directory"):
            query = f"SELECT * FROM {{}}.{table} ORDER BY 1"
            if list(db.execute(query.format("main"))) != list(db.execute(query.format("direct"))):
                raise ValueError(f"{table} mismatch")
        return counts


def events(path):
    count = 0
    with gzip.open(path) as data:
        for _, element in ET.iterparse(data):
            if element.tag in ("node", "way", "relation"):
                count += 1
            element.clear()
    return count


def size(directory):
    return sum(p.stat().st_size for p in directory.iterdir() if p.is_file())


def osm(binary, *args):
    out = subprocess.check_output([binary, "osm", *args])
    return json.loads(out)["result"]


def render(args, state, archive, seq, label=None):
    log = args.work / f"{label or seq}.log"
    stats = args.work / f"{label or seq}.time"
    with log.open("w") as out:
        subprocess.run([
            "/usr/bin/time", "-f", "%M %I %O", "-o", stats,
            args.bin, "tile", "update", "--osm", args.base, "--index", args.base / "base.idx",
            "--source-store", state, "--sequence", str(seq), "--streets", "--indoor",
            "--nodes", "packed", "--sort-budget", str(args.sort_mib), "-o", archive,
        ], check=True, stdout=out, stderr=subprocess.STDOUT, env={**os.environ, "RUST_LOG": "info"})
    rss, inputs, outputs = map(int, stats.read_text().split())
    text = log.read_text()
    update = next((line for line in text.splitlines() if "indexed tile update" in line), "")
    fields = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", update)}
    unchanged = "unchanged overlay, no source block reads" in text
    if unchanged:
        fields = dict(tiles=0, changed=0, blocks=0, bytes=0, posting_bytes=0)
    if "changed" not in fields:
        raise RuntimeError(f"No indexed update measurements in {log}")
    return dict(unchanged=unchanged, rss_kib=rss, input_bytes=inputs * 512,
                output_bytes=outputs * 512, **fields)


def verify(args, state, archive, seq):
    # Keep these checks out of the measured interval.
    retry = render(args, state, archive, seq, "retry")
    if not retry["unchanged"]:
        raise ValueError("the final sequence did work on retry")
    direct = args.work / "direct.mbtiles"
    clone(args.archive, direct)
    render(args, state, direct, seq, "direct")
    print(json.dumps(dict(verified=seq, **compare(archive, direct))), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "state", "archive", "work"):
        parser.add_argument(name, type=Path)
    parser.add_argument("changes", nargs="+", type=Path)
    parser.add_argument("--bin", default="target/release/reroute")
    parser.add_argument("--sort-mib", type=int, default=1536)
    parser.add_argument("--interval", type=float, default=60,
                        help="seconds between arrivals, or zero to drain a backlog")
    parser.add_argument("--verify", action="store_true",
                        help="retry and compare the final archive with one cumulative update")
    args = parser.parse_args()
    if not math.isfinite(args.interval) or args.interval < 0:
        parser.error("interval must be finite and nonnegative")
    if args.work.resolve().is_relative_to(args.state.resolve()):
        parser.error("work directory must be outside the source store")
    args.work.mkdir()
    state = args.work / "state"
    archive = args.work / "live.mbtiles"
    shutil.copytree(args.state, state)
    initial = osm(args.bin, "status", state)
    start = initial["current"]["sequence"]
    for consumer in initial["consumers"]:
        osm(args.bin, "release", state, consumer)
    inputs = []
    for seq, path in enumerate(args.changes, start + 1):
        if int(path.name.split(".")[0]) != seq:
            parser.error(f"expected minute {seq}, got {path}")
        inputs.append((seq, path, events(path)))
    clone(args.archive, archive)
    if not render(args, state, archive, start, "initial")["unchanged"]:
        parser.error("the source and archive must start at the same revision")
    osm(args.bin, "checkpoint", state, "tiles", str(start))
    before = archive.stat().st_size
    print(json.dumps(dict(start=start, archive_bytes=before, state_bytes=size(state))), flush=True)
    origin = time.monotonic()
    for i, (seq, path, count) in enumerate(inputs):
        due = origin + i * args.interval
        time.sleep(max(0, due - time.monotonic()))
        began = time.monotonic()
        result = osm(args.bin, "apply", state, path, "--source", initial["source"],
                     "--sequence", str(seq))
        if result["current"]["sequence"] != seq:
            raise RuntimeError("incorrect source revision")
        applied = time.monotonic()
        stats = render(args, state, archive, seq)
        rendered = time.monotonic()
        ack = osm(args.bin, "checkpoint", state, "tiles", str(seq))
        end = time.monotonic()
        if ack["consumers"]["tiles"] != seq:
            raise RuntimeError("incorrect consumer checkpoint")
        row = dict(sequence=seq, events=count, seconds=round(end - began, 3),
                   apply_s=round(applied - began, 3), render_s=round(rendered - applied, 3),
                   wait_s=round(began - due, 3), lag_s=round(max(0, end - due - args.interval), 3),
                   archive_delta=archive.stat().st_size - before, state_bytes=size(state),
                   runs=len(ack["current"]["runs"]), **stats)
        print(json.dumps(row), flush=True)
    if args.verify:
        verify(args, state, archive, inputs[-1][0])


if __name__ == "__main__":
    main()
