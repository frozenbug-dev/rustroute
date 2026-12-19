#!/usr/bin/env python3
"""Development server for the route viewer.

Serves viewer/ and answers route requests by running the release `rustroute` binary against a
graph in data/out/. Every request reopens the graph, so expect about a second per Romania route.
With `--serve romania=http://127.0.0.1:8091` requests for that graph go to a running
`rustroute serve` instead (milliseconds), as long as its live setting matches the request and no
fixed instant is asked for.

    python3 viewer/serve.py [--port 8090] [--bin target/release/rustroute] [--graphs data/out]
                            [--serve NAME=URL ...]
"""

import argparse
import json
import re
import subprocess
import urllib.error
import urllib.request
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parent.parent
COORD = re.compile(r"^-?\d+(\.\d+)?,-?\d+(\.\d+)?$")
MODES = {"car", "bike", "walk"}
INSTANT = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d)?Z$")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=8090)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--bin", type=Path, default=ROOT / "target/release/rustroute")
    parser.add_argument("--graphs", type=Path, default=ROOT / "data/out")
    parser.add_argument("--serve", action="append", default=[], metavar="NAME=URL",
                        help="answer routes for graph NAME from `rustroute serve` at URL")
    parser.add_argument("--typical", type=Path,
                        default=ROOT / "examples/predict/bucharest-typical.json",
                        help="typical speeds for routes with a departure time")
    args = parser.parse_args()
    backends = dict(b.split("=", 1) for b in args.serve)
    if not args.bin.is_file():
        raise SystemExit(f"missing {args.bin}: run `cargo build --release` first")

    class Handler(SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=str(ROOT / "viewer"), **kw)

        def do_GET(self):
            url = urlparse(self.path)
            if url.path == "/api/graphs":
                graphs = sorted(p.stem for p in args.graphs.glob("*.rr"))
                # A live store for graph X lives in data/out/X.live/ (see `rustroute live`).
                live = [g for g in graphs if (args.graphs / f"{g}.live").is_dir()]
                return self.reply(200, {"graphs": graphs, "live": live})
            if url.path == "/api/route":
                return self.route(parse_qs(url.query))
            if url.path == "/api/live":
                return self.live(parse_qs(url.query))
            if url.path.startswith("/out/"):
                return self.output(url.path.removeprefix("/out/"))
            return super().do_GET()

        def route(self, q):
            one = lambda k, d=None: q.get(k, [d])[0]
            graph, mode = one("graph"), one("mode", "car")
            src, dst = one("from", ""), one("to", "")
            names = {p.stem: p for p in args.graphs.glob("*.rr")}
            if graph not in names:
                return self.reply(400, {"error": f"unknown graph {graph!r}"})
            if mode not in MODES or not COORD.match(src) or not COORD.match(dst):
                return self.reply(400, {"error": "bad mode or coordinates"})
            depart = one("depart")
            if depart and not INSTANT.match(depart):
                return self.reply(400, {"error": "bad departure instant"})
            if graph in backends and not one("at") and not depart and self.forward(backends[graph], q, mode,
                                                                     src, dst):
                return
            cmd = [str(args.bin), "route", str(names[graph]), "--mode", mode,
                   "--from", src, "--to", dst, "--steps", "--lanes"]
            radius = one("radius_m")
            if radius:
                if not radius.isdigit():
                    return self.reply(400, {"error": "bad radius"})
                cmd += ["--radius-m", radius]
            if one("connected") == "1":
                cmd.append("--connected")
            if depart:
                cmd += ["--depart-at", depart, "--typical", str(args.typical)]
            if one("live") == "1":
                flags = self.live_flags(graph, None if depart else one("at"))
                if flags is None:
                    return self.reply(400, {"error": "no live store or bad instant"})
                cmd += flags
            self.run(cmd)

        def forward(self, base, q, mode, src, dst):
            """Answer from `rustroute serve`; False to fall back to the CLI."""
            one = lambda k, d=None: q.get(k, [d])[0]
            try:
                with urllib.request.urlopen(f"{base}/health", timeout=2) as r:
                    health = json.load(r)
            except (OSError, ValueError):
                return False
            if (health.get("live") is not None) != (one("live") == "1"):
                return False
            point = lambda s: [float(v) for v in s.split(",")]
            request = {"schema": 1, "mode": mode, "locations": [point(src), point(dst)],
                       "steps": True, "lanes": True, "connected": one("connected") == "1"}
            radius = one("radius_m")
            if radius and radius.isdigit():
                request["radius_m"] = float(radius)
            post = urllib.request.Request(f"{base}/route", json.dumps(request).encode(),
                                          {"Content-Type": "application/json"})
            try:
                with urllib.request.urlopen(post, timeout=30) as r:
                    body = r.read()
            except urllib.error.HTTPError as e:
                try:
                    message = json.load(e)["error"]["message"]
                except (ValueError, KeyError, TypeError):
                    message = f"backend answered {e.code}"
                self.reply(422, {"error": message})
                return True
            except OSError:
                return False
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return True

        def live_flags(self, graph, at):
            store = args.graphs / f"{graph}.live"
            if not store.is_dir() or (at and not INSTANT.match(at)):
                return None
            return ["--live", str(store)] + (["--live-at", at] if at else [])

        def live(self, q):
            graph, at = q.get("graph", [None])[0], q.get("at", [None])[0]
            names = {p.stem: p for p in args.graphs.glob("*.rr")}
            flags = self.live_flags(graph, at) if graph in names else None
            if flags is None:
                return self.reply(400, {"error": "unknown graph, no live store or bad instant"})
            self.run([str(args.bin), "live", "show", str(names[graph])] + flags)

        def run(self, cmd):
            run = subprocess.run(cmd, capture_output=True, text=True,
                                 env={"RUST_LOG": "warn", "PATH": "/usr/bin:/bin"})
            if run.returncode != 0:
                try:
                    return self.reply(422, {"error": json.loads(run.stdout)["error"]["message"]})
                except (ValueError, KeyError, TypeError):
                    pass
                lines = [l for l in run.stderr.strip().splitlines() if l.startswith("Error")]
                msg = lines[-1] if lines else run.stderr.strip()[-500:]
                return self.reply(422, {"error": msg.removeprefix("Error: ")})
            body = run.stdout.encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def output(self, name):
            # Only JSON results written directly into the graphs directory.
            files = {p.name: p for p in args.graphs.glob("*") if p.suffix in (".json", ".geojson")}
            if name not in files:
                return self.reply(404, {"error": f"no {name!r} in {args.graphs}"})
            body = files[name].read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def reply(self, status, obj):
            body = json.dumps(obj).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer((args.host, args.port), Handler)
    print(f"route viewer on http://{args.host}:{args.port}/")
    server.serve_forever()


if __name__ == "__main__":
    main()
