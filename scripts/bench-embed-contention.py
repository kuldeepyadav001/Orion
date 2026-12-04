#!/usr/bin/env python3
"""Measure how much a concurrent embedding-sidecar cold load delays the chat model.

The chat model and the embedder are two `llama-server` processes. When both
cold-load at the same time they compete for the same disk and the same
cores, so the chat model -- the one the user is waiting on -- starts later.

This measures the chat model's time-to-ready with and without a concurrent
embedder load, and reports the difference.
"""

from __future__ import annotations

import argparse
import os
import socket
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def env_for(server: str) -> dict[str, str]:
    env = dict(os.environ)
    d = os.path.dirname(os.path.abspath(server))
    key = "PATH" if os.name == "nt" else "LD_LIBRARY_PATH"
    env[key] = f"{d}{os.pathsep}{env[key]}" if env.get(key) else d
    return env


def spawn(server: str, model: str, args: list[str]) -> tuple[subprocess.Popen, int]:
    port = free_port()
    p = subprocess.Popen(
        [server, "--model", model, "--host", "127.0.0.1", "--port", str(port),
         "--api-key", "benchkey", *args],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env_for(server),
    )
    return p, port


def ready(port: int, deadline_s: float) -> bool:
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/health", headers={"Authorization": "Bearer benchkey"}
    )
    end = time.monotonic() + deadline_s
    while time.monotonic() < end:
        try:
            with urllib.request.urlopen(req, timeout=2) as r:
                if r.status == 200:
                    return True
        except (urllib.error.URLError, OSError):
            pass
        time.sleep(0.005)
    return False


def run(server, chat_model, embed_model, threads, with_embedder, timeout_s):
    chat_args = ["--threads", str(threads), "--ctx-size", "4096",
                 "--batch-size", "512", "--ubatch-size", "128", "-ngl", "99"]
    embed_args = ["--embedding", "--threads", "2", "--ctx-size", "512", "--ubatch-size", "2048"]

    embed_proc = None
    if with_embedder:
        embed_proc, _ = spawn(server, embed_model, embed_args)
        # Let the embedder begin its load first: in the app it starts at
        # launch, so it is already reading from disk when the user types.
        time.sleep(0.05)

    t0 = time.monotonic()
    chat_proc, chat_port = spawn(server, chat_model, chat_args)
    ok = ready(chat_port, timeout_s)
    chat_ms = (time.monotonic() - t0) * 1000.0

    for p in (chat_proc, embed_proc):
        if p is not None:
            p.terminate()
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
    return chat_ms if ok else None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--server", required=True)
    ap.add_argument("--chat-model", required=True)
    ap.add_argument("--embed-model", required=True)
    ap.add_argument("--reps", type=int, default=4)
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--timeout", type=float, default=120.0)
    args = ap.parse_args()

    for path in (args.chat_model, args.embed_model):
        with open(path, "rb") as fh:
            while fh.read(1 << 22):
                pass

    solo: list[float] = []
    contended: list[float] = []
    for rep in range(args.reps):
        s = run(args.server, args.chat_model, args.embed_model, args.threads, False, args.timeout)
        print(f"rep{rep + 1} chat alone:        {s:.0f}ms" if s else f"rep{rep + 1} chat alone: TIMEOUT", flush=True)
        if s:
            solo.append(s)
        c = run(args.server, args.chat_model, args.embed_model, args.threads, True, args.timeout)
        print(f"rep{rep + 1} chat + embedder:  {c:.0f}ms" if c else f"rep{rep + 1} chat + embedder: TIMEOUT", flush=True)
        if c:
            contended.append(c)

    print("\n===== summary =====")
    if solo:
        print(f"chat alone       median={statistics.median(solo):8.0f}ms  n={len(solo)}")
    if contended:
        print(f"chat + embedder  median={statistics.median(contended):8.0f}ms  n={len(contended)}")
    if solo and contended:
        a, b = statistics.median(solo), statistics.median(contended)
        print(f"contention penalty on the chat model: {b - a:+.0f}ms ({100 * (b - a) / a:+.1f}%)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
