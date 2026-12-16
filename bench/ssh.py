"""Time the real CLI against a trusted SSH host. Uses a temporary Git repo and pool."""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def binary(value):
    path = shutil.which(value)
    if path is None:
        raise argparse.ArgumentTypeError(f"cannot find {value}")
    return Path(path).resolve()


def measure(args, root):
    env = dict(os.environ, BURST_HOME=str(root / "state"))
    project = root / "project"
    project.mkdir()
    marker = project / "counter"
    marker.write_text("0")
    (project / "model").write_bytes(os.urandom(args.mib * 1024**2))
    subprocess.run(["git", "init", "-q"], cwd=project, check=True)
    subprocess.run(["git", "add", "counter", "model"], cwd=project, check=True)

    def call(exe, *argv):
        start = time.monotonic()
        result = subprocess.run(
            [exe, "--json", *argv], cwd=project, env=env, capture_output=True, text=True
        )
        duration_ms = (time.monotonic() - start) * 1000
        if result.returncode:
            raise RuntimeError(result.stderr)
        return json.loads(result.stdout), duration_ms

    samples = {}

    def run(label, exe, flag, target):
        row, ms = call(exe, "run", flag, target, "--", "sh", "-ec",
                       'test -s model; cp counter "$BURST_OUT/value"')
        output = Path(row["path"]) / "0/out/value"
        if output.read_bytes() != marker.read_bytes():
            raise RuntimeError("worker returned a stale file")
        samples.setdefault(label, []).append((ms, row.get("uploaded_bytes")))

    call(args.burst, "pool", "create", "bench", "--ssh", args.host)
    try:
        run("cold pool", args.burst, "--pool", "bench")
        for i in range(args.repeats):
            marker.write_text(str(i + 1))
            if args.baseline:
                run("baseline", args.baseline, "--ssh", args.host)
            run("one-off", args.burst, "--ssh", args.host)
            run("one edit", args.burst, "--pool", "bench")
            run("unchanged", args.burst, "--pool", "bench")
    finally:
        call(args.burst, "pool", "close", "bench")

    for label, rows in samples.items():
        ms, sizes = zip(*rows)
        size = "unknown" if None in sizes else str(int(statistics.median(sizes)))
        print(f"{label:10} n={len(rows)} median={statistics.median(ms):.1f} ms "
              f"source={size} bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", help="SSH alias of a trusted Linux worker")
    parser.add_argument("--burst", type=binary, default="burst")
    parser.add_argument("--baseline", type=binary, help="path to an older Burst binary")
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--mib", type=int, default=16)
    options = parser.parse_args()
    if options.repeats < 1 or options.mib < 1:
        parser.error("repeats and mib must be positive")
    with tempfile.TemporaryDirectory() as tmp:
        measure(options, Path(tmp))
