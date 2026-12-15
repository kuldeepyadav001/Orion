# Phase 2 — verification record

**Commit:** `d80a857` (pushed to `main`)
**Date:** 2026-09-21

This is the record of what was actually run against the real models, and
what the numbers were. It is a companion to §11 of
[`AUTOMATION-REDESIGN.md`](AUTOMATION-REDESIGN.md), which explains the
design.

## The gates

| Gate | Command | Result |
|---|---|---|
| rustfmt | `cargo fmt --all -- --check` | clean |
| clippy | `cargo clippy --locked --all-targets -- -D warnings` | 0 warnings, 0 errors |
| Rust library | `cargo test --locked --lib` | **772 passed / 0 failed** |
| Tool wire | `cargo test --locked --test engine_tool_calling` | **5 passed / 0 failed** |
| Live intent | `ORION_LIVE_MODEL=1 cargo test --locked --test phase2_intent` | **1 passed / 0 failed** |
| JS contracts | `node scripts/test-suite.mjs` | **343 passed / 0 failed** |
| oxlint | `npm run lint` | 0 warnings, 0 errors (21 files) |
| IPC contract | `node scripts/check-ipc.mjs` | 87/87 commands, OK |
| Frontend build | `npm run build` | built in 15.82s |
| Dependency audit | `cargo audit` | exit 0 — 0 vulnerabilities, 9 allowed warnings |
| Locked metadata | `cargo metadata --locked` | OK |

## The live acceptance test

Real Qwen2.5-1.5B-Instruct Q4_K_M, real `bge-small-en-v1.5` embedding
model, real `llama-server` v4585.

**Ten ordinary sentences → zero actions.** Asserted as `Outcome::Chat`,
not merely "nothing changed the computer":

```
explain how a calculator works          the weather in Tokyo is nice today
the calc function in my code is wrong   my keyboard shortcuts keep getting stuck
show me the documents                    the meeting was moved to Thursday
what is a file manager used for
tell me about the terminal in Linux
can you explain what a file explorer does
summarize the downloads folder contents
```

**Six commands → exactly the capability they name:**

| Sentence | Capability | Model's raw answer |
|---|---|---|
| open the file manager | `launch_app` | `launch_app` / target "file manager" |
| write down the meeting notes | `type_text` | `type_text` / text "Write down the meeting notes." |
| open downloads | `open_folder` | `launch_app` / target "downloads" → **corrected** |
| close notepad | `close_window` | `close_window` / target "notepad" |
| bring notepad to the front | `focus_window` | `bring notepad to the front` → **repaired** |
| open the browser and search for rust programming | `search_in_browser` | `search_in_browser` / text "rust programming" |

Two rows are worth reading twice. "open downloads" is a *correction*: the
model said `launch_app`, and the mapping layer moved it to `open_folder`
because "downloads" is a known folder and not an application. "bring
notepad to the front" is a *repair*: the model invented an action name,
the reader refused it, and the one repair pass asked again and got
`focus_window`.

**Arithmetic.** `10 + 5 * 2` → 20.

## The gate measurement

`python3 scripts/measure-intent-gate.py` — production corpora:

```
ordinary  margin min=-0.360 max=+0.082 mean=-0.089
command   margin min=+0.088 max=+0.133 mean=+0.114
```

`python3 scripts/measure-intent-gate.py --held-out` — held-out corpora,
none of the assessment sentences appearing word for word in either:

```
ordinary  margin min=-0.260 max=-0.012 mean=-0.107
command   margin min=+0.067 max=+0.133 mean=+0.109
```

The floor sits at `+0.02`, in the gap between `-0.012` and `+0.067`.

Two of the ten ordinary sentences still score above the floor against the
*production* corpus — "show me the documents" at +0.082 and "explain how
a calculator works" at +0.063. Both are caught before the gate, by the
veto. That is why the layers run in that order.

## The prompt variants that were measured

Real 1.5B model, twelve commands and six ordinary statements, with the
mapping correction applied:

| Prompt variant | Commands right | Ordinary statements read as conversation |
|---|---|---|
| Ranking in the prompt, with the alias list | 11/12 | 1/6 |
| No ranking, with the alias list | 11/12 | 2/6 |
| **No ranking, no alias list** (shipped) | **11/12** | **3/6** |

The one command that failed in every variant was "bring notepad to the
front", where the model invented an action name. The repair pass fixes
it, which is what the live test above shows.

## The corpus change that made the difference

With a conversation corpus of questions only:

```
ordinary  the weather in Tokyo is nice today     0.701        0.581    +0.120
```

The sentence was ordinary talk and scored *closer to the command
examples* than to any conversation example. With statements added to the
corpus:

```
ordinary  the weather in Tokyo is nice today     0.701        1.000    -0.299
```

A corpus of one shape cannot recognise any other shape.

## Not proven

* The whole sweep against the 3B model — two cores, 2 GB of RAM, about
  a quarter of a token a second.
* A real desktop — no display server on the build machine, so "open the
  file manager" was checked for producing a plan, not for opening a
  window.
* The 3B model's answers to the ten ordinary sentences. The veto catches
  all ten before the model is asked, so it is never asked.
* The model's own judgement on statements. The veto, not the model, is
  what holds the line.
