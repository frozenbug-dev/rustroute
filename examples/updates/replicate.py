#!/usr/bin/env python3
"""Publish whole batches of OSM minutes to a shared graph store and live MBTiles."""
import argparse
import fcntl
from http.client import IncompleteRead
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError

from catch_up import Feed


def check_archive(archive):
    if not archive.is_file() or archive.is_symlink():
        raise ValueError("use a regular, initialized MBTiles file")
    for suffix in ("-wal", "-shm", "-journal"):
        if Path(str(archive) + suffix).exists():
            raise ValueError(f"unexpected sidecar {archive}{suffix}, stop other writers")


def publish_tiles(args, sequence):
    # Keep the published file immutable for readers during the transaction.
    # Refuse a full archive copy or an incomplete SQLite snapshot.
    archive = args.archive
    bounds = [f"--bounds={args.bounds}"] if args.bounds else []
    with tempfile.TemporaryDirectory(dir=archive.parent, prefix=".reroute-") as work:
        candidate = Path(work) / archive.name
        subprocess.run(["cp", "--reflink=always", "--preserve=mode", "--", archive, candidate],
                       check=True)
        subprocess.run([
            args.bin, "tile", "update", "--osm", args.base, "--index", args.index,
            "--source-store", args.state, "--sequence", str(sequence),
            "--streets", "--indoor", "--nodes", "packed", "--sort-budget", str(args.sort_mib),
            *bounds, "-o", candidate,
        ], check=True)
        check_archive(candidate)
        with candidate.open("rb") as f:
            os.fsync(f.fileno())
        os.replace(candidate, archive)
        parent = os.open(archive.parent, os.O_DIRECTORY)
        try:
            os.fsync(parent)
        finally:
            os.close(parent)
    if args.after_tiles:
        # Hooks must be idempotent. A failed hook leaves the tile checkpoint behind.
        subprocess.run([args.after_tiles, archive, str(sequence)], check=True, stdout=sys.stderr)


def replicate(args, feed):
    """Advance once, or finish whichever consumer was interrupted last time."""
    def osm(command, *extra):
        return json.loads(subprocess.check_output(
            [args.bin, "osm", command, args.state, *extra]))["result"]

    graph = [args.bin, "graph", "--store", args.graphs]
    start = time.monotonic()
    check_archive(args.archive)
    state = osm("status")
    active = json.loads(subprocess.check_output([*graph, "status"]))["active"]
    if (args.source != state["source"] or args.source != active["source"]
            or state["base"] != active["base"]):
        raise ValueError("source and base must match both stores")
    current = state["current"]["sequence"]
    previous = (state["previous"] or {}).get("sequence")
    checkpoints = state["consumers"]
    if not {"routing", "tiles"} <= checkpoints.keys():
        raise ValueError("register routing and tiles checkpoints before starting replication")
    if (active["sequence"] not in (current, previous) or active["sequence"] is None
            or checkpoints["routing"] > active["sequence"]):
        raise ValueError("graph is out of sync with retained source checkpoints")
    if active["sequence"] == current and active["batch"] != state["current"]["digest"]:
        raise ValueError("graph and source have different changes at the same sequence")

    pending = any(checkpoints[name] != current for name in ("routing", "tiles"))
    # Always finish an interrupted batch before looking for the next window,
    # even if the configured batch size changed between runs.
    target = current if pending else current + args.minutes
    with tempfile.TemporaryDirectory(dir=args.state) as tmp:
        if active["sequence"] < target:
            head, end_time = feed.state("state.txt")
            if head < current:
                raise ValueError("feed is behind the source store")
            if head < target:
                return False
            changes = list(feed.changes(active["sequence"] + 1, target, end_time, tmp))
            source = ["--source", args.source, "--sequence", str(target)]
            downloaded = time.monotonic()
            osm("apply", *changes, *source)
            applied = time.monotonic()
            subprocess.run([*graph, "update", *changes, *source, "--base", args.base,
                            "--index", args.index, "--source-store", args.state,
                            "--sort-mib", str(args.sort_mib)], check=True, stdout=subprocess.DEVNULL)
        else:
            downloaded = applied = time.monotonic()
        if checkpoints["routing"] != target:
            osm("checkpoint", "routing", str(target))
    routed = time.monotonic()
    if checkpoints["tiles"] != target:
        publish_tiles(args, target)
        osm("checkpoint", "tiles", str(target))
    end = time.monotonic()
    print(json.dumps(dict(sequence=target, resumed=pending, seconds=round(end - start, 3),
                          fetch_s=round(downloaded - start, 3), apply_s=round(applied - downloaded, 3),
                          graph_s=round(routed - applied, 3), tiles_s=round(end - routed, 3))), flush=True)
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "state", "graphs", "archive"):
        parser.add_argument(name, type=Path)
    parser.add_argument("feed", help="HTTPS or file:// root of the numbered minute feed")
    parser.add_argument("--source", help="source label if different from the feed URL")
    parser.add_argument("--index", type=Path, help="defaults to BASE/base.idx")
    parser.add_argument("--bounds", help="use the same bounds as the initial tile update")
    parser.add_argument("--bin", default="target/release/reroute")
    parser.add_argument("--minutes", type=int, default=15, help="minute files per batch")
    parser.add_argument("--sort-mib", type=int, default=1024)
    parser.add_argument("--after-tiles", help="executable to run with ARCHIVE SEQUENCE before acknowledging tiles")
    parser.add_argument("--follow", action="store_true", help="drain backlogs and wait for complete batches")
    args = parser.parse_args()
    if args.minutes < 1 or args.sort_mib < 1:
        parser.error("--minutes and --sort-mib must be positive")
    args.index = args.index or args.base / "base.idx"
    args.source = args.source or args.feed
    try:
        feed = Feed(args.feed)
    except ValueError as error:
        parser.error(str(error))
    with (args.state / "replicate.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        while True:
            try:
                advanced = replicate(args, feed)
            except (URLError, TimeoutError, IncompleteRead, ConnectionError) as error:
                # Retry transient download failures while following a live mirror.
                if not args.follow or (isinstance(error, HTTPError)
                                       and error.code < 500 and error.code not in (408, 429)):
                    raise
                print(f"Feed unavailable, retrying in 30 seconds ({error})", file=sys.stderr)
                advanced = False
            if not args.follow:
                break
            if not advanced:
                time.sleep(30)


if __name__ == "__main__":
    main()
