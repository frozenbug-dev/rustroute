#!/usr/bin/env python3
"""Cross-check the evaluated export against `rustroute matrix` on random vertex pairs.

    python3 bench/export_check.py GRAPH.rr [--pairs 300] [--seed 1]

For each mode: export the evaluated graph, run the independent Python Dijkstra from
examples/export/shortest.py, and compare reachability and (weight, duration, distance)
with the router's matrix for the same vertices snapped at radius 0.
"""

import argparse
import csv
import json
import random
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "examples/export"))
from shortest import Evaluated  # noqa: E402

BIN = ROOT / "target/release/rustroute"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("graph")
    ap.add_argument("--pairs", type=int, default=300)
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        base = tmp / "base"
        subprocess.run([BIN, "export", args.graph, "--view", "base", "-o", base], check=True, capture_output=True)
        with open(base / "vertices.csv", newline="") as f:
            vertices = [(int(r["lat_e7"]), int(r["lon_e7"])) for r in csv.DictReader(f)]
        rng = random.Random(args.seed)
        picks = rng.sample(range(len(vertices)), min(len(vertices), 2 * int(args.pairs ** 0.5) + 2))
        sources, targets = picks[: len(picks) // 2], picks[len(picks) // 2 :]
        for mode in ["car", "bike", "walk"]:
            out = tmp / mode
            subprocess.run([BIN, "export", args.graph, "--view", "evaluated", "--mode", mode, "-o", out],
                           check=True, capture_output=True)
            ev = Evaluated(out)
            stops = [{"id": str(v), "location": [vertices[v][1] / 1e7, vertices[v][0] / 1e7]} for v in picks]
            req = tmp / "stops.json"
            n = len(sources)
            req.write_text(json.dumps({
                "schema": 1, "mode": mode, "stops": stops, "radius_m": 0,
                "sources": list(range(n)), "destinations": list(range(n, len(picks))),
                "stop_behavior": "reset_at_service"}))
            m = json.loads(subprocess.run([BIN, "matrix", args.graph, "--request", req],
                                          check=True, capture_output=True).stdout)
            checked = reachable = 0
            for i, s in enumerate(sources):
                for j, t in enumerate(targets):
                    status = m["status"][i][j]
                    if status == "no_snap":
                        continue
                    cost, _ = ev.shortest(s, t)
                    want = None if cost is None else list(cost)
                    got = None if status == "unreachable" else [
                        m["weight"][i][j], m["duration_ms"][i][j], m["distance_mm"][i][j]]
                    assert want == got, f"{mode} {s}->{t}: export {want} router {got}"
                    checked += 1
                    reachable += want is not None
            print(f"{mode}: {checked} pairs agree ({reachable} reachable), "
                  f"{len(ev.head)} states")


if __name__ == "__main__":
    main()
