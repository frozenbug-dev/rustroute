#!/usr/bin/env python3
"""Two delivery vans in Monaco: rustroute stop matrix → OR-Tools VRPTW → replayed legs.

    mise run example:ortools
    # or: uv run --no-project --python 3.13 --with ortools==9.15.6755 \
    #       python examples/ortools/vrp.py data/out/monaco.rr

1. Ask `rustroute matrix` for car durations between all stops (one frozen snapshot).
2. Drop stops the network cannot serve (`no_snap`, or unreachable to/from the depot)
   instead of pretending they are close. Forbid every individually unreachable pair in
   the solver's successor domain; a large cost alone could still be chosen.
3. Solve with time windows and service time (counted once, at the departing stop).
4. Replay every selected leg with `rustroute route` and check durations, arrival times
   and windows independently of the solver. Write the legs as GeoJSON for the viewer.
"""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from ortools.constraint_solver import pywrapcp, routing_enums_pb2

ROOT = Path(__file__).resolve().parent.parent.parent
BIN = ROOT / "target/release/rustroute"
SERVICE_MS = 120_000
VEHICLES = 2

# id, lon, lat, earliest s, latest s (from shift start)
STOPS = [
    ("depot", 7.4212, 43.7379, 0, 3600),
    ("casino", 7.4281, 43.7412, 0, 600),
    ("port-hercule", 7.4236, 43.7351, 300, 1200),
    ("palace", 7.4203, 43.7312, 0, 600),
    ("oceanographic", 7.4255, 43.7307, 600, 1500),
    ("princesse-grace", 7.4310, 43.7425, 600, 1800),
    ("fontvieille", 7.4167, 43.7291, 900, 2400),
    ("moneghetti", 7.4155, 43.7360, 300, 1500),
    ("jardin-exotique", 7.4122, 43.7317, 1200, 3300),  # its only junction lets cars leave but not enter: unreachable from the depot
    ("open-sea", 7.4500, 43.7200, 0, 3600),  # no road within 100 m: never served
]


def rustroute(*args):
    out = subprocess.run([BIN, *map(str, args)], capture_output=True)
    body = json.loads(out.stdout) if out.stdout else {}
    if out.returncode != 0:
        raise RuntimeError(body.get("error", out.stderr.decode()))
    return body


def main(graph):
    with tempfile.TemporaryDirectory() as tmp:
        req = Path(tmp) / "stops.json"
        req.write_text(json.dumps({
            "schema": 1, "mode": "car", "stop_behavior": "reset_at_service",
            "stops": [{"id": s[0], "location": [s[1], s[2]]} for s in STOPS]}))
        m = rustroute("matrix", graph, "--request", req)
    status, duration = m["status"], m["duration_ms"]

    served = [0] + [i for i in range(1, len(STOPS))
                    if status[0][i] == "ok" and status[i][0] == "ok"]
    for i in set(range(len(STOPS))) - set(served):
        print(f"skipping {STOPS[i][0]}: depot→stop {status[0][i]}, stop→depot {status[i][0]}")

    manager = pywrapcp.RoutingIndexManager(len(served), VEHICLES, 0)
    routing = pywrapcp.RoutingModel(manager)
    horizon = max(s[4] for s in STOPS) * 1000

    def travel(a, b):
        i, j = served[manager.IndexToNode(a)], served[manager.IndexToNode(b)]
        # Defined and bounded even for forbidden pairs; the domain removal below enforces them.
        cost = duration[i][j] if status[i][j] == "ok" else horizon
        return cost + (SERVICE_MS if i != 0 else 0)

    transit = routing.RegisterTransitCallback(travel)
    routing.SetArcCostEvaluatorOfAllVehicles(transit)
    routing.AddDimension(transit, horizon, horizon, False, "time")
    time = routing.GetDimensionOrDie("time")
    for node, stop in enumerate(served):
        _, _, _, lo, hi = STOPS[stop]
        if node == 0:
            for v in range(VEHICLES):
                time.CumulVar(routing.Start(v)).SetRange(lo * 1000, hi * 1000)
                time.CumulVar(routing.End(v)).SetRange(lo * 1000, hi * 1000)
        else:
            time.CumulVar(manager.NodeToIndex(node)).SetRange(lo * 1000, hi * 1000)
    # Forbid unreachable pairs for every internal index, keeping solver self-loops.
    indices = list(range(routing.Size())) + [routing.End(v) for v in range(VEHICLES)]
    forbidden = 0
    for a in range(routing.Size()):
        for b in indices:
            i, j = served[manager.IndexToNode(a)], served[manager.IndexToNode(b)]
            if a != b and i != j and status[i][j] != "ok":
                routing.NextVar(a).RemoveValue(b)
                forbidden += 1
    print(f"{len(served) - 1} stops, {VEHICLES} vans, {forbidden} forbidden index pairs")

    params = pywrapcp.DefaultRoutingSearchParameters()
    params.first_solution_strategy = routing_enums_pb2.FirstSolutionStrategy.PATH_CHEAPEST_ARC
    params.local_search_metaheuristic = routing_enums_pb2.LocalSearchMetaheuristic.GUIDED_LOCAL_SEARCH
    params.time_limit.FromSeconds(3)
    solution = routing.SolveWithParameters(params)
    if not solution:
        sys.exit("infeasible: no schedule satisfies the windows")

    features, total = [], 0
    for v in range(VEHICLES):
        index, clock, order = routing.Start(v), 0, []
        while not routing.IsEnd(index):
            nxt = solution.Value(routing.NextVar(index))
            i, j = served[manager.IndexToNode(index)], served[manager.IndexToNode(nxt)]
            order.append(STOPS[i][0])
            if i != j:
                leg = rustroute("route", graph, "--mode", "car",
                                "--from", f"{STOPS[i][1]},{STOPS[i][2]}",
                                "--to", f"{STOPS[j][1]},{STOPS[j][2]}")
                # Replay: the routed leg must cost exactly what the solver was told.
                assert leg["duration_ms"] == duration[i][j], (STOPS[i][0], STOPS[j][0])
                clock += SERVICE_MS if i != 0 else 0
                clock += leg["duration_ms"]
                lo, hi = STOPS[j][3] * 1000, STOPS[j][4] * 1000
                clock = max(clock, lo)  # wait for the window to open
                assert clock <= hi, f"late at {STOPS[j][0]}"
                total += leg["duration_ms"]
                features.append({
                    "type": "Feature", "geometry": leg["geometry"],
                    "properties": {"vehicle": v, "from": STOPS[i][0], "to": STOPS[j][0],
                                   "duration_ms": leg["duration_ms"], "arrive_s": clock // 1000}})
            index = nxt
        order.append(STOPS[0][0])
        print(f"van {v}: {' → '.join(order)}  (back at {clock / 60000:.1f} min)")
    for i in served[1:]:
        features.append({"type": "Feature", "geometry": {"type": "Point", "coordinates": [STOPS[i][1], STOPS[i][2]]},
                         "properties": {"stop": STOPS[i][0]}})
    features.append({"type": "Feature", "geometry": {"type": "Point", "coordinates": [STOPS[0][1], STOPS[0][2]]},
                     "properties": {"stop": "depot", "depot": True}})
    out = ROOT / "data/out/ortools-vrp.geojson"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"type": "FeatureCollection", "features": features}))
    print(f"replayed every leg: {total / 1000:.0f} s driving, all windows met → {out.relative_to(ROOT)}")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else ROOT / "data/out/monaco.rr")
