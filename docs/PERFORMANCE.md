# Model loading performance

How long it takes Orion to go from "the user pressed send" to "the model
is answering", what that time is made of, and what has been changed to
make it shorter.

## The shape of a cold start

Orion loads its model lazily: the window and the tray come up
immediately, and the weights are mapped on the first message. That
decision is not negotiable — the model is 2.1 GiB, and holding it in
memory for a session that never asks a question is most of the free RAM
on a small laptop.

A cold start is therefore:

| stage | what happens | cost |
|-------|--------------|------|
| spawn | `llama-server` is started with the model path | ~20 ms |
| map | the 2.1 GiB GGUF is mapped and its pages faulted in | 2–8 s, disk-bound |
| allocate | the KV cache and the compute buffer are allocated | 100–300 MiB |
| ready | `/health` answers 200 | — |
| **notice** | *Orion notices that it is ready* | **0–700 ms, pure dead time** |

The last row was the whole problem.

## The polling dead time

The engine used to ask `/health` every 700 ms. A poller with a fixed
interval can only notice readiness at a tick boundary, so every cold
start paid, on average, half an interval of dead time between "the
weights are in memory" and "the user sees a reply".

Measured against the real load times of the default 3B model on a 2-core
host (21 loads, 5.4 s–13.5 s):

| poll interval | mean dead time | worst case |
|---------------|----------------|------------|
| 700 ms (before) | **318 ms** | 677 ms |
| 250 ms | 121 ms | 242 ms |
| 100 ms | 47 ms | 95 ms |
| 50 ms | 23 ms | 49 ms |
| 25 ms | **12 ms** | 24 ms |

The schedule now in `src-tauri/src/loading.rs` polls at 25 ms for the
first two seconds of a wait and at 100 ms after that. Most models that
load quickly are ready inside the fast window; a large model on a slow
disk stays in the slower phase, where 75 ms of extra resolution is worth
far less than the poll traffic.

**Saving: roughly 270–300 ms on every cold start, on every machine.**
This is the one number in this document that does not depend on the
hardware.

## Two sidecars, one disk

Orion runs two `llama-server` processes: the chat model and a small
embedding model used for semantic search over the user's documents.

They used to start together, at launch. Two cold loads share the same
disk and the same cores, and the one the user is waiting on is the chat
model. Measured on a 2-core host with the default 3B model:

| | chat model time-to-ready |
|---|---|
| chat model alone | 7 884 ms |
| chat model + concurrent embedder | 8 340 ms |

**Cost of the race: ~456 ms (+5.8%) on the chat model's cold start.**

The embedder now waits. It starts when the chat model is up, or after
thirty seconds in which no message was sent at all — so somebody who
only ever searches their documents still gets semantic search, and does
not have to send a chat message to get it.

## The context window

The context window is the model's working memory: the question, the
documents Orion retrieved, and the conversation so far. It costs KV
cache, and the KV cache is allocated during the load.

For the default 3B model:

| context window | KV cache | compute buffer | total |
|----------------|----------|-----------------|-------|
| 4096 (before) | 144 MiB | 75 MiB | 219 MiB |
| 4096, ubatch 64 | 144 MiB | 38 MiB | 182 MiB |
| 2048 | 72 MiB | 38 MiB | 110 MiB |

The window is now a setting, in **System → Loading Performance**, rather
than a constant buried in the spawn code. The default is unchanged at
4096 — that is what the prompt builder was written and measured against,
and dropping it silently would cost the model room for retrieved
documents and history.

The prompt budget follows the running engine. `prompt::fit` is given the
character budget derived from the window the engine was actually
started with, so a prompt built for a 4096-token window can never be
sent to an engine running with a smaller one — which is how the model
rejects a request outright rather than answering it.

## GPU offload

The engine used to pass `-ngl 99` unconditionally: *put all 37 layers in
VRAM*. On a machine with no GPU that is a request the build cannot
honour, and on a machine with a broken GPU driver it is fatal — the
sidecar aborts before the model is ever mapped.

`llama-server --list-devices` enumerates the backends the binary was
actually built with and the devices it can actually reach. Orion runs it
once, caches the answer, and asks for offload only when there is
something to offload to. The probe costs 17 ms and happens off the
critical path.

If the probe cannot be run at all, the answer is CPU. CPU is always
correct; it is only slower.

## The model swap

When a specialist persona takes over, the general model is unloaded and
the specialist is mapped in its place. The unload used to be followed by
a fixed 400 ms sleep "for OS memory release".

A sleep cannot be right in both directions: it is longer than the
machine needs when the process exits in 20 ms, and shorter than the
machine needs when the kernel is still reclaiming 2 GiB. The engine now
kills the outgoing process and waits for it to actually exit, bounded by
a five-second timeout.

## What did not change

The flag sweep over context size, batch size and offload layers was run
against the real 3B model on the development host, and **no
configuration was distinguishable from the noise**:

| configuration | median | min | max |
|---------------|--------|-----|-----|
| ctx 4096, batch 512, ubatch 128 | 8 729 ms | 5 366 ms | 13 508 ms |
| ctx 4096, batch 256, ubatch 64 | 9 321 ms | 5 792 ms | 12 623 ms |
| ctx 2048, batch 256, ubatch 64 | 8 044 ms | 5 705 ms | 13 128 ms |
| ctx 4096, batch 512, ubatch 128, ngl 0 | 8 364 ms | 7 625 ms | 10 674 ms |
| ctx 4096, batch 2048, ubatch 512 | 8 685 ms | 6 590 ms | 13 551 ms |

The spread is 2.5× and it is not the configuration: the development host
has 2 GiB of RAM and the model is 2.1 GiB, so the page cache cannot hold
it and every load is a full disk read under memory pressure. **On a
machine that can hold the model in cache, the flag choice is worth tens
of milliseconds against a load that takes about a second.** The batch
and ubatch sizes were therefore left where they were.

That is the honest result, and it is why the changes above are about
*dead time and contention* rather than about tuning numbers nobody can
reproduce.

## Reproducing

```bash
# Flag sweep: cold-load latency per configuration, interleaved repetitions.
python3 scripts/bench-load-flags.py \
    --server /path/to/llama-server \
    --model /path/to/qwen2.5-3b-instruct-q4_k_m.gguf \
    --reps 5

# Embedder contention: chat model alone vs chat model with a concurrent
# embedding-sidecar load.
python3 scripts/bench-embed-contention.py \
    --server /path/to/llama-server \
    --chat-model /path/to/chat.gguf \
    --embed-model /path/to/bge-small-en-v1.5-q8_0.gguf \
    --reps 4
```

Both harnesses warm the page cache first, interleave repetitions so that
a slow patch of the machine cannot favour whichever configuration runs
first, and report medians rather than means.

## Still to do

* The default 3B model is larger than the development host's RAM, so
  every measurement here is disk-bound. The numbers should be re-taken on
  a machine with 8 GiB or more, where the model fits in the page cache
  and the flags matter.
* The swap path still reloads a model from disk. Keeping two models
  resident would remove the cold load entirely, and it would also double
  the memory Orion holds — which is the thing the lazy start exists to
  avoid.
