#!/usr/bin/env python3
"""Measure llama-server cold-load latency across flag configurations.

Used to justify the engine's startup flags: context size, physical batch
size and GPU offload layers. The harness starts the server with the exact
argument vector Orion would use, polls ``/health`` until it answers 200 and
reports the wall-clock time from spawn to first successful health check.

The poll interval is deliberately fine (5 ms) so that the measurement
reflects the *server's* readiness rather than the polling granularity of
whichever client is asking.

Usage:
    bench-load-flags.py --server /path/to/llama-server --model /path/to/model.gguf
"""

from __future__ import annotations

import argparse
import json
import os
import random
import statistics
import subprocess
import time
import urllib.error
import urllib.request

CONFIGS = {
    "current (ctx4096 batch512 ubatch128 ngl99)": [
        "--ctx-size", "4096", "--batch-size", "512", "--ubatch-size", "128", "-ngl", "99",
    ],
    "ctx4096 batch256 ubatch64 ngl99": [
        "--ctx-size", "4096", "--batch-size", "256", "--ubatch-size", "64", "-ngl", "99",
    ],
    "ctx2048 batch256 ubatch64 ngl99": [
        "--ctx-size", "2048", "--batch-size", "256", "--ubatch-size", "64", "-ngl", "99",
    ],
    "ctx4096 batch512 ubatch128 ngl0": [
        "--ctx-size", "4096", "--batch-size", "512", "--ubatch-size", "128", "-ngl", "0",
    ],
    "ctx4096 batch2048 ubatch512 ngl99": [
        "--ctx-size", "4096", "--batch-size", "2048", "--ubatch-size", "512", "-ngl", "99",
    ],
}


def free_port() -> int:
    import socket

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_ready(port: int, token: str, deadline_s: float) -> float | None:
    """Return milliseconds until /health answers 200, or None on timeout."""
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/health", headers={"Authorization": f"Bearer {token}"}
    )
    started = time.monotonic()
    while time.monotonic() - started < deadline_s:
        try:
            with urllib.request.urlopen(req, timeout=2) as resp:
                if resp.status == 200:
                    return (time.monotonic() - started) * 1000.0
        except (urllib.error.URLError, OSError):
            pass
        time.sleep(0.005)
    return None


def _server_env(server: str) -> dict[str, str]:
    """Environment with the sidecar's own libraries ahead of anything else.

    The shared objects sit next to the executable on Linux and Windows, so
    that directory has to come first in the loader path. Prepending rather
    than replacing matters on build machines that already export a
    ``LD_LIBRARY_PATH`` for the Rust toolchain.
    """
    env = dict(os.environ)
    sidecar_dir = os.path.dirname(os.path.abspath(server))
    key = "PATH" if os.name == "nt" else "LD_LIBRARY_PATH"
    existing = env.get(key, "")
    env[key] = f"{sidecar_dir}{os.pathsep}{existing}" if existing else sidecar_dir
    return env


def measure(server: str, model: str, extra: list[str], threads: int, timeout_s: float) -> float | None:
    port = free_port()
    env = _server_env(server)
    proc = subprocess.Popen(
        [
            server, "--model", model,
            "--host", "127.0.0.1", "--port", str(port),
            "--api-key", "benchkey",
            "--threads", str(threads),
            *extra,
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        env=env,
    )
    try:
        elapsed = wait_ready(port, "benchkey", timeout_s)
        if elapsed is None:
            return None
        return elapsed
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--server", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--timeout", type=float, default=120.0)
    ap.add_argument("--only", default="")
    ap.add_argument("--json", default="")
    args = ap.parse_args()

    # Warm the page cache so the first configuration is not unfairly penalised.
    with open(args.model, "rb") as fh:
        while fh.read(1 << 22):
            pass

    names = list(CONFIGS)
    if args.only:
        wanted = set(args.only.split(","))
        names = [n for n in names if n in wanted]

    results: dict[str, list[float]] = {n: [] for n in names}
    # Interleave repetitions so that a slow patch of the machine cannot
    # systematically favour whichever configuration happens to run first.
    for rep in range(args.reps):
        for name in names:
            ms = measure(args.server, args.model, CONFIGS[name], args.threads, args.timeout)
            if ms is None:
                print(f"rep{rep + 1} {name}: TIMEOUT", flush=True)
                continue
            results[name].append(ms)
            print(f"rep{rep + 1} {name}: {ms:.0f}ms", flush=True)

    print("\n===== summary =====")
    summary = {}
    for name in names:
        xs = sorted(results[name])
        if not xs:
            print(f"{name:44s} no successful runs")
            continue
        med = statistics.median(xs)
        summary[name] = {"median_ms": med, "min_ms": xs[0], "max_ms": xs[-1], "samples": xs}
        print(f"{name:44s} median={med:7.0f}ms  min={xs[0]:6.0f}ms  max={xs[-1]:6.0f}ms  n={len(xs)}")

    if args.json:
        with open(args.json, "w", encoding="utf-8") as fh:
            json.dump(summary, fh, indent=2)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
