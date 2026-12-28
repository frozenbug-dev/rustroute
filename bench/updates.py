#!/usr/bin/env python3
"""Replay local, contiguous, sequence-numbered .osc.gz files on a disposable volume.

Example: python3 bench/updates.py data/in/romania.osm.pbf data/out/romania.rr /mnt/test /changes/000001.osc.gz /changes/000002.osc.gz
"""
import argparse
import json
import pathlib
import shutil
import subprocess
import tempfile
import time


def process_sample(pid):
    # Free space can lag behind allocation on copy-on-write filesystems. Count scratch
    # descriptors separately, including files unlinked while the mapping is still live.
    proc = pathlib.Path("/proc") / str(pid)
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


def measure(command, volume):
    # Volume deltas include scratch files that have no name and count reflinked pages once.
    # Run on a quiet, dedicated filesystem. Short peaks between samples may be missed.
    free = shutil.disk_usage(volume).free
    minimum = free
    start = time.monotonic()
    sampled = {}
    with tempfile.TemporaryFile() as output:
        with subprocess.Popen(command, stdout=output) as child:
            while child.poll() is None:
                minimum = min(minimum, shutil.disk_usage(volume).free)
                sample = process_sample(child.pid)
                if sample is not None:
                    for key, value in zip(("write_bytes", "peak_rss_bytes", "peak_unlinked_bytes"), sample):
                        sampled[key] = max(sampled.get(key, 0), value)
                time.sleep(0.02)
            if child.returncode:
                raise subprocess.CalledProcessError(child.returncode, command)
        elapsed = time.monotonic() - start
        output.seek(0)
        active = json.load(output)["active"]
    end = shutil.disk_usage(volume).free
    return dict(seconds=round(elapsed, 3), sequence=active["sequence"],
                peak_extra_bytes=free - min(minimum, end), net_bytes=free - end, **sampled)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=pathlib.Path)
    parser.add_argument("graph", type=pathlib.Path)
    parser.add_argument("volume", type=pathlib.Path)
    parser.add_argument("changes", nargs="+", type=pathlib.Path)
    parser.add_argument("--bin", default="target/release/rustroute")
    lookup = parser.add_mutually_exclusive_group()
    lookup.add_argument("--scan", action="store_true", help="scan the base for every update")
    lookup.add_argument("--index", type=pathlib.Path, help="reroute-engine index for the base")
    args = parser.parse_args()
    extra = ["--index", args.index] if args.index else (["--scan"] if args.scan else [])
    sequences = [int(p.name.split(".")[0]) for p in args.changes]
    if sequences[0] < 1 or sequences != list(range(sequences[0], sequences[0] + len(sequences))):
        parser.error("provide consecutive numbered files starting at a positive sequence")
    with tempfile.TemporaryDirectory(dir=args.volume) as tmp:
        store = pathlib.Path(tmp)
        cmd = [args.bin, "graph", "--store", store]
        initial = [*cmd, "publish", args.graph, "--source", "replay",
                   "--sequence", str(sequences[0] - 1)]
        print(json.dumps(dict(base_bytes=args.base.stat().st_size,
                              graph_bytes=args.graph.stat().st_size,
                              index_bytes=args.index.stat().st_size if args.index else 0,
                              bootstrap=measure(initial, store))), flush=True)
        for seq, change in zip(sequences, args.changes):
            stats = measure([*cmd, "update", change, "--source", "replay",
                             "--sequence", str(seq), "--base", args.base, *extra], store)
            stats.update(managed_index_bytes=sum(p.stat().st_size for p in store.glob("source-*.idx")),
                         change_bytes=change.stat().st_size,
                         journal_bytes=sum(p.stat().st_size for p in store.glob("*.json.gz")),
                         logical_graph_bytes=sum(p.stat().st_size for p in store.glob("*.rr")))
            print(json.dumps(stats), flush=True)


if __name__ == "__main__":
    main()
