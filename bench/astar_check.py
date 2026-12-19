#!/usr/bin/env python3
"""Check that A* and Dijkstra return identical costs on random pairs, and compare work.

    python3 bench/astar_check.py data/out/romania.rr [--pairs 20] [--seed 1]
    python3 bench/astar_check.py data/out/monaco.rr --box 7.409,43.725,7.439,43.751
"""
import argparse
import json
import random
import subprocess
import sys

# Local boxes plus a few long trips, as (west, south, east, north).
BOXES = {
    "bucharest": (26.00, 44.38, 26.18, 44.50),
    "cluj": (23.55, 46.74, 23.65, 46.80),
}
# Long trips run between city centres, jittered a little.
CITIES = [(26.10, 44.43), (23.59, 46.77), (25.59, 45.65), (27.59, 47.16), (21.23, 45.75),
          (28.63, 44.18), (24.13, 45.79), (26.92, 46.57)]


def route(binary, graph, a, b, mode, search):
    out = subprocess.run([binary, "route", graph, "--from", a, "--to", b, "--mode", mode,
                          "--connected", "--radius-m", "300", "--search", search],
                         capture_output=True, text=True)
    body = json.loads(out.stdout or "{}")
    if "error" in body:
        return body["error"]["code"], None
    return (body["weight"], body["duration_ms"], body["distance_mm"]), body["settled"]


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("graph")
    p.add_argument("--pairs", type=int, default=20)
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--bin", default="target/release/rustroute")
    p.add_argument("--box", help="west,south,east,north: random pairs in this box only")
    args = p.parse_args()
    if args.box:
        BOXES.clear()
        BOXES["box"] = tuple(float(v) for v in args.box.split(","))
    rng = random.Random(args.seed)
    failures, ratios = 0, []
    for i in range(args.pairs):
        if i % 3 == 2 and not args.box:
            box, mode = "romania", "car"
            (x1, y1), (x2, y2) = rng.sample(CITIES, 2)
            j = lambda v: v + rng.uniform(-0.01, 0.01)
            a, b = f"{j(x1):.5f},{j(y1):.5f}", f"{j(x2):.5f},{j(y2):.5f}"
        else:
            box = list(BOXES)[i % len(BOXES)]
            mode = rng.choice(["car", "bike", "walk"])
            w, s, e, n = BOXES[box]
            pt = lambda: f"{rng.uniform(w, e):.5f},{rng.uniform(s, n):.5f}"
            a, b = pt(), pt()
        d_cost, d_settled = route(args.bin, args.graph, a, b, mode, "dijkstra")
        a_cost, a_settled = route(args.bin, args.graph, a, b, mode, "astar")
        ok = d_cost == a_cost
        failures += not ok
        if d_settled and a_settled:
            ratios.append(a_settled / d_settled)
        print(f"{box:9} {mode:4} {'ok ' if ok else 'BAD'} dijkstra {d_settled} astar {a_settled} {d_cost}")
    if ratios:
        ratios.sort()
        print(f"settled ratio median {ratios[len(ratios) // 2]:.3f}, worst {ratios[-1]:.3f}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
