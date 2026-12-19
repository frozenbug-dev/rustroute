"""Measure release CLI processes on a local PBF. No downloads or Python dependencies."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time


# Pinned local OpenStreetMap extracts, © OpenStreetMap contributors (ODbL).
# Counts are way/relation tag presence, independent of routing policy.
SURVEYS = {
    "fda6ccf669441e8a23fd95644ba571fab7ecc5ba7165bcd009ae5fb33853c54d":
        (3692, 1231, 532, 14, 0, 0, 126, 0, 5, 3, 45, 0, 0),
    "1954ad915d5b62887aeab26bb6144a708cbb22bed3f9c79f6636dec6ecccf286":
        (1088784, 693681, 226568, 5506, 494, 237, 20197, 3240, 375, 3092, 20779, 140, 214),
}
FIELDS = ("highways", "roads", "lanes", "turn_lanes", "change_lanes", "turn_and_change",
          "cycleway_tags", "cycleways", "oneway_bicycle", "conditional", "restrictions",
          "via_ways", "connectivity")


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as src:
        for chunk in iter(lambda: src.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def measure(name, *args, threads=4):
    # wait4 reports resource usage for this particular child, even if an earlier
    # process had a larger working set.
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        env = dict(os.environ, RAYON_NUM_THREADS=str(threads))
        with subprocess.Popen([binary, *args], env=env, stdout=output) as child:
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
        require(child.returncode == 0, f"{name} failed with status {child.returncode}")
        rss = usage.ru_maxrss / (1024 if sys.platform == "darwin" else 1)
        print(f"{name}  {time.monotonic() - start:.3f} s  {rss:.0f} KiB peak RSS  "
              f"{usage.ru_majflt} major faults", flush=True)
        output.seek(0)
        return json.load(output)


def run(args, work):
    sha = digest(args.input)
    print(platform.platform(), args.input, sha, flush=True)
    survey = measure("survey", "inspect", args.input, "--survey")
    print(survey, flush=True)
    if sha in SURVEYS:
        require(survey == dict(zip(FIELDS, SURVEYS[sha])), "pinned tag survey changed")
    else:
        print("Different extract revision, no pinned survey counts", flush=True)
    graph = work / "graph.rr"
    summary = measure("build", "build", args.input, "-o", graph, "--sort-mib", str(args.sort_mib))
    require(summary["source_sha256"] == sha, "source fingerprint mismatch")
    print(summary, graph.stat().st_size, "bytes", flush=True)
    require(measure("validate", "validate", graph) == summary, "reopen changed graph")
    if args.compare:
        other = work / "serial.rr"
        measure("serial build", "build", args.input, "-o", other, "--sort-mib", "256", threads=1)
        require(digest(graph) == digest(other), "graphs differ across threads or budgets")
    for mode in ("car", "bike", "walk"):
        trip = measure(mode, "route", graph, "--from", args.origin, "--to", args.destination,
                       "--mode", mode, "--connected")
        trace = trip["trace"]
        require(trace and sum(t["duration_ms"] for t in trace) == trip["duration_ms"],
                f"bad {mode} timing")
        require(sum(abs(t["end_mm"] - t["start_mm"]) for t in trace) == trip["distance_mm"],
                f"bad {mode} distance")
        # A bike's default weight adds its preference for cycle infrastructure, a
        # pedestrian's its preference for sidewalks.
        require(sum(t["weight"] for t in trace) == trip["weight"]
                and (trip["weight"] >= trip["duration_ms"] if mode != "car"
                     else trip["weight"] == trip["duration_ms"]),
                f"bad default {mode} weight")
        coords = trip["geometry"]["coordinates"]
        require([coords[0], coords[-1]] == [s["location"] for s in trip["snaps"]],
                f"bad {mode} endpoints")
        print(mode, trip["distance_mm"], "mm", trip["duration_ms"], "ms",
              trip["settled"], "states", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("origin", help="longitude,latitude")
    parser.add_argument("destination", help="longitude,latitude")
    parser.add_argument("--sort-mib", type=int, default=128)
    parser.add_argument("--compare", action="store_true")
    options = parser.parse_args()
    require(options.input.is_file(), f"Missing PBF extract: {options.input}")
    binary = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "release" / "rustroute"
    subprocess.run(["cargo", "build", "--release", "--locked"], check=True)
    Path("data/out").mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir="data/out") as directory:
        run(options, Path(directory))
