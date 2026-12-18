#!/usr/bin/env python3
"""Independent shortest paths over an evaluated rustroute export, using only csv and heapq.

    python3 examples/export/shortest.py EXPORT_DIR FROM_VERTEX TO_VERTEX

Prints the weight, duration, distance and the OSM ways of the least-weight legal path.
"""

import csv
import heapq
import json
import sys
from pathlib import Path


class Evaluated:
    def __init__(self, directory):
        directory = Path(directory)
        manifest = json.loads((directory / "manifest.json").read_text())
        assert manifest["view"] == "evaluated" and manifest["schema"] == 1, manifest
        self.head = {}
        self.arc = {}
        with open(directory / "states.csv", newline="") as f:
            for row in csv.DictReader(f):
                s = int(row["state"])
                self.head[s] = int(row["head_vertex"])
                self.arc[s] = int(row["arc"])
        self.initial = {}
        self.next = {}
        with open(directory / "transitions.csv", newline="") as f:
            for row in csv.DictReader(f):
                edge = (int(row["to_state"]), int(row["weight"]), int(row["duration_ms"]),
                        int(row["length_mm"]), int(row["way"]))
                if row["from_state"] == "":
                    self.initial.setdefault(int(row["from_vertex"]), []).append(edge)
                else:
                    self.next.setdefault(int(row["from_state"]), []).append(edge)

    def shortest(self, source, target):
        """Least (weight, duration, distance), like the router's tie order."""
        if source == target:
            return (0, 0, 0), []
        heap = [((w, ms, mm), s, None, way) for s, w, ms, mm, way in self.initial.get(source, [])]
        heapq.heapify(heap)
        parent = {}
        while heap:
            cost, s, prev, way = heapq.heappop(heap)
            if s in parent:
                continue
            parent[s] = (prev, way)
            if self.head[s] == target:
                ways = []
                while s is not None:
                    prev, way = parent[s]
                    ways.append(way)
                    s = prev
                return cost, ways[::-1]
            for t, w, ms, mm, nway in self.next.get(s, []):
                if t not in parent:
                    heapq.heappush(heap, ((cost[0] + w, cost[1] + ms, cost[2] + mm), t, s, nway))
        return None, []


if __name__ == "__main__":
    graph = Evaluated(sys.argv[1])
    cost, ways = graph.shortest(int(sys.argv[2]), int(sys.argv[3]))
    if cost is None:
        print("unreachable")
    else:
        print(json.dumps({"weight": cost[0], "duration_ms": cost[1], "distance_mm": cost[2], "ways": ways}))
