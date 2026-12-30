"""Offline smoke test for the live publisher. Run on a reflink-capable filesystem."""
import gzip
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
BIN = Path(os.environ.get("REROUTE_BIN", ROOT / "target/release/reroute")).resolve()
BOUNDS = "--bounds=-0.1,-0.1,0.2,0.1"


def run(*command):
    return subprocess.check_output(command, stderr=subprocess.PIPE)


class LiveUpdates(unittest.TestCase):
    def test_interrupted_publications(self):
        # Use the project volume since /tmp might not support reflinks.
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as tmp:
            root = Path(tmp)
            feed = root / "mirror"
            base, graph, state, tiles = (root / n for n in ("base", "graph", "state", "live.mbtiles"))
            files = feed / "000/000"
            files.mkdir(parents=True)
            index = base / "base.idx"
            label = ["--source", feed.as_uri()]
            initial = [*label, "--sequence", "0"]
            run(BIN, "osm", "ingest", ROOT / "crates/reroute-cli/tests/fixtures/streets.osm.pbf", base)
            run(BIN, "osm", "init", base, index, state, *initial)
            run(BIN, "build", base, "-o", root / "base.rr")
            run(BIN, "graph", "--store", graph, "publish", root / "base.rr", *initial)
            run(BIN, "tile", "update", "--osm", base, "--index", index, "--nodes", "packed",
                "--streets", "--indoor", BOUNDS, "--source-store", state, "--sequence", "0", "-o", tiles)
            for name in ("routing", "tiles"):
                run(BIN, "osm", "checkpoint", state, name, "0")

            def checkpoints():
                return json.loads(run(BIN, "osm", "status", state))["result"]["consumers"]

            def revision():
                return json.loads(run(BIN, "graph", "--store", graph, "status"))["number"]

            def stamp(n):
                return f"sequenceNumber={n}\ntimestamp=2026-01-01T00\\:{n:02}\\:00Z\n"

            publish = [sys.executable, Path(__file__).with_name("replicate.py"), base, state, graph,
                       tiles, feed.as_uri(), "--bin", BIN, BOUNDS]
            for i in range(1, 31):
                (files / f"{i:03}.state.txt").write_text(stamp(i))
                edit = '<delete><way id="15"/></delete>' if i == 4 else ""
                body = f'<osmChange version="0.6">{edit}</osmChange>'
                (files / f"{i:03}.osc.gz").write_bytes(gzip.compress(body.encode()))
            head = feed / "state.txt"
            head.write_text(stamp(14))
            original = tiles.read_bytes()
            run(*publish)
            self.assertEqual(revision(), 1)
            head.write_text(stamp(30))
            (files / "015.state.txt").write_text(stamp(16))
            with self.assertRaises(subprocess.CalledProcessError):
                run(*publish)
            self.assertEqual(checkpoints(), dict(routing=0, tiles=0))
            (files / "015.state.txt").write_text(stamp(15))

            # Simulate a crash after ingestion, then a hook failure after replacing the archive.
            first = [files / f"{i:03}.osc.gz" for i in range(1, 16)]
            run(BIN, "osm", "apply", state, *first, *label, "--sequence", "15")
            with tiles.open("rb") as reader:
                with self.assertRaises(subprocess.CalledProcessError):
                    run(*publish, "--after-tiles", "/bin/false")
                self.assertEqual(reader.read(), original)
            self.assertNotEqual(tiles.read_bytes(), original)
            self.assertEqual(checkpoints(), dict(routing=15, tiles=0))
            self.assertEqual(revision(), 2)
            head.unlink()  # Pending tiles must be recoverable offline.
            report = json.loads(run(*publish, "--after-tiles", "/bin/true"))
            self.assertTrue(report["resumed"])
            self.assertEqual(revision(), 2)
            self.assertEqual(checkpoints(), dict(routing=15, tiles=15))
            head.write_text(stamp(30))
            run(*publish)
            self.assertEqual(checkpoints(), dict(routing=30, tiles=30))
            self.assertEqual(revision(), 3)


if __name__ == "__main__":
    unittest.main()
