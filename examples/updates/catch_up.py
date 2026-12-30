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


class Feed:
    """A numbered OSM feed with a state file for every change."""

    def __init__(self, source):
        if urllib.parse.urlsplit(source).scheme not in {"https", "file"}:
            raise ValueError("use an HTTPS feed or a file:// mirror")
        self.root = source.rstrip("/")

    def fetch(self, relative):
        request = urllib.request.Request(self.root + "/" + relative,
                                         headers={"User-Agent": "rustroute-replication/1"})
        return urllib.request.urlopen(request, timeout=60)

    def state(self, name):
        with self.fetch(name) as response:
            fields = {}
            for line in response.read(65536).decode().splitlines():
                if "=" in line and not line.startswith("#"):
                    key, value = line.split("=", 1)
                    fields[key.strip()] = value.strip().replace(r"\:", ":")
            stamp = datetime.datetime.fromisoformat(fields["timestamp"].replace("Z", "+00:00"))
            if stamp.tzinfo is None:
                raise ValueError(f"missing timezone in {name}")
            return int(fields["sequenceNumber"]), stamp

    def changes(self, first, last, end_time, directory):
        previous = None
        for seq in range(first, last + 1):
            stem = f"{seq // 1000000:03}/{seq // 1000 % 1000:03}/{seq % 1000:03}"
            number, timestamp = self.state(stem + ".state.txt")
            if number != seq or timestamp > end_time or (previous and timestamp < previous):
                raise ValueError(f"invalid state for sequence {seq}")
            path = Path(directory) / f"{seq}.osc.gz"
            with self.fetch(stem + ".osc.gz") as response, path.open("wb") as out:
                shutil.copyfileobj(response, out)
            previous = timestamp
            yield path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("store", type=Path)
    parser.add_argument("base", type=Path, help="unchanged bootstrap PBF")
    parser.add_argument("source", help="replication root URL, as used with graph publish")
    parser.add_argument("--bin", default="target/release/reroute")
    parser.add_argument("--limit", type=int, default=1, help="maximum sequences to apply")
    parser.add_argument("--max-mib", type=int, help="logical graph store budget")
    parser.add_argument("--tmp-dir", type=Path)
    lookup = parser.add_mutually_exclusive_group()
    lookup.add_argument("--scan", action="store_true", help="scan the base for every update")
    lookup.add_argument("--index", type=Path, help="reroute-engine index for the base")
    args = parser.parse_args()
    if args.limit < 1:
        parser.error("limit must be positive")

    try:
        feed = Feed(args.source)
    except ValueError as error:
        parser.error(str(error))
    command = [args.bin, "graph", "--store", args.store]
    if args.max_mib is not None:
        command.extend(["--max-mib", str(args.max_mib)])
    active = json.loads(subprocess.check_output([*command, "status"]))["active"]
    if active["source"] != args.source or active["sequence"] is None:
        parser.error("the source must match the published replication checkpoint")
    start = active["sequence"]
    latest, end_time = feed.state("state.txt")
    if latest < start:
        parser.error("mirror is behind the active graph")
    with tempfile.TemporaryDirectory(dir=args.tmp_dir) as tmp:
        changes = feed.changes(start + 1, min(latest, start + args.limit), end_time, tmp)
        for seq, batch in enumerate(changes, start + 1):
            extra = ["--index", args.index] if args.index else (["--scan"] if args.scan else [])
            subprocess.run([*command, "update", batch, "--base", args.base, *extra,
                            "--source", args.source, "--sequence", str(seq), "--tmp-dir", tmp],
                           check=True)
            batch.unlink()


if __name__ == "__main__":
    main()
