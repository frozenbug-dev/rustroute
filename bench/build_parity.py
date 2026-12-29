#!/usr/bin/env python3
"""Compare standalone rustroute and rustile releases with the unified CLI on a single extract."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import time

from updates import process_sample


def build(command, output):
    free = shutil.disk_usage(output.parent).free
    minimum = free
    start = time.monotonic()
    rss = unlinked = written = 0
    with output.with_suffix(output.suffix + ".log").open("wb") as log:
        with subprocess.Popen([*command, "-o", output], stdout=log, stderr=subprocess.STDOUT) as child:
            while child.poll() is None:
                minimum = min(minimum, shutil.disk_usage(output.parent).free)
                sample = process_sample(child.pid)
                if sample:
                    writes, peak, scratch = sample
                    rss = max(rss, peak)
                    written = max(written, writes)
                    unlinked = max(unlinked, scratch)
                time.sleep(0.1)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, command)
    print(json.dumps(dict(output=str(output), seconds=round(time.monotonic() - start, 3),
                          bytes=output.stat().st_size, sampled_rss=rss, sampled_writes=written,
                          sampled_unlinked=unlinked, volume_growth=max(free - minimum, 0))), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pbf", type=Path)
    parser.add_argument("output", type=Path, help="new directory for logs and candidate outputs")
    parser.add_argument("--rustroute", required=True)
    parser.add_argument("--rustile", required=True)
    parser.add_argument("--reroute", default="target/release/reroute")
    parser.add_argument("--sort-mib", type=int, default=512)
    parser.add_argument("--streets", action="store_true", help="also check a street-layer archive")
    args = parser.parse_args()
    args.output.mkdir(parents=True)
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
