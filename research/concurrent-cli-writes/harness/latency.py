"""Sequential latency of one warm space: `--version`, writes and reads
through the daemon (warm), and the same in-process (TONK_DAEMON=0, cold).

Usage: python3 latency.py <label> <tonk-binary> [n]
Prints one TSV row per measure: label, measure, p50, p95, n (ms).
"""
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

label, tonk = sys.argv[1], sys.argv[2]
n = int(sys.argv[3]) if len(sys.argv) > 3 else 60

work = tempfile.mkdtemp(prefix="lat", dir="/tmp")
env = dict(os.environ)
env.update(
    HOME=work,
    TONK_SPACES_STATE=f"{work}/state",
    TONK_TELEMETRY_STATE=f"{work}/state",
    TONK_UPDATE_STATE=f"{work}/state",
    TONK_RUNTIME_DIR=f"{work}/run",
    DO_NOT_TRACK="1",
    TONK_NO_UPDATE_CHECK="1",
    TONK_NO_SYNC="1",
    TONK_SPACE="bench",
)
env.pop("TONK_DAEMON", None)
os.makedirs(f"{work}/state")
cold = dict(env, TONK_DAEMON="0")


def call(args, e=env):
    subprocess.run([tonk] + args, env=e, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


call(["space", "new", "bench", "--site", f"{work}/site"])
call(["concept", "add", "note", "--description", "A note",
      "--field", "title:text:one"])

WRITE = ["eval", "-c", 'note!: &n\n  title: "x"']
READ = ["eval", "-c", "note:\n  this: ?n\n  title: ?t"]


def measure(name, args, e=env):
    for _ in range(3):
        call(args, e)
    times = []
    for _ in range(n):
        start = time.perf_counter()
        call(args, e)
        times.append((time.perf_counter() - start) * 1000)
    times.sort()
    p50 = statistics.median(times)
    p95 = times[int(len(times) * 0.95) - 1]
    print(f"{label}\t{name}\t{p50:.1f}\t{p95:.1f}\t{n}", flush=True)


measure("--version", ["--version"])
measure("write, daemon (warm)", WRITE)
measure("read, daemon (warm)", READ)
measure("write, in-process (cold)", WRITE, cold)
measure("read, in-process (cold)", READ, cold)
subprocess.run([tonk, "daemon", "stop"], env=env,
               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
shutil.rmtree(work, ignore_errors=True)
