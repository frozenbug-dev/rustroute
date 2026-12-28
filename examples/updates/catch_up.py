"""Apply ordered OSM replication files from a matching HTTPS feed or local mirror."""
import argparse
import datetime
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import urllib.parse
import urllib.request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("store", type=Path)
    parser.add_argument("base", type=Path, help="unchanged bootstrap PBF")
    parser.add_argument("source", help="replication root URL, as used with graph publish")
    parser.add_argument("--bin", default="target/release/rustroute")
    parser.add_argument("--limit", type=int, default=1, help="maximum sequences to apply")
    parser.add_argument("--max-mib", type=int, help="logical graph store budget")
    parser.add_argument("--tmp-dir", type=Path)
    lookup = parser.add_mutually_exclusive_group()
    lookup.add_argument("--scan", action="store_true", help="scan the base for every update")
    lookup.add_argument("--index", type=Path, help="reroute-engine index for the base")
    args = parser.parse_args()
    if urllib.parse.urlsplit(args.source).scheme not in {"https", "file"}:
        parser.error("use an HTTPS feed or a file:// mirror")
    if args.limit < 1:
        parser.error("limit must be positive")

    def fetch(relative):
        request = urllib.request.Request(args.source.rstrip("/") + "/" + relative,
                                         headers={"User-Agent": "rustroute-replication/1"})
        return urllib.request.urlopen(request, timeout=60)

    def state(name):
        with fetch(name) as response:
            fields = {}
            for line in response.read(65536).decode().splitlines():
                if "=" in line and not line.startswith("#"):
                    key, value = line.split("=", 1)
                    fields[key.strip()] = value.strip().replace(r"\:", ":")
            stamp = datetime.datetime.fromisoformat(fields["timestamp"].replace("Z", "+00:00"))
            if stamp.tzinfo is None:
                raise ValueError(f"missing timezone in {name}")
            return int(fields["sequenceNumber"]), stamp

    command = [args.bin, "graph", "--store", args.store]
    if args.max_mib is not None:
        command.extend(["--max-mib", str(args.max_mib)])
    active = json.loads(subprocess.check_output([*command, "status"]))["active"]
    if active["source"] != args.source or active["sequence"] is None:
        parser.error("the source must match the published replication checkpoint")
    start = active["sequence"]
    latest, end_time = state("state.txt")
    if latest < start:
        parser.error("mirror is behind the active graph")
    previous = None
    with tempfile.TemporaryDirectory(dir=args.tmp_dir) as tmp:
        batch = Path(tmp) / "batch.osc.gz"
        for seq in range(start + 1, min(latest, start + args.limit) + 1):
            stem = f"{seq // 1000000:03}/{seq // 1000 % 1000:03}/{seq % 1000:03}"
            number, timestamp = state(stem + ".state.txt")
            if number != seq or timestamp > end_time or (previous and timestamp < previous):
                raise ValueError(f"invalid state for sequence {seq}")
            with fetch(stem + ".osc.gz") as response, batch.open("wb") as out:
                shutil.copyfileobj(response, out)
            extra = ["--index", args.index] if args.index else (["--scan"] if args.scan else [])
            subprocess.run([*command, "update", batch, "--base", args.base, *extra,
                            "--source", args.source, "--sequence", str(seq), "--tmp-dir", tmp],
                           check=True)
            batch.unlink()
            previous = timestamp


if __name__ == "__main__":
    main()
