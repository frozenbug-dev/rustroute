"""Build and review indoor complexes from local country extracts.

Run after cargo build --release --locked and mise run data:romania data:finland.
The cases are expectations for particular OSM snapshots. Inspect changed source tags
before accepting updated expectations. Country counts are diagnostic only.
"""
import argparse
import collections
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time


# Only report an OSM replication time for an exact match to a reviewed input.
SNAPSHOTS = {
    "1954ad915d5b62887aeab26bb6144a708cbb22bed3f9c79f6636dec6ecccf286": "2026-12-16T21:21:18Z",
    "7a65d4d91c88350bb014802241fc5f830066c18761fa648d46a2fb55d89161c8": "2027-01-01T21:22:00Z",
}


def check(case, row):
    if not row or not row["reason"]:
        return "missing"
    levels = row["levels"]
    if not levels or levels != sorted(set(levels)):
        return "invalid level list"
    if row["default_level"] != min(levels, key=lambda x: (abs(x), -x)):
        return "wrong default"
    for field in ("reason", "underground"):
        if field in case and case[field] != row[field]:
            return f"unexpected {field}"
    if set(case.get("levels", [])) - set(row["levels"]):
        return "missing floor"
    if set(case.get("exclude", [])) & set(row["levels"]):
        return "extra floor"
    if set(case.get("joined", [])) - set(row["shells"]):
        return "split"
    if set(case.get("separate", [])) & set(row["shells"]):
        return "merged"
    return "ok"


def review(country, cases, args):
    pbf = args.pbf or Path(f"data/in/{country}.osm.pbf")
    with pbf.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    args.out.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=args.out) as folder:
        log = Path(folder) / "decisions.jsonl"
        archive = Path(folder) / "indoor.mbtiles"
        start = time.monotonic()
        subprocess.run([args.binary, "tile", "build", "--osm", pbf, "--indoor-only",
                        "--format", args.format, "-o", archive],
                       env=dict(os.environ, REROUTE_INDOOR_REPORT=str(log)), check=True)
        elapsed = time.monotonic() - start
        with sqlite3.connect(archive) as db:
            largest, = db.execute("select max(length(tile_data)) from tiles").fetchone()
        db.close()
        archive_bytes = archive.stat().st_size
        log.replace(args.out / f"{country}.jsonl")
        archive.replace(args.out / f"{country}.mbtiles")
    with (args.out / f"{country}.jsonl").open() as source:
        rows = [r for r in map(json.loads, source) if "id" in r]
    shells = {shell: row for row in rows for shell in row["shells"]}
    reasons = collections.Counter(row["reason"] or "rejected" for row in rows)
    # This sweep measures counts before comparing the actual sets of names.
    thresholds = {
        str(n): sum(sum(f["places"] >= n for f in row["floors"]) >= 2 for row in rows)
        for n in (2, 3, 5)
    }
    print(country, reasons, "two-floor name counts", thresholds)
    report = dict(sha256=digest, replication_utc=SNAPSHOTS.get(digest),
                  reviewed_utc=datetime.now(timezone.utc).isoformat(),
                  elapsed_s=elapsed, largest_tile_bytes=largest, archive_bytes=archive_bytes,
                  format=args.format, counts=reasons, name_thresholds=thresholds, cases={})
    failed = False
    for case in cases:
        if args.case and case["shell"] not in args.case:
            continue
        row = shells.get(case["shell"])
        status = check(case, row)
        failed |= status != "ok"
        print(case["name"], status, row and row["levels"])
        report["cases"][case["shell"]] = dict(status=status, decision=row)
    name = f"{country}.json"
    if args.compare:
        baseline = json.loads((args.compare / name).read_text())
        if baseline["sha256"] != digest:
            raise ValueError("Compare decisions from the same extract")
        for key, result in report["cases"].items():
            if baseline["cases"].get(key) != result:
                print("Changed", key)
    (args.out / name).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    return failed


if __name__ == "__main__":
    manifest = json.loads(Path(__file__).with_name("indoor-cases.json").read_text())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--country", choices=manifest)
    parser.add_argument("--pbf", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/reroute"))
    parser.add_argument("--out", type=Path, default=Path("data/out/indoor-review"))
    parser.add_argument("--format", choices=["mvt", "mlt"], default="mvt")
    parser.add_argument("--case", action="append", help="OSM shell ID, e.g. w36813140")
    parser.add_argument("--compare", type=Path, help="directory of previous reports")
    args = parser.parse_args()
    if args.pbf and not args.country:
        parser.error("--pbf needs --country")
    selected = [args.country] if args.country else list(manifest)
    if args.case and set(args.case) - {c["shell"] for k in selected for c in manifest[k]}:
        parser.error("unknown case in selected countries")
    failures = [review(k, manifest[k], args) for k in selected]
    raise SystemExit(any(failures))
