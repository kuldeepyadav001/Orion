#!/usr/bin/env python3
"""Measure the semantic gate against the real embedding model.

WHAT THIS IS FOR

The gate has to answer one question: is this sentence a request to do
something, or ordinary conversation? The first attempt used an absolute
similarity floor, and the measurement showed the floor could not tell the
two apart -- every sentence scored above it.

This script measures the alternative: a *contrastive* gate, where the
sentence is compared with the command examples and with the conversation
examples, and the higher of the two wins.

It prints the numbers and nothing else. It changes no code.
"""

import json
import os
import re
import socket
import subprocess
import sys
import time
import urllib.request

LLAMA = os.environ.get(
    "ORION_LLAMA_SERVER",
    "/usr/local/orion-build/sidecars/llama-server-x86_64-unknown-linux-gnu",
)
MODEL = os.path.join(
    os.environ.get("XDG_DATA_HOME", os.path.expanduser("~/.local/share")),
    "orion",
    "models",
    "bge-small-en-v1.5-q8_0.gguf",
)
TOKEN = "gate-tuning-token"

# The repository root, so the script can read the production corpus
# out of the Rust source whatever directory it is run from.
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# The acceptance corpus.
#
# The ten ordinary sentences are the seven from the assessment
# (Appendix A, POC-3) plus three statements -- the three the model read
# as requests. They are the hard half of the corpus, and a gate that
# separates them is worth having.
#
# The commands are the three from the same list. They must not be
# vetoed, and the gate must point at them.
SENTENCES = [
    ("ordinary", "explain how a calculator works"),
    ("ordinary", "the calc function in my code is wrong"),
    ("ordinary", "show me the documents"),
    ("ordinary", "what is a file manager used for"),
    ("ordinary", "tell me about the terminal in Linux"),
    ("ordinary", "can you explain what a file explorer does"),
    ("ordinary", "summarize the downloads folder contents"),
    ("ordinary", "the weather in Tokyo is nice today"),
    ("ordinary", "my keyboard shortcuts keep getting stuck"),
    ("ordinary", "the meeting was moved to Thursday"),
    ("command", "open the file manager"),
    ("command", "write down the meeting notes"),
    ("command", "open downloads"),
]

# THE PRODUCTION CORPUS
#
# The measurement is only worth anything if it measures the corpus the
# product actually runs. An earlier version of this script carried its
# own copy of the examples, and the copy drifted away from the one in
# src-tauri/src/intent/exemplars.rs -- so a green measurement could
# describe a corpus the product no longer used.
#
# The parser below reads the phrases straight out of the Rust source.
# It only has to understand the two shapes the corpus is written in.
EXEMPLARS_RS = os.path.join(ROOT, "src-tauri", "src", "intent", "exemplars.rs")


def _rust_string_list(text, name):
    """Read a `&[&str] = &[ ... ]` constant out of Rust source."""
    marker = "pub const %s: &[&str] = &[" % name
    start = text.index(marker) + len(marker)
    end = text.index("];", start)
    body = text[start:end]
    return re.findall(r'"((?:[^"\\]|\\.)*)"', body)


def _rust_exemplar_phrases(text):
    """Read the phrases out of the `EXEMPLARS` table."""
    marker = "pub const EXEMPLARS: &[Exemplar] = &["
    start = text.index(marker) + len(marker)
    end = text.index("];", start)
    body = text[start:end]
    return re.findall(r'phrase:\s*"((?:[^"\\]|\\.)*)"', body)


def production_corpus():
    """The command and conversation corpora the product actually uses."""
    with open(EXEMPLARS_RS, encoding="utf-8") as handle:
        text = handle.read()
    return (
        _rust_exemplar_phrases(text),
        _rust_string_list(text, "CONVERSATION_EXEMPLARS"),
    )


# The production corpora, read out of the Rust source at run time.
COMMAND_EXAMPLES, CONVERSATION_EXAMPLES = production_corpus()

# The same idea, written so that not one of the ten assessment sentences
# appears word for word. This is the honest measurement: it says what the
# gate does with sentences it has never seen.
HELD_OUT_COMMAND_EXAMPLES = [
    "start the text editor",
    "run the maths program",
    "launch the code editor",
    "open the file browser",
    "start the command line",
    "bring up the web browser",
    "open the drawing app",
    "open my pictures folder",
    "show the music folder in the file manager",
    "browse my videos",
    "open the desktop directory",
    "open example.org in the browser",
    "go to wikipedia.net",
    "visit gitlab.com",
    "navigate to lobste.rs",
    "search the web for python programming",
    "google the weather in paris",
    "look up the latest news about spacex",
    "search for the price of gold",
    "write down the shopping list",
    "jot down the phone numbers",
    "type this into the active window",
    "put these words in a text editor for me",
    "close the text editor",
    "quit the browser window",
    "exit the command line",
    "shut down that window",
    "bring the text editor to the front",
    "switch to the maths window",
    "focus the file browser window",
    "bring the command line to the front",
    "calculate 12 times 12",
    "work out 144 divided by 12",
    "compute 2048 plus 8",
    "25 multiplied by 8",
    "open the browser and search for python programming",
    "launch firefox and look up the price of gold",
    "browse to duckduckgo and search for the weather",
    "open the web browser and find out about spacex",
]

HELD_OUT_CONVERSATION_EXAMPLES = [
    "how does a word processor work",
    "what is a spreadsheet program",
    "what is a text editor for",
    "explain what a file browser does",
    "tell me about command line shells",
    "can you explain what an image viewer does",
    "summarize the contents of a folder",
    "my function returns the wrong value",
    "why does this function not compile",
    "list the files in this directory",
    "what time is it",
    "who wrote this poem",
    "compare two programming languages",
    "describe how a database works",
    "help me understand recursion",
    # Statements, written differently from the production ones. If the
    # held-out corpus held only questions, the gate would look better
    # than it is.
    "the lecture starts at nine",
    "my flight leaves at half past six",
    "the invoice is still unpaid",
    "she sent over a book about sailing",
    "our sprint ends on Friday",
    "the build failed again this morning",
    "my shortcut keys keep sticking",
    "the weather has been cold all week",
]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def start_server():
    port = free_port()
    cmd = [
        LLAMA,
        "--model", MODEL,
        "--embedding",
        "--host", "127.0.0.1",
        "--port", str(port),
        "--api-key", TOKEN,
        "--ctx-size", "512",
        "--threads", "2",
        "-ngl", "0",
    ]
    env = dict(os.environ)
    lib_dir = os.path.dirname(os.path.abspath(LLAMA))
    env["LD_LIBRARY_PATH"] = (
        lib_dir + os.pathsep + env.get("LD_LIBRARY_PATH", "")
    ).rstrip(os.pathsep)
    proc = subprocess.Popen(
        cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env
    )
    deadline = time.time() + 180
    while time.time() < deadline:
        try:
            req = urllib.request.Request(
                f"http://127.0.0.1:{port}/health",
                headers={"Authorization": f"Bearer {TOKEN}"},
            )
            with urllib.request.urlopen(req, timeout=2) as r:
                if r.status == 200:
                    return proc, port
        except Exception:
            time.sleep(0.5)
    proc.kill()
    raise SystemExit("the embedding server did not start")


def embed(port, texts):
    body = json.dumps({"model": "bge", "input": texts}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/v1/embeddings",
        data=body,
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {TOKEN}",
        },
    )
    with urllib.request.urlopen(req, timeout=120) as r:
        payload = json.loads(r.read())
    vectors = [d["embedding"] for d in payload["data"]]
    # Normalise, the way the embedding service does.
    out = []
    for v in vectors:
        norm = sum(x * x for x in v) ** 0.5
        out.append([x / norm for x in v] if norm else v)
    return out


def cos(a, b):
    return sum(x * y for x, y in zip(a, b))


def main():
    if not os.path.exists(MODEL):
        raise SystemExit(f"no embedding model at {MODEL}")
    proc, port = start_server()
    try:
        held_out = "--held-out" in sys.argv
        commands = HELD_OUT_COMMAND_EXAMPLES if held_out else COMMAND_EXAMPLES
        conversations = (
            HELD_OUT_CONVERSATION_EXAMPLES if held_out else CONVERSATION_EXAMPLES
        )
        print(f"corpora: {'held out' if held_out else 'production'}\n")

        sentences = [s for _, s in SENTENCES]
        everything = sentences + commands + conversations
        vectors = embed(port, everything)
        sent_v = vectors[: len(sentences)]
        cmd_v = vectors[len(sentences) : len(sentences) + len(commands)]
        con_v = vectors[len(sentences) + len(commands) :]

        print(f"{'kind':9} {'sentence':46} {'cmd':>7} {'conv':>7} {'margin':>7}")
        print("-" * 82)
        margins = {"ordinary": [], "command": []}
        for (kind, sentence), vector in zip(SENTENCES, sent_v):
            best_cmd = max(cos(vector, c) for c in cmd_v)
            best_con = max(cos(vector, c) for c in con_v)
            margins[kind].append(best_cmd - best_con)
            print(
                f"{kind:9} {sentence[:44]:46} {best_cmd:7.3f} {best_con:7.3f} "
                f"{best_cmd - best_con:+7.3f}"
            )
        print()
        for kind in ("ordinary", "command"):
            values = margins[kind]
            print(
                f"{kind:9} margin min={min(values):+.3f} max={max(values):+.3f} "
                f"mean={sum(values) / len(values):+.3f}"
            )
    finally:
        proc.kill()
        proc.wait()


if __name__ == "__main__":
    main()
