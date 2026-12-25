#!/usr/bin/env python3
"""Benchmark a warm `rustroute serve`: routes by length, matrices, concurrency and memory.

    python3 bench/routing.py data/out/europe.rr -o data/out/bench/europe.json
    python3 bench/routing.py data/out/europe.rr --compare data/out/bench/europe.json

The requests depend only on the graph's area and the seed, so two runs ask the same questions.
`--compare` puts another run beside this one and fails if a cost differs: speed work must not
change a route's weight, duration or distance.
"""
import argparse
import concurrent.futures
import http.client
import json
import math
import os
import pathlib
import random
import socket
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request

ROMANIA = {
    "Bucharest": (26.10, 44.44), "Cluj": (23.60, 46.77), "Timisoara": (21.23, 45.75),
    "Iasi": (27.59, 47.16), "Constanta": (28.63, 44.18), "Craiova": (23.80, 44.32),
    "Brasov": (25.60, 45.65), "Galati": (28.03, 45.44), "Ploiesti": (26.02, 44.94),
    "Oradea": (21.93, 47.06), "Arad": (21.32, 46.18), "Pitesti": (24.87, 44.86),
    "Sibiu": (24.15, 45.79), "Bacau": (26.91, 46.57), "Suceava": (26.26, 47.65),
}
EUROPE = ROMANIA | {
    "Berlin": (13.40, 52.51), "Munich": (11.57, 48.14), "Hamburg": (9.99, 53.56),
    "Cologne": (6.95, 50.93), "Paris": (2.35, 48.86), "Lyon": (4.84, 45.75),
    "Marseille": (5.38, 43.30), "Madrid": (-3.70, 40.42), "Barcelona": (2.16, 41.39),
    "Lisbon": (-9.14, 38.73), "Rome": (12.49, 41.90), "Milan": (9.18, 45.47),
    "Vienna": (16.36, 48.19), "Budapest": (19.05, 47.50), "Prague": (14.43, 50.08),
    "Warsaw": (21.01, 52.23), "Krakow": (19.94, 50.06), "Sofia": (23.32, 42.69),
    "Athens": (23.73, 37.98), "Belgrade": (20.46, 44.81), "Zagreb": (15.97, 45.80),
    "Brussels": (4.36, 50.84), "Amsterdam": (4.89, 52.37), "Copenhagen": (12.56, 55.68),
    "Stockholm": (18.06, 59.33), "Zurich": (8.54, 47.37), "Vilnius": (25.28, 54.69),
}
PLANET = {
    "Berlin": (13.40, 52.51), "Madrid": (-3.70, 40.42), "Istanbul": (28.95, 41.02),
    "Moscow": (37.62, 55.75), "Yekaterinburg": (60.60, 56.84), "Novosibirsk": (82.93, 55.03),
    "Vladivostok": (131.89, 43.12), "Almaty": (76.93, 43.24), "Tehran": (51.40, 35.70),
    "Delhi": (77.21, 28.63), "Mumbai": (72.87, 19.08), "Bengaluru": (77.59, 12.97),
    "Bangkok": (100.52, 13.75), "Hanoi": (105.84, 21.02), "Beijing": (116.40, 39.91),
    "Shanghai": (121.47, 31.23), "Chengdu": (104.07, 30.66),
    "Cairo": (31.24, 30.05), "Nairobi": (36.82, -1.29), "Lagos": (3.38, 6.52),
    "Johannesburg": (28.05, -26.20), "Cape Town": (18.42, -33.92), "Casablanca": (-7.62, 33.59),
    "New York": (-73.98, 40.75), "Los Angeles": (-118.25, 34.05), "Chicago": (-87.64, 41.88),
    "Houston": (-95.37, 29.76), "Seattle": (-122.33, 47.61), "Toronto": (-79.38, 43.65),
    "Mexico City": (-99.13, 19.43), "Anchorage": (-149.89, 61.21), "Miami": (-80.20, 25.78),
    "Sao Paulo": (-46.63, -23.55), "Rio": (-43.20, -22.91), "Buenos Aires": (-58.38, -34.61),
    "Santiago": (-70.65, -33.44), "Lima": (-77.04, -12.05), "Bogota": (-74.08, 4.65),
    "Brasilia": (-47.88, -15.79), "Sydney": (151.21, -33.87), "Melbourne": (144.96, -37.81),
    "Perth": (115.86, -31.95), "Brisbane": (153.02, -27.47),
}
AREAS = {"romania": ROMANIA, "europe": EUROPE, "planet": PLANET}
# Straight-line distance in km between the two ends.
BANDS = [("2-5 km", 2, 5), ("20-40 km", 20, 40), ("80-150 km", 80, 150),
         ("250-400 km", 250, 400), ("500-800 km", 500, 800), ("1000-1500 km", 1000, 1500),
         ("2000-3500 km", 2000, 3500), ("5000-9000 km", 5000, 9000)]


def land(point):
    """The landmass a city is on: there is no road between two of them."""
    lon, lat = point
    if lon < -30:
        # The road from the north ends in Panama.
        return "North America" if lat > 7.5 else "South America"
    return "Australia" if lon > 110 and lat < -10 else "Old World"


def km(a, b):
    lon1, lat1, lon2, lat2 = map(math.radians, (*a, *b))
    h = math.sin((lat2 - lat1) / 2) ** 2 + math.cos(lat1) * math.cos(lat2) * math.sin((lon2 - lon1) / 2) ** 2
    return 12742 * math.asin(math.sqrt(h))


def near(rng, point, low, high):
    """A point `low` to `high` km from `point`, or None when the draw misses."""
    angle, distance = rng.uniform(0, math.tau), rng.uniform(low, high)
    lat = point[1] + distance / 111.2 * math.sin(angle)
    lon = point[0] + distance / 111.2 * math.cos(angle) / math.cos(math.radians(lat))
    return round(lon, 6), round(lat, 6)


def pairs(cities, low, high, count, rng):
    """Ends of a route: around one city when short, between two cities when long."""
    places = sorted(cities.values())
    if low < 80:
        found = []
        for _ in range(count):
            start = near(rng, rng.choice(places), 0, 3)
            found.append((start, near(rng, start, low, high)))
        return found
    options = [(a, b) for a in places for b in places
               if low <= km(a, b) <= high and land(a) == land(b)]
    if not options:
        return []
    return [tuple(near(rng, p, 0, 3) for p in rng.choice(options)) for _ in range(count)]


class Server:
    def __init__(self, args):
        # A port of its own: a server left over from another run would answer in this one's place.
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        self.url = f"http://127.0.0.1:{port}"
        self.command = [args.bin, "serve", args.graph, "--listen", f"127.0.0.1:{port}",
                        "--timeout-ms", str(args.timeout_ms)]
        if args.memory_max:
            self.command = ["systemd-run", "--user", "--scope", "--quiet", "-p", "MemorySwapMax=0",
                            "-p", f"MemoryMax={args.memory_max}", *self.command]
        self.start()

    def start(self):
        started = time.monotonic()
        self.process = subprocess.Popen(self.command, stdout=subprocess.DEVNULL,
                                        stderr=subprocess.DEVNULL)
        while True:
            if self.process.poll() is not None:
                sys.exit("the server stopped before it was ready")
            try:
                urllib.request.urlopen(self.url + "/health").read()
                break
            except OSError:
                time.sleep(0.02)
        self.ready_s = time.monotonic() - started

    def ask(self, path, body):
        started = time.monotonic()
        try:
            raw = urllib.request.urlopen(self.url + path, json.dumps(body).encode()).read()
        except urllib.error.HTTPError as error:
            raw = error.read()
        except (urllib.error.URLError, ConnectionError, http.client.HTTPException):
            # Killed for using too much memory: that is a result, not a failure of the benchmark.
            self.process.wait()
            self.start()
            raw = b'{"error": {"code": "server_killed"}}'
        return json.loads(raw), (time.monotonic() - started) * 1000

    def memory(self):
        """Resident MiB: all of it, and the part the kernel cannot drop and read again."""
        fields = dict(line.split(":") for line in open(f"/proc/{self.process.pid}/status"))
        mib = lambda key: round(int(fields[key].split()[0]) / 1024)
        return {"resident_mib": mib("VmRSS"), "private_mib": mib("RssAnon"), "peak_mib": mib("VmHWM")}

    def stop(self):
        self.process.terminate()
        self.process.wait()


def request(mode, pair, guidance=False):
    body = {"schema": 1, "mode": mode, "locations": pair, "radius_m": 500, "connected": True}
    if guidance:
        body.update(steps=True, lanes=True)
    return body


def percentile(values, share):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, math.ceil(share * len(ordered)) - 1)]


def measure(server, body, path, repeat):
    """Cost and settled states of one request, with its first and its best repeated time."""
    result, first = server.ask(path, body)
    if "error" in result:
        return {"error": result["error"]["code"], "ms": first, "first_ms": first}
    times = []
    # Long requests barely vary, and repeating them would take minutes.
    for _ in range(repeat if first < 2000 else 0):
        times.append(server.ask(path, body)[1])
    if path == "/route":
        cost = [result["weight"], result["duration_ms"], result["distance_mm"]]
    else:
        cost = [result["weight"], result["duration_ms"], result["distance_mm"], result["status"]]
    return {"cost": cost, "settled": result.get("settled"), "first_ms": first,
            "ms": statistics.median(times) if times else first}


def run(args):
    cities = AREAS[args.area]
    server = Server(args)
    report = {"graph": args.graph, "area": args.area, "guidance": args.guidance,
              "ready_s": round(server.ready_s, 2),
              "memory": {"ready": server.memory()}, "routes": {}, "matrices": {}, "load": {}}
    try:
        for mode in args.modes.split(","):
            # The first connected route of a mode pays for finding what is connected.
            warmup = pairs(cities, 2, 5, 1, random.Random(0))[0]
            server.ask("/route", request(mode, warmup, args.guidance))
            for name, low, high in BANDS:
                if mode != "car" and high > args.slow_modes_km:
                    continue
                count = args.short if high <= 150 else args.long
                rng = random.Random(f"{args.seed} {mode} {name}")
                rows = [measure(server, request(mode, p, args.guidance), "/route", args.repeat)
                        for p in pairs(cities, low, high, count, rng)]
                if rows:
                    report["routes"][f"{mode} {name}"] = rows
                    show(f"{mode} {name}", rows)
        report["memory"]["routes"] = server.memory()
        for size in (10, 30, 100):
            rows = []
            for i in range(args.matrices):
                rng = random.Random(f"{args.seed} matrix {size} {i}")
                centre = rng.choice(sorted(cities.values()))
                stops = [{"id": str(k), "location": near(rng, centre, 0, 6)} for k in range(size)]
                rows.append(measure(server, {"schema": 1, "mode": "car", "stops": stops,
                                             "radius_m": 500, "stop_behavior": "reset_at_service"},
                                    "/matrix", 1))
            report["matrices"][f"{size}x{size}"] = rows
            show(f"matrix {size}x{size}", rows)
        report["memory"]["matrices"] = server.memory()
        if args.load:
            load(server, cities, args, report)
        report["memory"]["load"] = server.memory()
    finally:
        server.stop()
    return report


def load(server, cities, args, report):
    """Requests per second from many clients at once."""
    for name, low, high in BANDS[:1] + BANDS[3:4]:
        rng = random.Random(f"{args.seed} load {name}")
        bodies = [request("car", p, args.guidance) for p in pairs(cities, low, high, args.load, rng)]
        for clients in (1, 8, 32):
            started = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(clients) as pool:
                times = [ms for _, ms in pool.map(lambda b: server.ask("/route", b), bodies)]
            rate = len(bodies) / (time.monotonic() - started)
            report["load"][f"{name}, {clients} clients"] = {
                "per_s": round(rate, 1), "p50_ms": round(percentile(times, .5), 2),
                "p95_ms": round(percentile(times, .95), 2)}
            print(f"load {name:12} {clients:3} clients  {rate:8.1f}/s  "
                  f"p95 {percentile(times, .95):.1f} ms", flush=True)


def show(name, rows):
    good = [r for r in rows if "cost" in r]
    errors = [r["error"] for r in rows if "error" in r]
    line = f"{name:22} {len(good):3} ok"
    if good:
        times = [r["ms"] for r in good]
        line += f"  p50 {percentile(times, .5):9.2f}  p95 {percentile(times, .95):9.2f} ms"
        settled = [r["settled"] for r in good if r["settled"] is not None]
        if settled:
            line += f"  settled {percentile(settled, .5):>9}"
    if errors:
        line += "  " + ", ".join(f"{errors.count(e)} {e}" for e in sorted(set(errors)))
    print(line, flush=True)


def compare(old, new):
    """Print both runs side by side. Costs must match wherever both found an answer."""
    if old.get("guidance", False) != new["guidance"]:
        sys.exit("use the same --guidance setting for both runs")
    different = 0
    print("\n| | Before p50 / p95 | After p50 / p95 | Faster (p50) |\n|---|---|---|---|")
    for kind in ("routes", "matrices"):
        for name, rows in new[kind].items():
            before = old[kind].get(name)
            if before is None:
                continue
            both = [(a, b) for a, b in zip(before, rows) if "cost" in a and "cost" in b]
            different += sum(a["cost"] != b["cost"] for a, b in both)
            # The other run may have given up where this one answers, but never the reverse.
            lost = [b["error"] for a, b in zip(before, rows) if "cost" in a and "error" in b]
            different += len(lost)
            # Fast snap failures and slow timeouts both skew the comparison. Time only
            # requests that returned a result in both runs.
            times = [[pair[i]["ms"] for pair in both] for i in (0, 1)]
            cells = []
            for samples, run_rows in zip(times, (before, rows)):
                cell = (f"{percentile(samples, .5):.1f} / {percentile(samples, .95):.1f} ms"
                        if samples else "—")
                gave_up = sum(r.get("error") in ("cancelled", "server_killed") for r in run_rows)
                cells.append(cell + (f" ({gave_up} gave up)" if gave_up else ""))
            speed = (f"{percentile(times[0], .5) / percentile(times[1], .5):.1f}x"
                     if both else "—")
            print(f"| {name} | {cells[0]} | {cells[1]} | {speed} |")
    for name, row in new["load"].items():
        if name in old["load"]:
            print(f"| {name} | {old['load'][name]['per_s']}/s | {row['per_s']}/s | "
                  f"{row['per_s'] / old['load'][name]['per_s']:.1f}x |")
    print(f"| ready | {old['ready_s']} s | {new['ready_s']} s | |")
    for stage, row in new["memory"].items():
        before = old["memory"][stage]
        print(f"| resident (private) after {stage} | {before['resident_mib']} ({before['private_mib']}) MiB "
              f"| {row['resident_mib']} ({row['private_mib']}) MiB | |")
    print(f"\n{different} answers differ")
    return different


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("graph")
    p.add_argument("-o", "--output", type=pathlib.Path)
    p.add_argument("--compare", type=pathlib.Path)
    p.add_argument("--bin", default="target/release/rustroute")
    p.add_argument("--area", choices=AREAS, help="default: from the graph's file name")
    p.add_argument("--modes", default="car,bike,walk")
    p.add_argument("--guidance", action="store_true", help="request steps and lanes like the viewer")
    p.add_argument("--short", type=int, default=30, help="routes per band up to 150 km")
    p.add_argument("--long", type=int, default=12, help="routes per band beyond that")
    p.add_argument("--slow-modes-km", type=float, default=150, help="longest band for bike and walk")
    p.add_argument("--matrices", type=int, default=4, help="matrices per size")
    p.add_argument("--load", type=int, default=200, help="requests per concurrency level")
    p.add_argument("--repeat", type=int, default=3)
    p.add_argument("--timeout-ms", type=int, default=60_000)
    p.add_argument("--memory-max", help="limit the server's memory, e.g. 40G (needs systemd)")
    p.add_argument("--seed", type=int, default=1)
    args = p.parse_args()
    if args.area is None:
        name = os.path.basename(args.graph)
        args.area = next((a for a in AREAS if a in name), "romania")
    report = run(args)
    print("ready", report["ready_s"], "s", report["memory"])
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report))
    if args.compare and compare(json.loads(args.compare.read_text()), report):
        sys.exit(1)


if __name__ == "__main__":
    main()
