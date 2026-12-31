#!/usr/bin/env python3
"""Compare full builds from the same extract against an earlier engine or standalone releases."""
import argparse
from contextlib import closing
import hashlib
from itertools import zip_longest
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import time


def process_sample(pid):
    # Free space can lag behind allocation on copy-on-write filesystems. Count scratch
    # descriptors separately, including files unlinked while the mapping is still live.
    proc = Path("/proc") / str(pid)
    try:
        counters = dict(line.split(":", 1) for line in (proc / "io").read_text().splitlines())
        status = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines())
        scratch = {}
        for fd in (proc / "fd").iterdir():
            try:
                st = fd.stat()
                if st.st_nlink == 0:
                    scratch[st.st_dev, st.st_ino] = st.st_blocks * 512
            except FileNotFoundError:
                continue
        return (int(counters["write_bytes"]), int(status["VmHWM"].split()[0]) * 1024,
                sum(scratch.values()))
    except (OSError, KeyError):
        return None


def named_bytes(directory):
    total = 0
    for root, _, files in os.walk(directory):
        for name in files:
            try:
                total += (Path(root) / name).stat().st_size
            except FileNotFoundError:
                pass  # The last reader finished since the directory listing.
    return total


def build(command, output, isolated=False):
    free = shutil.disk_usage(output.parent).free
    minimum = free
    start = time.monotonic()
    rss = unlinked = written = named = 0
    log_path = Path(str(output.parent if isolated else output) + ".log")
    with log_path.open("wb") as log:
        with subprocess.Popen([*command, "-o", output], stdout=log, stderr=subprocess.STDOUT) as child:
            while child.poll() is None:
                minimum = min(minimum, shutil.disk_usage(output.parent).free)
                sample = process_sample(child.pid)
                if sample:
                    writes, peak, scratch = sample
                    rss = max(rss, peak)
                    written = max(written, writes)
                    unlinked = max(unlinked, scratch)
                if isolated:
                    named = max(named, named_bytes(output.parent))
                time.sleep(0.04 if isolated else 0.1)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, command)
    print(json.dumps(dict(output=str(output), seconds=round(time.monotonic() - start, 3),
                          bytes=output.stat().st_size, sampled_rss=rss, sampled_writes=written,
                          sampled_unlinked=unlinked,
                          sampled_named=max(named, output.stat().st_size) if isolated else None,
                          volume_growth=max(free - minimum, 0))), flush=True)


def compare_mbtiles(reference, candidate):
    # The SQLite page layout can differ. The public view must return the same
    # compressed bytes for every coordinate, with the same archive metadata.
    def reader(path):
        return closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True))

    def tiles(db):
        return db.execute("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles ORDER BY 1,2,3")

    with reader(reference) as old, reader(candidate) as new:
        if new.execute("PRAGMA quick_check").fetchone() != ("ok",):
            raise ValueError(f"{candidate}: SQLite integrity check failed")
        if dict(old.execute("SELECT * FROM metadata")) != dict(new.execute("SELECT * FROM metadata")):
            raise ValueError(f"{candidate}: metadata differs")
        count = 0
        for a, b in zip_longest(tiles(old), tiles(new)):
            if a != b:
                raise ValueError(f"{candidate}: different tiles at {a and a[:3]} / {b and b[:3]}")
            count += 1
        print(json.dumps(dict(output=str(candidate), identical_tiles=count)), flush=True)


def compare_engines(args):
    budget = str(args.sort_mib)
    tiles = ["tile", "build", "--osm", args.pbf, "--nodes", "packed", "--sort-budget", budget]
    jobs = {
        "base": tiles,
        "indoor": [*tiles, "--indoor-only"],
        "streets": [*tiles, "--streets-only"],
        "combined": [*tiles, "--streets", "--indoor"],
        "graph": ["build", args.pbf, "--sort-mib", budget],
    }
    for name, flags in jobs.items():
        outputs = []
        for label, binary in [("reference", args.previous), ("candidate", args.reroute)]:
            directory = args.output / f"{label}-{name}"
            directory.mkdir()
            output = directory / (name + (".rr" if name == "graph" else ".mbtiles"))
            build([binary, *flags, "--tmp-dir", directory], output, isolated=True)
            outputs.append(output)
        reference, candidate = outputs
        if name == "graph":
            subprocess.run(["cmp", reference, candidate], check=True)
            print(json.dumps(dict(identical=str(candidate))), flush=True)
        else:
            compare_mbtiles(reference, candidate)
        reference.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pbf", type=Path)
    parser.add_argument("output", type=Path, help="new directory for logs and candidate outputs")
    parser.add_argument("--previous", help="previous reroute binary for all four MBTiles layouts and RR")
    parser.add_argument("--rustroute", help="standalone routing binary")
    parser.add_argument("--rustile", help="standalone tile binary")
    parser.add_argument("--reroute", default="target/release/reroute")
    parser.add_argument("--sort-mib", type=int, default=512)
    parser.add_argument("--streets", action="store_true", help="also check a street-layer archive")
    args = parser.parse_args()
    if args.previous:
        if args.rustroute or args.rustile or args.streets:
            parser.error("--previous includes streets and replaces the standalone binary options")
    elif not (args.rustroute and args.rustile):
        parser.error("provide --previous or both --rustroute and --rustile")
    args.output.mkdir(parents=True)
    if args.previous:
        return compare_engines(args)
    budget = str(args.sort_mib)
    graph = ["build", args.pbf, "--sort-mib", budget]
    tiles = ["build", "--osm", args.pbf, "--sort-budget", budget]
    jobs = [("rr", args.rustroute, "graph", graph), ("pmtiles", args.rustile, "tile", tiles)]
    if args.streets:
        jobs.append(("streets.pmtiles", args.rustile, "tile", [*tiles, "--streets"]))
    for suffix, old, command, flags in jobs:
        reference = args.output / ("reference." + suffix)
        candidate = args.output / ("candidate." + suffix)
        build([old, *flags], reference)
        build([args.reroute, command, *flags], candidate)
        subprocess.run(["cmp", reference, candidate], check=True)
        with candidate.open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        print(json.dumps(dict(identical=suffix, sha256=digest)), flush=True)
        reference.unlink()


if __name__ == "__main__":
    main()
