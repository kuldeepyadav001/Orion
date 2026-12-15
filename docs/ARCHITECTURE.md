# Architecture

## System

```
┌──────────────────── ORION.app (Tauri v2) ─────────────────────┐
│  WEBVIEW (untrusted)                                          │
│    React UI · tray · Win+O hotkey · voice HUD · file drop     │
│    receives: rendered tokens, status                          │
│    never receives: ports, tokens, filesystem paths            │
│═══════════════════ IPC: explicit commands ════════════════════│
│  RUST CORE (trusted)                                          │
│    chat orchestrator · RAG · model router                     │
│    hardware profiler · ingestion pipeline                     │
│    ┌───────────────────────────────────────────┐              │
│    │ CAPABILITY BROKER   ← security boundary   │   (M5)       │
│    │   tiers · allowlist · audit · undo        │              │
│    └───────────────────────────────────────────┘              │
│───────────────────────────────────────────────────────────────│
│  orion.db  (SQLite + sqlite-vec + FTS5)                       │
└────┬──────────────┬──────────────┬──────────────┬─────────────┘
     ▼              ▼              ▼              ▼
 llama-server   whisper.cpp     Piper       sandboxed tools
  (chat/embed)     (STT)         (TTS)          (M9/M10)
  127.0.0.1:<ephemeral> + bearer token
```

## Module map (`src-tauri/src/`)

| Module | Milestone | Responsibility |
|---|---|---|
| `main.rs` | | Thin entry point |
| `lib.rs` | | Tauri setup, commands, sidecar lifecycle |
| `engine.rs` | M1 | llama-server process + OpenAI-compatible streaming client |
| `db.rs` | | SQLite schema, migration ladder, message persistence |
| `error.rs` | | Central error type, safe serialisation to the webview |
| `hashing.rs` | | Content hashing for deduplication |
| `profiler.rs` | M1 | Hardware detection and tier recommendation |
| `models.rs` | M1 | Model catalogue, download and checksum verification |
| `downloader.rs` | M1 | Resumable downloads with checksum verification |
| `documents.rs` | M2 | Ingestion, embedding sidecar, search commands |
| `ingest/` | M2 | Format extractors (`extract.rs`, `binary.rs`) and the structure-aware chunker (`chunker.rs`) |
| `rag/` | M2 | Embedding client (`embed.rs`), vector store (`store.rs`), hybrid ranking (`search.rs`), grounded context (`context.rs`), evaluation harness (`eval.rs`, `stats.rs`) |
| `presence/` | M3 | Startup trace, window, hotkey, file drop, tray glue |
| `residency.rs` | | Model residency, persona routing, sequential swap |
| `persona.rs` | | Persona registry and prompt assembly |
| `voice/` | M4 | Audio capture, Whisper STT, Piper TTS, wake word |
| `broker/` | M5 | Capability tiers, allowlist, audit log, undo journal, path rules — **the single authorisation point for every capability** (Phase 1) |
| `search.rs` | | Web search for live answers |
| `email/` | M7 | IMAP sync and SMTP send |
| `browser/` | M8 | Accessibility-tree driver over HTTP fetch — **not yet a browser process** |
| `automation/` | M9 | OS UI automation: application allowlist, well-known folders, platform driver, synthesized accessibility tree |
| `intent/` | | **The intent step (Phase 2).** Decides what a sentence means: conversation veto, semantic gate, model slot-filling, capability mapping. Produces a plan — never acts on one |
| `executor.rs` | | **The one place an approved capability acts.** Nothing else may touch the desktop or the network |

Every module listed above exists in the tree. The remaining work is
measurement and polish, not scaffolding — see the gap ledger in
[`PROJECT-STATE.md`](PROJECT-STATE.md) §11.

**Exception.** The voice-driven desktop automation path is *not* measurement and
polish. It has an assessment, a proof-of-concept suite and a staged plan of its
own in [`AUTOMATION-REDESIGN.md`](AUTOMATION-REDESIGN.md). Read that before
relying on anything in `automation/`, `intent/` or `broker/`.

### The intent step

Since Phase 2, a message does not reach a capability directly. It goes
through `intent/`, which has four layers, and each one can only **stop**
an action:

```text
  message
    ↓
  intent/veto.rs     conversation shaped?          → chat
    ↓
  intent/gate.rs     closer to a command than to
                     ordinary talk?                 → chat
    ↓
  intent/resolve.rs  the model fills the slots     → chat if unsure
    ↓
  intent/capability.rs  allowlist, known folders   → steps | answer | refusal
    ↓
  broker/            may it run?                   → run | ask | refuse
```

The rules the shape exists to enforce:

* **No fallback.** If the model is not running, the answer is chat. There
  is no keyword matcher underneath to fall back to — it was the thing this
  phase replaced.
* **Three jobs, kept apart.** The gate decides *whether anything should
  happen*; the model decides *what the user wants*; the allowlist decides
  *which concrete thing that is*. The model is not asked whether "file
  manager" is an application or a folder, because that is a fact about
  Orion's allowlist rather than a matter of opinion. When the model
  names a real target of the other kind, `intent/capability.rs`
  (`correct_target`) corrects the kind and records why.
* **The gate's ranking is not passed to the model.** It is a decision
  aid, not a hint. A list of nine capabilities says nothing, and the
  model latched onto whichever it saw last. The measurement is in
  `AUTOMATION-REDESIGN.md` §11.4.
* **A statement is not a request.** `intent/veto.rs` recognises a
  sentence that begins with an article, a pronoun or a preposition as
  ordinary talk, whatever it is about. The rule is grammatical rather
  than topical, and it can only ever answer "this is conversation", so a
  sentence it gets wrong costs the user an action and nothing else.
* **Prose is never a command.** A model that answers with text instead of
  a tool call is read only when the text is itself a structured answer.
* **One repair, not one fallback.** A small model writes the right
  meaning in the wrong shape ("`open_app`" instead of "`launch_app`", no
  confidence). The model is asked **once more**, and told what was wrong
  with its answer. If the second answer is still unreadable, the message
  is chat. The second answer is still the model's own.
* **The intent step never acts.** It produces a plan. The broker prices
  the plan and `executor.rs` runs it. There are tests in both the Rust and
  the JavaScript suites that say so.
* **A multi-step plan is approved one step at a time.** `broker.evaluate_plan`
  prices each step on its own and issues the first step's ticket; the
  next step is only issued once the previous one has been approved and
  run. Declining one step declines the rest.

## Data flow — a capability

```
a capability is asked for
   → broker.evaluate(directive, action)     ← the single authorisation point
       ├── Blocked               → nothing runs; the reason is recorded
       ├── RequiresConfirmation  → a ticket is issued; the user is asked
       │                           → claim_ticket  ← once only
       │                           → executor.execute  ← the action runs
       │                           → complete_ticket ← the outcome is recorded
       └── Allowed (T0/T1)       → executor.execute  ← the action runs
                                   → record_outcome   ← the outcome is recorded
```

A plan of more than one step goes through `broker.evaluate_plan` instead,
and the same rules apply to each step in turn:

```
a plan is asked for
   → broker.evaluate_plan(directive, steps)
       ├── Blocked               → nothing runs
       ├── Allowed (one step)    → the step runs, as above
       └── RequiresApproval      → the first step's ticket is issued
                                   → claim_ticket  ← once only
                                   → executor.execute  ← that step runs
                                   → next_plan_step  ← the next step's ticket
                                   → … one prompt per step …
```

Every step writes to `broker_audit_log`. A decision that cannot be written is
not taken.

## Data flow — a chat turn

```
user types
   → invoke("send_message")
   → persist user turn to SQLite      ← before generation, so nothing is lost
   → load last 20 turns (newest, chronological)
   → prepend system prompt
   → POST /v1/chat/completions (stream) to llama-server
   → for each SSE delta: emit "chat://token"
   → on completion: persist assistant turn, emit "chat://done"
```

Cancellation sets an atomic flag the stream loop checks per chunk.

## Key invariants

1. **The webview is untrusted.** Every capability is an explicit command.
2. **The sidecar is unreachable off-machine.** Loopback, ephemeral port, per-session token.
3. **Untrusted content never reaches a tool-capable context.** (Enforced from M5.)
   — *Enforced in the production action path since Phase 1: the domain
   firewall in `broker/domain.rs` is applied by `CapabilityBroker::evaluate`,
   and every capability — desktop, browser, network and the spoken path —
   goes through it.*
4. **Schema changes go through the migration ladder.** Never `CREATE TABLE IF NOT EXISTS`.
5. **One database file.** Backup = copy; uninstall = delete a folder.
6. **One authorisation point.** Every capability is evaluated by
   `CapabilityBroker::evaluate` before it runs, and only `executor.rs` may act
   on the result. A capability above T1 is held for the user's confirmation
   and can be claimed exactly once.

## Notable choices

**Events, not HTTP, for streaming.** The renderer never learns the sidecar's port or token,
so even a markdown-rendering XSS cannot reach the model.

**OpenAI-compatible endpoint.** Lets llama.cpp apply the model's real chat template, and
makes local, remote-GPU and cloud providers the same adapter.

**UTF-8 safe streaming.** SSE frames are accumulated in a buffer and only complete lines are
consumed — decoding each network chunk independently corrupts multi-byte characters split
across boundaries.

**Build profiles tuned for a 2 GB build box.** Dev: `opt-level=0`, `debug=0`,
`lto=false`, `codegen-units=16`, `incremental=true`. Release: `opt-level=3`,
`lto="thin"`, `codegen-units=16`, `strip=true`.

Both settings are load-bearing rather than cosmetic. A dev profile of
`debug=1` with `codegen-units=256` needed more memory than the build host
has and was killed while compiling `gtk`; `debug=0` with 16 units builds the
same code in under a minute. On the release side, `opt-level="s"` with fat
LTO and `codegen-units=1` had rustc SIGKILLed during the link; `opt-level=3`
with thin LTO and 16 units links in ~15 minutes and produces a 21 MB binary.
Only release numbers may be quoted as product performance — the debug build
measures roughly 13x slower on the same retrieval path.

See the architecture-decisions section of
[`PROJECT-STATE.md`](PROJECT-STATE.md) for the reasoning behind each.
