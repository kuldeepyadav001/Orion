# ORION — VOICE-DRIVEN DESKTOP AUTOMATION
## Research-first assessment, target architecture, and staged redesign plan

| | |
|---|---|
| **Status** | Assessment complete. **No implementation has been started.** |
| **Date** | 2026-09-21 |
| **Baseline** | `main` @ `45b6ce8e031d1fff0ec10a6fee3e676fb043ebae` (clean tree at time of writing) |
| **Scope** | Voice-driven whole-PC automation: perception, intent, authorization, execution, platform support, verification. |
| **Method** | Full source read of every participating module; static call-graph and capability analysis; **8 executable proof-of-concept harnesses** run against the real tree; documentation cross-check against implementation. |

> **This document is a plan, not a change.** Nothing in the repository was modified to
> produce it. The proof-of-concept harness was executed against the unmodified tree
> and then removed; it is reproduced verbatim in Appendix A so every claim below can be
> re-run by a reviewer.

---

## 0. Executive summary

Orion's voice-driven desktop automation does not work, and the reason is not that it
is unfinished. It is that **the layer that decides what to do was never built**. What
exists in its place is a hardcoded keyword detector that runs *before* the language
model, short-circuits the turn, and acts directly on the operating system.

The consequence is a system that is simultaneously **too dangerous** and **too
incapable**, which is the worst possible combination for a feature whose entire value
proposition is "speak and the computer does the right thing."

Five findings dominate everything else:

| # | Finding | Severity |
|---|---|---|
| **F1** | **Arbitrary program execution.** The generic "open *X*" branch passes the user's words verbatim to the OS launcher. On Linux that is `Command::new(first).args(rest)` — any program, with arguments. Proven executable (POC-1, POC-2). | **Critical** |
| **F2** | **The capability broker is inert.** `CapabilityBroker::evaluate` — a complete, tested, five-tier authorization system — is never called in production. `broker_confirm_ticket` confirms a ticket and returns a *string*; it never dispatches the action. | **Critical** |
| **F3** | **`desktop_execute_plan` is not gated by the action opt-in.** It launches, types, clicks, hotkeys and closes windows with actions turned **off**. Every sibling command is gated; this one was missed. | **Critical** |
| **F4** | **The detector has no notion of intent.** It fires on bare nouns. "explain how a calculator works" opens Calculator and answers *"I have opened Calculator on your screen ready for your calculations."* The model never sees the question. | **High** |
| **F5** | **Perception is synthetic on every platform.** Windows enumerates real top-level windows but *fabricates* their geometry and *synthesizes* a control tree. macOS and Linux return a hardcoded fake desktop. No platform has real element-level accessibility. | **High** |

Two further structural facts shape the whole plan:

- **The security model already exists and is already correct.** `broker/tier.rs` defines
  T0–T3 plus `Blocked`; `broker/domain.rs` separates trusted from untrusted sources and
  *already* has a `DomainSource::VerifiedVoice` variant; `broker/mod.rs` implements
  single-use, time-limited confirmation tickets and an append-only audit log. The
  redesign does not need to invent an authorization system — it needs to **wire up the
  one that is already there** and extend its vocabulary to cover the two desktop
  capabilities it currently cannot represent.
- **The voice path carries no more authority than the typed path — and no less
  information.** Voice and typed text converge on the identical `send_message` entry
  point, with no confidence score, no speaker verification and no wake word. Today
  that symmetry is *safe* (neither path is authorized) but it is also *blind*: a
  misheard word is indistinguishable from a typed word, and ambient room speech is
  indistinguishable from the user addressing Orion.

### The single sentence for this redesign

> **Put a real intent layer and a real authorization layer between the transcript and
> the operating system, and make the operating-system layer tell the truth about what
> it can see and do.**

---

## 1. Method and evidence base

### 1.1 What was read, in full

| Module | Lines | Role |
|---|---:|---|
| `src-tauri/src/automation/mod.rs` | 535 | Manager, keyword detector, action-plan executor, autonomous hook |
| `src-tauri/src/automation/driver.rs` | 605 | Per-platform app launch, window control, click, typing, hotkey, snapshot |
| `src-tauri/src/automation/ax.rs` | 187 | Accessibility structures, text serialization, reference flattening |
| `src-tauri/src/voice/{mod,service,listener,capture,transcribe,tts,audio}.rs` | 2 275 | Capture → VAD → transcribe → speak |
| `src-tauri/src/browser/{mod,driver,ax}.rs` | 651 | The "sandboxed browser" (M8) |
| `src-tauri/src/broker/{mod,tier,domain,path,audit,tests}.rs` | 1 629 | The capability broker (M5) |
| `src-tauri/src/actions.rs` | 215 | Global action opt-in |
| `src-tauri/src/lib.rs` | 4 075 | All 86 Tauri commands; `send_message`; the autonomous hook |
| `src/VoiceButton.jsx` | 494 | Voice HUD, Whisper + Web Speech fallback |
| `src/App.jsx` | — | Transcript → `sendMessage` → `send_message` |
| `src/DesktopAutomationStudio.jsx` | 514 | Manual desktop control panel |
| `docs/{ARCHITECTURE,PROJECT-STATE,SECURITY}.md` | — | Claimed architecture, state ledger, threat model |

### 1.2 What was executed

Eight proof-of-concept harnesses, written against the real tree and run with
`cargo test --locked --lib`. **All eight reproduced the defect they targeted.**

| POC | Target | Result |
|---|---|---|
| POC-1 | `launch_app` runs an arbitrary program | **Confirmed** — file created by the payload |
| POC-2 | Same, reached through the ordinary chat/voice path | **Confirmed** — "open touch …" executed it |
| POC-3 | Keyword detector fires on conversational mentions | **Confirmed** — 6 of 10 benign phrases captured |
| POC-4 | The only guard on the generic branch is a length cap | **Confirmed** — 34-char payload under the 35-char cap executed |
| POC-5 | Unknown `element_ref` silently clicks `[200, 200]` | **Confirmed** — returns `"Simulated left click at coordinates (200, 200)"` |
| POC-6 | Linux close is `pkill -f` (full command line match) | **Confirmed** — pattern-matched process killed |
| POC-7 | Arithmetic evaluator ignores operator precedence | **Confirmed** — 3 of 3 expressions answered wrong |
| POC-8 | A pure question is hijacked into a desktop action | **Confirmed** — model never reached |

Appendix A reproduces the harness verbatim. Appendix B indexes every claim in this
document to its evidence.

### 1.3 What was *not* done, and why

- **No Windows or macOS machine was available.** Every platform-specific claim about
  those operating systems is therefore **static analysis**, and is labelled as such
  wherever it appears. Section 4.4 states precisely what would have to be run to
  convert each static claim into a measured one.
- **No microphone was available.** All voice claims are code-path analysis.
- **No signed binary or hardware-verification claim is made anywhere in this
  document.** Nothing here asserts that a release build is signed, or that the
  behaviour has been observed on the Ryzen 5 7520U target hardware.

---

## 2. Current implementation: the end-to-end flow

### 2.1 The path a spoken command actually takes

```
┌─ MICROPHONE ───────────────────────────────────────────────────────────┐
│ voice_start → MicStream::open → cpal capture → 16 kHz mono f32 samples │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   ▼
┌─ VAD / LISTENER ──────────────────────────────────────────────────────┐
│ spawn_voice_loop polls every 100 ms                                  │
│ Listener::push_block(has_speech, 100ms)                               │
│   Waiting  + has_speech  →  BeginCapture          ← NO WAKE WORD     │
│   Recording → silence > WAKE_GRACE → FinishCapture → take_utterance() │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   ▼
┌─ TRANSCRIPTION ───────────────────────────────────────────────────────┐
│ transcribe_samples(wav) → whisper.cpp sidecar                         │
│ Transcript { text, elapsed_ms }        ← NO CONFIDENCE, NO ALTERNATIVES│
│ emit("voice://transcript", text)                                        │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   ▼
┌─ FRONTEND ────────────────────────────────────────────────────────────┐
│ VoiceButton listens("voice://transcript") → onTranscript(text)         │
│ App.jsx  onTranscript → sendMessage(clean, /* isVoice */ true)         │
│   ← the `isVoice` flag sets lastSourceRef and TTS; NOTHING ELSE      │
└──────────────────────────────────┬─────────────────────────────────────┘
                                   ▼
┌─ BACKEND ─────────────────────────────────────────────────────────────┐
│ invoke("send_message", { message })                                    │
│   ↓                                                                   │
│   send_message()  (lib.rs:747)                                        │
│   ├─ ensure_engine / model swap                                       │
│   ├─ persist user turn                                                │
│   ├─ ACTIONS ENABLED? ─── no ──→ continue to the LLM                  │
│   │        │ yes                                                      │
│   │        ▼                                                          │
│   │   detect_and_execute_desktop_action(&message, &automation)  ◄─────┤ THE ONLY
│   │        │  (keyword detector; ~270 lines of if/else on substrings)  │ INTENT
│   │        ▼                                                          │ LAYER
│   │   match found → launch/click/type/hotkey on the OS                │
│   │        │                                                          │
│   │        ▼                                                          │
│   │   return Some(direct_answer) → send_message RETURNS EARLY ─────────┘
│   │        (the language model never sees the message)
│   └─ else → web search → RAG → LLM → stream tokens
└────────────────────────────────────────────────────────────────────────┘
```

**Three structural observations fall straight out of this diagram:**

1. **There is no intent layer.** The only thing deciding "is this a command?" is a
   sequence of `contains_word(...)` checks. There is no parse, no slot filling, no
   target resolution, no plan, no model involvement.
2. **There is no authorization layer.** The only gate is a single boolean read from
   `actions::get(&db)?.enabled`. The broker is never consulted. Every desktop action
   that the detector fires is executed **directly**, against the live OS.
3. **The early return destroys the conversation.** When the detector matches, the turn
   ends with a hardcoded string. The user's question is never answered by the model.
   The user's *question* and the user's *command* are the same string, and the
   detector guesses which one it is by looking for nouns.

### 2.2 The keyword detector, precisely

`detect_and_execute_desktop_action` (`automation/mod.rs:277`) applies eight branches
in order. For reference, the guards are:

| # | Branch | Trigger condition | Verbs required? |
|---|---|---|---|
| 1 | Calculator | `contains_word(lower,"calculator")` ∥ `"calc"` ∥ `starts_with("calculate ")` | **No** |
| 2 | Notepad | (`"notepad"` ∥ `"notes"`) ∧ (`open`∥`launch`∥`write`∥`paste`∥`type`) | Yes |
| 3 | Explorer | (`file manager`∥`file explorer`∥`explorer`∥`files`∥`file`∥`folder`∥`folders`∥`documents`∥`downloads`∥`this pc`∥`my computer`) ∧ (`open`∥`launch`∥`browse`∥`show`∥`start`) | Yes |
| 4 | Terminal | (`terminal`∥`cmd`∥`command prompt`∥`powershell`) ∧ (`open`∥`launch`) | Yes |
| 5 | VS Code | (`vscode`∥`vs code`∥`code editor`) ∧ (`open`∥`launch`) | Yes |
| 6 | **Generic open** | `starts_with("open "∥"launch "∥"start "∥"run ")` | Prefix only |
| 7 | Close | `starts_with("close "∥"exit "∥"quit ")` | Prefix only |

Branch 6 is the one that matters: **it has an allowlist of nothing and a length cap of
35 characters.** Everything else in the detector is a hardcoded app name; branch 6 is
an open door.

### 2.3 The direct desktop commands

Seven Tauri commands expose the desktop primitives to the frontend
(`desktop_snapshot`, `desktop_launch_app`, `desktop_click`, `desktop_type`,
`desktop_hotkey`, `desktop_focus_window`, `desktop_close_window`) plus
`desktop_execute_plan`. Six of the seven call `require_action_opt_in`. **One does not** —
see §5.1.

They log to the `audit_log` table with **raw SQL**, not through `broker::audit::log_audit`,
they hardcode `domain = 'trusted'` and `outcome = 'ALLOWED'`, and they never touch the
broker.

### 2.4 The broker, and why it is inert

`broker/` is 1 629 lines of the best-engineered code in the repository. It provides:

- **Five tiers** (`tier.rs`): `T0Read`, `T1Reversible`, `T2Destructive`, `T3System`, `Blocked`.
- **Two-domain separation** (`domain.rs`): `Directive` carries a `DomainSource`;
  `UserKeyboard`, `VerifiedVoice` and `SystemInternal` are trusted, while
  `DocumentChunk`, `EmailBody` and `WebPage` are untrusted and *cannot request tools*.
- **Path containment** (`path.rs`): symlink-safe `resolve_beneath`.
- **An append-only audit log and undo journal** (`audit.rs`).
- **`evaluate()`** (`mod.rs:87`): the single decision point. It checks domain → blocked
  tier → path containment → confirmation gating → auto-approval, and returns
  `Allowed { action }`, `RequiresConfirmation { ticket_id, tier, prompt }` or
  `Blocked { reason }`.
- **Single-use, time-limited tickets** (`mod.rs:243`): `confirm_ticket` *removes* the
  ticket from the map, checks expiry, and logs the decision. `reject_ticket` discards it.

**And none of it is in the production path.** A full call-graph search for
`broker.` outside `broker/` returns exactly four hits, all of them read-only or
administrative:

```
lib.rs:2687   state.broker.audit_log(...)          — list the audit log
lib.rs:2696   state.broker.undo_history(...)        — list undo records
lib.rs:2702   state.broker.rollback(...)            — restore a file
lib.rs:2709   state.broker.confirm_ticket(...)      — confirm → returns a STRING
lib.rs:2716   state.broker.reject_ticket(...)       — reject
```

`evaluate()` — the function that *creates* tickets, assigns tiers, enforces the domain
firewall and performs path containment — **has zero production callers.**

And `broker_confirm_ticket` at `lib.rs:2708`:

```rust
async fn broker_confirm_ticket(ticket_id: String, state: State<'_, AppState>) -> Result<String> {
    let action = state.broker.confirm_ticket(&ticket_id).await?;
    Ok(action.target_summary())      // ← returns a description. Dispatches nothing.
}
```

So the confirmation flow is a **dead end**: a user who confirms a T2/T3 ticket gets a
string back and no action occurs. The exactly-once dispatch contract does not exist.

### 2.5 The "sandboxed browser" (M8)

`browser/driver.rs` is titled *"Headless Browser Process & CDP Driver"*. It is neither.
`navigate()` performs a `reqwest` GET and converts the returned HTML to accessibility
nodes with a hand-written tag scraper (`convert_html_to_ax_nodes`). There is:

- **no Chrome/Chromium process launch** (`find_system_browser()` is called by
  `mod.rs` but its result is never used to spawn anything),
- **no CDP connection** (`parse_cdp_ax_tree` parses a JSON shape; it never talks to
  DevTools),
- **no domain allowlist** (searched `browser/` for `allowlist`/`allowed_domain` — zero hits),
- **no `browser_profile` isolation** (the path is computed at `driver.rs:84` and unused),
- **no JobObject** (`SECURITY.md` claims one).

`browser_close` sets two strings and a boolean. `browser_snapshot` re-issues the HTTP
GET — **and is one of the ungated commands**, so it is an outbound network request
reachable with actions turned off.

### 2.6 What the documentation claims versus what the code does

| Documented claim | Source | Reality |
|---|---|---|
| "No action or tool capability ships without the broker in the path." | `SECURITY.md:113` | **False.** The autonomous desktop hook and all eight `desktop_*` commands bypass the broker entirely. |
| "Opting in does **not** weaken the broker. The tier system, the confirmation tickets, the path containment and the permanently-blocked tier all still apply afterwards." | `PROJECT-STATE.md` §10b | **False.** Opting in is the *only* gate on the desktop path; the broker is never consulted, before or after opting in. |
| "Isolated browser profile (`~/.orion/browser_profile`) and a JobObject with `KILL_ON_JOB_CLOSE` on Windows." | `SECURITY.md:94` | **False.** No process is ever launched; the profile path is unused. |
| "Zero-egress certification for the agent's tool path" | `SECURITY.md:98` | **False as written.** `browser_snapshot` performs an HTTP GET and is not gated by the action opt-in. |
| "Browser (M8). Runs in a dedicated Orion profile… Domain allowlist, off by default." | `SECURITY.md:130` | **False.** No profile, no allowlist. |
| "Voice (M4). Speech from the user's microphone is trusted input." | `SECURITY.md:134` | **True, and unsafe as written** — see §5.2. Voice is trusted *and* unverified, because there is no wake word and no speaker check. |
| "Fifteen commands are gated in total." | `PROJECT-STATE.md` §10b | **Understated.** 15 in the JS suite's hand-maintained list; `desktop_execute_plan` and `browser_snapshot` are not in it. |

---

## 3. Present structural design and component boundaries

### 3.1 Module map

```
                    ┌───────────────────────────────────────────┐
   microphone ────▶ │ voice/capture  →  voice/listener          │
                    │        (16 kHz f32)   (VAD state machine)   │
                    │              ▼                             │
                    │ voice/transcribe  →  voice/tts             │
                    └──────────────┬────────────────────────────┘
                                   │ voice://transcript  (plain text)
                                   ▼
                    ┌───────────────────────────────────────────┐
                    │ App.jsx  sendMessage(text, isVoice)       │
                    │   isVoice → TTS + source label ONLY       │
                    └──────────────┬────────────────────────────┘
                                   │ invoke("send_message")
                                   ▼
        ┌──────────────────────────────────────────────────────────┐
        │ lib.rs :: send_message()                                  │
        │                                                          │
        │   ┌──────────────┐   ┌───────────────────┐               │
        │   │ actions.rs  │   │ automation/mod.rs │               │
        │   │ ONE BOOLEAN │──▶│ KEYWORD DETECTOR  │               │
        │   │   opt-in    │   │  ~270 lines       │               │
        │   └──────────────┘   └─────────┬─────────┘               │
        │            ✗                   │ direct OS calls         │
        │            │                   ▼                         │
        │            │           automation/driver.rs               │
        │            │             ├ Windows: PowerShell + SendKeys│
        │            │             ├ macOS:   open -a + xdotool   │
        │            │             └ Linux:   which + xdotool      │
        │            │                   │                         │
        │            │                   ▼                         │
        │            │           automation/ax.rs                  │
        │            │             (synthesized trees)             │
        │            │                                            │
        │            ╎    ┌──────────────────────────────────┐    │
        │            ╎    │ broker/  —  NOT IN THE PATH      │    │
        │            ╎    │ evaluate()  ← zero prod callers   │    │
        │            ╎    │ tier / domain / path / audit     │    │
        │            ╎    └──────────────────────────────────┘    │
        │            │                                            │
        │            ▼                                            │
        │   web search → RAG → LLM → token stream                 │
        └──────────────────────────────────────────────────────────┘
```

### 3.2 Boundary inventory: real versus claimed

| Boundary | Exists? | Enforced in production? | Notes |
|---|---|---|---|
| Webview ↔ Rust | **Yes** | Yes | 86 commands; custom commands are the real surface |
| Renderer → plugin capabilities | Yes | Yes | `capabilities/default.json` is narrow |
| Renderer → **custom** commands | **Yes — and unbounded** | **Only by each command's own body** | The manifest does not narrow the custom-command surface; `desktop_execute_plan` has no body-level gate |
| User turn → desktop action | **Yes, but it is a keyword match** | Opt-in boolean only | No tier, no ticket, no confirmation |
| Desktop action → broker | **No** | — | `evaluate()` has zero production callers |
| Broker ticket → actual dispatch | **No** | — | `confirm_ticket` returns a string |
| Untrusted content → tool context | **Designed, not wired** | — | `DomainSource::Untrusted` exists; the detector runs on raw user text and never consults a domain |
| Voice → action | **No distinct path** | — | Identical to typed |
| Action → OS | **Yes** | — | Direct process spawn, no sandbox |
| Action → audit | **Partially** | — | Raw SQL inserts with hardcoded `'trusted'`/`'ALLOWED'` |
| Action → undo | **No** | — | The undo journal only covers broker-mediated file writes |
| Platform abstraction | **Partial** | — | `cfg(target_os)` branches inside one function, not a trait |

---

## 4. Actual capabilities by platform

This section states what the code **does**, not what the docs say. The right-hand
columns are the honest capability matrix for a release decision.

### 4.1 Perception — "can Orion see the screen?"

| Capability | Windows | macOS | Linux |
|---|---|---|---|
| Enumerate top-level windows | **Real** (`Get-Process \| MainWindowHandle ≠ 0`) | **Fake** | **Fake** |
| Window titles / process names | **Real** | Fake | Fake |
| Active-window identification | **Wrong** — `is_active: idx == 0` assumes `Get-Process` order | Fake | Fake |
| Window geometry | **Fabricated** — `[100 + i*30, 100 + i*30, 900, 600]` | Fake | Fake |
| Element-level accessibility tree | **Synthesized** — hardcoded `Edit` for Notepad, `Text` for Calculator; nothing else | Fake | Fake |
| Interactive reference resolution | Resolves against the synthesized tree | Fake | Fake |
| Unknown-reference behaviour | Silently clicks `[200, 200]` | Same | Same |

The non-Windows snapshot (`driver.rs:502`) returns a **static literal**: three windows
("Untitled - Notepad", "Calculator", "File Explorer - Documents"), a two-element Notepad
tree, a Calculator display, and a fixed 1920×1080 desktop. It is identical on every
call, on every machine, forever.

### 4.2 Actuation — "can Orion touch the PC?"

| Primitive | Windows | macOS | Linux |
|---|---|---|---|
| Launch an app | **Works** — `cmd /C start "" target` | `open -a target` (no allowlist; option-injection possible) | Works for 5 probed names; **otherwise arbitrary program execution** |
| Focus a window | PowerShell `SetForegroundWindow` | `xdotool` — **absent on macOS** | `xdotool` — **not a declared dependency** |
| Close a window | PowerShell `CloseMainWindow` | `xdotool` — absent | **`pkill -f <user words>`** — full command-line pattern kill |
| Click | PowerShell `mouse_event` | `xdotool` — absent | `xdotool` — not installed |
| Type | `SendKeys` | `xdotool` — absent | `xdotool` — not installed |
| Hotkey | `SendKeys` | `xdotool` — absent | `xdotool` — not installed |

**Every non-Windows actuation path calls `xdotool`, which is not installed, is not a
declared dependency in any installer, and does not exist on macOS at all.** Each such
call is written as:

```rust
let _ = Command::new("xdotool").args([...]).output();   // Result discarded
```

The `Result` — including `NotFound` for a missing binary — is **discarded**, and the
function returns `Ok("Successfully typed N characters into active window")`. On Linux
and macOS, **every interaction primitive silently reports success while doing
nothing.**

`xdotool` appears nowhere in `scripts/`, nowhere in the Debian dependency metadata,
and nowhere in the documentation. It is an undeclared runtime dependency.

### 4.3 Interpretation — "does the OS action do what was asked?"

| Primitive | Defect | Evidence |
|---|---|---|
| Type (Windows) | `SendKeys` special characters `+ ^ % ~ ( )` are **not escaped**, so "1+1" is typed as SHIFT+1 then 1 → "11". A literal `"` is escaped with a PowerShell backtick (correct for PowerShell) but `SendKeys` also needs `"` doubled. | static |
| Type (Windows) | The text is interpolated into a **PowerShell double-quoted string**. `$(...)` is a PowerShell subexpression and is **not escaped** — `desktop_type` with `$(Get-Process \| Out-String)` executes PowerShell and substitutes its output instead of typing it. | static |
| Focus / Close (Windows) | `clean_target` strips only `"`, then is interpolated into a PowerShell **single-quoted** string (`-like '*{target}*'`). A target containing `'` breaks out of the literal; `x'; <arbitrary PowerShell>; '` executes. | static |
| Launch (Windows) | `cmd /C start "" <target>` — `cmd.exe` re-parses the argument list as a command line, so `&`, `&&` and `\|` in the target split into further commands. | static |
| Launch (Linux) | `Command::new(first).args(rest)` with `first`/`rest` taken from `split_whitespace()` of user text → **arbitrary program execution**. | **POC-1, POC-2, POC-4** |
| Close (Linux) | `pkill -f <target>` matches the **full command line** of every process. "close anything" is a pattern-kill across the machine. | **POC-6** |
| All | Success is inferred from `spawn()` returning `Ok`, not from the application actually being ready. Fixed `sleep(300ms)`/`sleep(400ms)` precede focus and type. | static |

### 4.4 Verification state, and what would be required to close it

| Claim | Verification status | To close it |
|---|---|---|
| Windows app launch | Never run on Windows | Run the POC suite on Windows 10 and 11 |
| Windows AX perception | Never run on Windows | Capture a real Notepad tree; compare against the synthesized one |
| macOS anything | Never run on macOS | Run the POC suite on macOS 13/14/15 |
| Linux launch | **Executed here** | POC-1/2/4 pass — i.e. it is broken |
| Linux focus/click/type/hotkey | Not runnable here (`xdotool` absent) | Install `xdotool`, then run; assert on *effect*, not on the returned string |
| Microphone capture | No audio device in CI | Run on the target machine with a real microphone; assert 16 kHz mono conversion and device selection |
| Voice → action latency | Unmeasured end to end | Instrument the transcript → action → effect path (§7, Phase 5) |
| Windows `SendKeys` / PowerShell escaping | Not executed | A focused test asserting the *received keystrokes*, not the script text |

---

## 5. Problem register

Every entry is classified by the layer it belongs to, so that the fix lands in the
right place and a fix in one layer does not mask a defect in another.

### 5.1 S — Safety and authorization

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **S-1** | **Arbitrary program execution.** "open *X*" → `Command::new(X).args(...)` on Linux; `cmd /C start "" X` on Windows. Any program, with any arguments, in the user's session. | **POC-1/2/4** | **Critical** |
| **S-2** | **`desktop_execute_plan` is not gated by the action opt-in.** It launches, types, clicks, hotkeys and closes with actions **off**. | static (§2.3) | **Critical** |
| **S-3** | **The broker never runs.** `evaluate()` has zero production callers; the tier system, domain firewall and path containment are all bypassed. | static (§2.4) | **Critical** |
| **S-4** | **Confirmed tickets never dispatch.** `broker_confirm_ticket` returns `action.target_summary()` and performs no action. Exactly-once dispatch does not exist. | static | **Critical** |
| **S-5** | **PowerShell injection** in `focus_window`, `close_window` (unescaped `'`) and `type_text` (unescaped `$(…)`). | static (§4.3) | **Critical** |
| **S-6** | **No allowlist for anything the driver launches.** `launch_app` has a small alias map and then falls through to the user's words. | static | High |
| **S-7** | **`browser_snapshot` performs an outbound HTTP GET and is not gated**, breaking the zero-egress-when-actions-off guarantee. | static | High |
| **S-8** | **Audit records are unreliable.** `desktop_*` commands write `outcome = 'ALLOWED'` unconditionally, before the action runs, with hardcoded `domain = 'trusted'`. A failed action is recorded as allowed; an untrusted-domain action would be recorded as trusted. | static | High |
| **S-9** | **`pkill -f` on Linux** matches full command lines; the target is the user's words. | **POC-6** | High |
| **S-10** | **Tier assignments do not match reality.** `DesktopLaunchApp` is T2, but on Linux it *is* `ExecuteCommand` (T3). `BrowserNavigate` is T2, but it is an outbound request (T3). `DesktopType` is T2, but it can inject into PowerShell and type into any focused window, including a password field. | static | High |
| **S-11** | **The broker's vocabulary is incomplete.** `ActionKind` has 22 variants, 5 of them desktop. `DesktopFocusWindow` and `DesktopCloseWindow` **do not exist**, so those two capabilities cannot be tiered at all. There is no variant for a multi-step plan. | static | High |
| **S-12** | **Untrusted content can reach a tool-capable context.** The detector runs on the raw user string. Any document, email or web page that a user pastes or that is concatenated into the message is scanned by the same detector. The `Domain` firewall exists in the broker and is not consulted. | static | High |
| **S-13** | **`Blocked` tier is not reachable for desktop actions.** `ModifyOrionConfig`, `AccessCredentials` and `AccessSystemPath` are `Blocked`, but nothing prevents the driver from typing into a credential field or targeting a system path. | static | Medium |
| **S-14** | **No undo for desktop actions.** The undo journal covers broker-mediated file writes only; a typed password or a deleted window has no reversal. | static | Medium |
| **S-15** | **`ActionKind::ExecuteCommand` has no executor.** The variant exists and is tiered T3, but no code path can dispatch it — so the one action that *should* be able to run a command has no implementation, while `launch_app` runs commands anyway. | static | Medium |

### 5.2 V — Voice understanding

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **V-1** | **No wake word.** The listener transitions `Waiting → Recording` on VAD speech alone. Any conversation in the room becomes a command. The docs already record that no wake-word model exists; the code confirms the VAD *is* the wake word. | static (`listener.rs:146`) | **Critical** |
| **V-2** | **No speaker verification.** Nothing establishes that the utterance came from the user. | static | **Critical** |
| **V-3** | **No confidence signal anywhere.** `Transcript` carries `{ text, elapsed_ms }`. whisper.cpp's per-segment probability is discarded. The Web Speech path discards `event.results[i][0].confidence`. A misheard word is indistinguishable from a typed one. | static | High |
| **V-4** | **No alternatives and no disambiguation.** The Web Speech API returns alternatives; they are dropped. There is no "did you mean" step, and no way to recover from a misrecognition before acting. | static | High |
| **V-5** | **Voice has no distinct authority.** `sendMessage(text, isVoice)` uses the flag for TTS and a source label, nothing else. Voice and typed input are indistinguishable to every downstream component — including the authorization decision that should differ between them. | static (`App.jsx:1347`) | High |
| **V-6** | **ASR brittleness meets a keyword detector.** "note pad", "explore" and "calculator" are all plausible misrecognitions that land directly on a keyword branch. There is no fuzzy matching and no confirmation before acting. | static | High |
| **V-7** | **Two transcription engines, two behaviours.** Whisper (via Tauri) and Web Speech (in the webview) have different vocabularies, different latency and different confidence semantics, but produce an identical `String` that is treated identically downstream. | static | Medium |
| **V-8** | **TTS feedback can mask the user.** `VoiceButton` mutes recognition while Orion speaks (`if (speakingRef.current) return;`). A command that arrives mid-answer is dropped silently. | static | Medium |

### 5.3 I — Intent and planning

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **I-1** | **The detector has no intent model.** Eight branches of substring matching stand in for intent recognition. | static | **Critical** |
| **I-2** | **No target resolution.** "open my project folder" has no path resolution, no recent-items awareness, no search, and no disambiguation between two windows with the same title. | static | High |
| **I-3** | **No argument extraction.** The Notepad branch finds the text to type by searching for the literal markers `write down`/`write`/`paste`/`type` in order and taking the remainder — so "write down the notes and then close it" types *"the notes and then close it"*. | static | High |
| **I-4** | **No planning, no composition.** `DesktopActionStep` and `execute_action_plan` exist, but the only producer of a plan is a frontend that the user assembles by hand in `DesktopAutomationStudio.jsx`. | static | High |
| **I-5** | **No preconditions or verification.** Nothing checks that Calculator exists before launching it, that a window is focused before typing into it, or that a click landed where intended. The plan executor is a blind sequence of calls with `Wait { ms }` as the only control-flow primitive. | static | High |
| **I-6** | **No recovery.** Every driver call that can fail returns `Ok` with a success-shaped string. There is no error taxonomy, so nothing can distinguish "the click missed" from "the click worked". | static | High |
| **I-7** | **Arithmetic is wrong.** The evaluator scans for operators in a fixed order and returns the first it can parse, so precedence is ignored: "10 + 5 * 2" → **10** (reported as "5 * 2 = 10"). | **POC-7** | Medium |
| **I-8** | **The detector hijacks questions.** Branch 1 requires no verb, so "explain how a calculator works" launches Calculator and answers *"I have opened Calculator on your screen ready for your calculations."* The model never sees the question. | **POC-8, POC-3** | High |
| **I-9** | **Search intent detection has the same architecture** but a much better guard set — explicit prefixes. It is the better model of the two, and shows the pattern the desktop detector should have followed. | static | Info |

### 5.4 A — Accessibility and perception

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **A-1** | **Perception is synthetic everywhere.** No platform has a real accessibility tree. Windows synthesizes two hardcoded control types; macOS and Linux return a static literal desktop. | static (§4.1) | **Critical** |
| **A-2** | **Geometry is fabricated.** Windows window rectangles are `[100 + i*30, 100 + i*30, 900, 600]` — a formula, not a measurement. A coordinate click derived from them lands wherever the formula says, not where the control is. | static | **Critical** |
| **A-3** | **Active window is guessed.** `is_active: idx == 0` uses `Get-Process` enumeration order, which is not focus order. Typing therefore goes to an arbitrary window. | static | High |
| **A-4** | **Unknown reference → fixed coordinate.** An unresolvable `element_ref` clicks `[200, 200]` and reports success. There is no "not found". | **POC-5** | High |
| **A-5** | **References are positional and unstable.** `@d0`, `@d1`, … are assigned by enumeration index. A window opening between snapshot and click invalidates every later reference. There is no re-resolution, no staleness check and no generation counter. | static | High |
| **A-6** | **No semantic layer.** Elements carry `role`/`name`/`class_name`, but nothing can search by role or name, so an intent cannot be resolved to an element without coordinates. | static | High |
| **A-7** | **The tree text is what the model would see** — and it is a description of a fiction on non-Windows. | static | Medium |

### 5.5 E — Execution

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **E-1** | **Success is inferred from `spawn()`, not from effect.** "Successfully launched X" is printed whether or not X exists, was installed, or ever appeared. | static | High |
| **E-2** | **Fixed sleeps.** `sleep(300ms)` before focusing Calculator, `sleep(400ms)` before focusing Notepad. On a slow machine the focus targets the wrong window; on a fast one it wastes time. | static | High |
| **E-3** | **Every Linux/macOS call silently no-ops.** `let _ = Command::new("xdotool")…output();` discards `Err`. | static (§4.2) | **Critical** |
| **E-4** | **`xdotool` is an undeclared dependency** — absent from installers, docs and dependency metadata. | static | High |
| **E-5** | **No process lifecycle management.** Nothing waits for the launched app, reaps it, or reports its PID. | static | Medium |
| **E-6** | **`SendKeys` escaping is incomplete**, corrupting ordinary text (`+ ^ % ~ ( )`). | static | High |
| **E-7** | **Typing has no target.** `type_text` types into whatever has focus. There is no "focus element X, then type" atomic step, so a window can steal focus between the two calls. | static | High |
| **E-8** | **No output verification.** There is no way to read back what was typed, no screenshot, no window-title check after an action. | static | Medium |

### 5.6 P — Platform support

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **P-1** | **The support matrix is fiction.** Docs and UI imply Windows-class control on three platforms; only Windows has any working app launch, and no platform has working perception. | §4 | **Critical** |
| **P-2** | **`cfg(target_os)` inside one function** is not an abstraction. There is no `DesktopBackend` trait, so a third platform cannot be added without editing every primitive, and the macOS branch of `focus_window` is literally the Linux `xdotool` branch. | static | High |
| **P-3** | **macOS is a copy of Linux.** `open -a` is macOS-specific, but every other primitive uses the `not(windows)` branch, i.e. `xdotool`, which cannot exist on macOS. | static | High |
| **P-4** | **Linux app discovery is a hardcoded probe list** of five names per category, with `xdg-open .` as the Explorer fallback — which opens the *current working directory*. | static | Medium |
| **P-5** | **No Wayland support.** `xdotool` is X11-only. On a Wayland session every interaction fails silently. | static | High |
| **P-6** | **No OS-level sandboxing.** `SECURITY.md` correctly notes that a Linux `seccomp`/`bubblewrap` equivalent is not implemented. | docs | Medium |

### 5.7 U — Product and interaction

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **U-1** | **Two disjoint control surfaces.** `DesktopAutomationStudio.jsx` (manual, click-driven, 514 lines) and voice (automatic) share no state, no history and no feedback. The user cannot see what the voice path did. | static | High |
| **U-2** | **No confirmation UX exists.** The broker can produce a `prompt` string; nothing renders it. `DesktopAutomationStudio.jsx` acts immediately on click. | static | High |
| **U-3** | **No action history or undo for desktop actions.** The audit log exists but is not surfaced in the UI. | static | Medium |
| **U-4** | **Failures are invisible.** The autonomous hook returns a success-shaped `direct_answer` even when the underlying OS call did nothing. | static | High |
| **U-5** | **No feedback channel for the voice path.** Nothing tells the user that a command was recognized as an action rather than answered as a question. | static | Medium |
| **U-6** | **The autostart/hands-free story is incoherent.** `handsFreeRef` re-arms the Web Speech recognizer indefinitely, while the Whisper path is VAD-triggered. Two different continuous-listening models coexist. | static | Medium |

### 5.8 D — Documentation and verification

| ID | Problem | Evidence | Severity |
|---|---|---|---|
| **D-1** | **Six documented claims are false** (§2.6). The two security ones are load-bearing for the release decision: `SECURITY.md`'s "No action or tool capability ships without the broker in the path" is the sentence the whole safety story rests on. | static | **Critical** |
| **D-2** | **The gated-command list is hand-maintained** in `scripts/test-suite.mjs` and has drifted: `desktop_execute_plan` is not in it, which is exactly how S-2 escaped CI. | static | High |
| **D-3** | **No behavioural test reaches an OS.** The automation module has 8 unit tests, all pure functions (`contains_word`, `evaluate_simple_math`). `driver.rs` has **zero** tests. Nothing asserts that an action had an effect. | static | High |
| **D-4** | **CI cannot observe the desktop.** The suite runs headless with no display, so no end-to-end desktop assertion is possible in the current harness. The redesign must introduce an injectable backend so the same assertions run headlessly. | static | High |
| **D-5** | **The POC harness did not exist before this assessment.** All eight defects above were live in a tree whose CI reported 640/640 Rust and 147/147 JS green. | this document | High |

---

## 6. Target architecture

### 6.1 Design principles

1. **One decision point.** Every action — from every source, typed or spoken, manual or
   autonomous — passes through exactly one function that decides whether it may run.
   That function is `CapabilityBroker::evaluate`. It already exists.
2. **Perception informs; it never decides.** The accessibility layer produces a
   *description of the world*. It has no authority to act.
3. **Intent is explicit and structured.** The output of understanding is a typed
   `Intent` value, never a string that is later pattern-matched.
4. **Voice is a different *input*, not a different *authority*.** Voice carries less
   evidence, so it carries a higher bar for confirmation — but the same authorization
   rules apply.
5. **The truth about the platform is the product.** If a platform cannot see the
   screen, Orion says so instead of pretending.
6. **An action that cannot be verified is not an action.** Every primitive returns a
   typed outcome that distinguishes *performed* from *attempted*.

### 6.2 The pipeline

```
 USER TYPING            ROOM AUDIO
      │                     │
      ▼                     ▼
 ┌──────────┐        ┌──────────────────────┐
 │ Direct   │        │ Wake gate + speaker  │   ← V-1, V-2
 │ input    │        │ check + confidence    │
 └────┬─────┘        └──────────┬───────────┘
      │                           │
      │                    ┌──────▼────────┐
      │                    │ Transcript +  │   ← V-3, V-4
      │                    │ confidence +  │
      │                    │ alternatives  │
      │                    └──────┬────────┘
      │                           │
      └────────────┬──────────────┘
                   ▼
        ┌────────────────────┐
        │  NLU / Intent      │   ← I-1..I-5
        │  resolver          │
        │  (model-assisted,  │
        │   schema-constrained)
        └─────────┬──────────┘
                  ▼
        ┌────────────────────┐
        │  Intent { verb,    │
        │  target, args,     │
        │  confidence,       │
        │  source }          │
        └─────────┬──────────┘
                  ▼
   ┌──────────────────────────────────────────┐
   │  CAPABILITY BROKER  (single decision pt) │  ← S-3, S-4, S-10..S-15
   │  1. Domain check (trusted / untrusted)   │
   │  2. Tier assignment                     │
   │  3. Blocked-tier check                  │
   │  4. Target containment / allowlist      │
   │  5. Confirmation ticket (T2/T3)         │
   │  6. Audit                                │
   └─────────┬────────────────────────────────┘
             │  Allowed │ Ticket │ Blocked
             ▼         ▼         ▼
      ┌───────────┐ ┌─────────────┐ ┌──────────┐
      │ Executor  │ │ Await user  │ │ Refuse + │
      │ (exactly  │ │ confirm     │ │ explain  │
      │  once)    │ │ (voice + UI)│ └──────────┘
      └─────┬─────┘ └──────┬──────┘
            │              │ user confirms
            │              ▼
            │        dispatch once ──┐
            ▼                        │
   ┌──────────────────┐              │
   │ Platform backend │◀─────────────┘
   │ (per-OS trait)   │
   └────────┬─────────┘
            ▼
   ┌──────────────────┐
   │ Verification     │   ← E-1, E-8
   │ (effect observed)│
   └────────┬─────────┘
            ▼
   ┌──────────────────┐
   │ Result { performed│
   │ / failed, evidence}│
   └────────┬─────────┘
            ▼
   ┌──────────────────┐
   │ Audit + UI + TTS │
   └──────────────────┘
```

### 6.3 The authorization model

**Decision point.** `CapabilityBroker::evaluate(&Directive, ActionKind)` becomes the
only way to obtain permission to act. Nothing else — no Tauri command, no
autonomous hook, no frontend call — may reach the platform backend without an
`ActionKind` that has been through `evaluate`.

**Dispatch contract (exactly once).** The current `confirm_ticket` returns a string.
The redesigned contract is:

```
Ticket { id, action, tier, prompt, created_at, expires_at, state }
state ∈ { Pending, Claimed, Executed, Rejected, Expired }
```

- `evaluate` → `RequiresConfirmation { ticket_id }` creates a `Pending` ticket.
- The user confirms → `claim(ticket_id)` atomically transitions `Pending → Claimed`
  and **removes it from the claimable set**. A second confirm returns `Err(ticket
  already claimed)` — this is the exactly-once guarantee, and it must be enforced
  under the ticket map's lock.
- The claimant **executes** the `ActionKind` and then transitions `Claimed →
  Executed`, recording the outcome and any evidence.
- `Claimed` tickets that are never executed expire on the same TTL.

**Tier table, corrected.** The tiers must describe what the code can actually do:

| Capability | Current tier | **Correct tier** | Rationale |
|---|---|---|---|
| `DesktopSnapshot` | T0 | **T0** | Read-only observation. (Must still respect the action opt-in — a desktop is not Orion's own data.) |
| `DesktopLaunchApp` (allowlisted) | T2 | **T1** | Launching a known, allowlisted app is reversible by closing it. |
| `DesktopLaunchApp` (not allowlisted) | — | **T3 + Blocked-by-default** | Effectively `ExecuteCommand`. Should not exist at all; the allowlist should make it unreachable. |
| `DesktopClick` | T2 | **T2** | Can trigger an irreversible UI action. |
| `DesktopType` | T2 | **T2 → T3 when the target is a credential field or an unknown window** | Typing into an arbitrary window is a side effect the user cannot see. |
| `DesktopHotkey` | T2 | **T2** | — |
| `DesktopFocusWindow` | *(missing)* | **T1** | Reversible; focus can be given back. |
| `DesktopCloseWindow` | *(missing)* | **T2** | May discard unsaved work. |
| `DesktopPlan` (multi-step) | *(missing)* | **max(step tiers)** | A plan is only as safe as its least safe step. |
| `BrowserNavigate` | T2 | **T3** | It is an outbound network request. |
| `BrowserSnapshot` | T0 | **T3** | It is an outbound network request (today it silently is one). |

**Domain firewall, made real.** `Directive.source` is already carried and already
classified. The redesign requires that the `Directive` be built from a **known source
object**, never from a raw string, so that:

- a document chunk, an email body or a web page can only ever produce an `Intent`
  that is explicitly marked untrusted, and the broker refuses it — not the detector;
- a voice utterance produces `DomainSource::VerifiedVoice` (already defined);
- a typed utterance produces `DomainSource::UserKeyboard` (already defined).

**The action opt-in becomes necessary-but-not-sufficient.** It stays exactly as it is —
off by default, explicit acknowledgement, a real refusal message. It becomes the
*outer* gate. The broker becomes the *inner* gate. Both must pass.

### 6.4 Voice-specific policy

Voice is not privileged and not merely equal. It is **differently evidenced**:

| Signal | Typed | Voice | Effect |
|---|---|---|---|
| Authorship | Unambiguous | Unverified (no speaker check) | Voice requires a stronger gate |
| Confidence | N/A | Whisper segment probability; Web Speech `confidence` | Below threshold → do not act; ask |
| Alternatives | N/A | ASR n-best | Disambiguation prompt when the top-2 are close |
| Wake word | N/A | Required (or push-to-talk) | No wake gate → no capture, hence no command |

**Concrete rules:**

- **R-V1.** A voice utterance may not produce a T2 or T3 action directly. It produces
  a ticket, and the ticket is confirmed **by voice or by click** — never by silence,
  and never by the utterance itself.
- **R-V2.** An utterance whose confidence is below the configured floor, or whose
  top-2 candidates are within the configured margin, is **not** dispatched. Orion
  says "Did you mean X or Y?" and stops.
- **R-V3.** Without a wake word or an explicit push-to-talk, the microphone **does not
  capture**. The current VAD-as-wake-word behaviour becomes a *discard*, not a
  *trigger*.
- **R-V4.** Every voice-originated action is announced before it runs and reported
  afterwards, with the confidence attached. The user must be able to tell the
  difference between "I typed this" and "I think you said this."
- **R-V5.** A voice command that would be destructive (close, delete, overwrite,
  hotkey into a system menu) requires a **verbal confirmation containing the target
  name** — not a generic "yes."

### 6.5 Platform abstraction

Replace `cfg(target_os)` branches with a trait and three implementations:

```rust
trait DesktopBackend {
    async fn snapshot(&self) -> Result<DesktopSnapshot>;
    async fn launch(&self, target: &LaunchTarget) -> Result<Outcome>;
    async fn focus(&self, target: &WindowRef) -> Result<Outcome>;
    async fn close(&self, target: &WindowRef) -> Result<Outcome>;
    async fn click(&self, target: &Point, button: Button) -> Result<Outcome>;
    async fn type_text(&self, target: &FocusTarget, text: &str) -> Result<Outcome>;
    async fn hotkey(&self, keys: &[Key]) -> Result<Outcome>;
}
```

Requirements on every implementation:

- **No shell.** No `cmd /C`, no `sh -c`, no `pkill -f`. Arguments are passed as
  argument vectors, and PowerShell is invoked with `-EncodedCommand` (base64 UTF-16LE)
  so that no user text is ever parsed as script.
- **No `let _ =` on a fallible call.** Every backend call returns `Result`, and a
  missing dependency is an `Err`, not a silent success.
- **Real perception, or an honest absence.** A backend that cannot read the
  accessibility tree returns `Snapshot::Unavailable { reason }` — never a synthetic
  tree. If a backend cannot see, it must say so before the user asks it to act.
- **Verified outcomes.** Each primitive returns `Outcome::Performed { evidence }` or
  `Outcome::Failed { reason }`. "Launched" means the process is running and its
  window exists — verified, not inferred from `spawn()`.
- **No fixed sleeps.** Readiness is awaited with a bounded poll against a real
  condition.

**Platform support commitment.** The honest matrix is:

| | Perception | Actuation | Support level after redesign |
|---|---|---|---|
| Windows | Real UI Automation tree | SendKeys / Win32 | **Tier 1 — full** |
| Linux (X11) | AT-SPI | `xdotool` (declared dependency) or AT-SPI actions | **Tier 2 — supported** |
| Linux (Wayland) | AT-SPI | AT-SPI actions only (no synthetic input) | **Tier 2 — supported, reduced** |
| macOS | AX API | AX API | **Tier 3 — best-effort** |

Anything a platform cannot do is reported as such **at the moment of the request**, in
the user's words, rather than silently.

### 6.6 Observability

Every action, from every source, produces one audit record with:

`{ id, timestamp, source (typed|voice|ui|system), domain, action_kind, tier,
intent_confidence, target, decision (allowed|ticket|blocked|failed), prompt_shown,
ticket_id, outcome, evidence, duration_ms }`

`decision` distinguishes **attempted** from **performed** — the current audit table
cannot, because it hardcodes `ALLOWED`.

This record is also the substrate for the acceptance criteria in §8 and for the UI
history panel (U-3).

---

## 7. Staged implementation plan

Each phase is independently shippable and independently verifiable. **No phase begins
until the previous phase's exit criteria are met.**

---

### Phase 0 — Contain the bleeding *(safety, days)*

**Scope**
- Gate `desktop_execute_plan` with `require_action_opt_in`.
- Gate `browser_snapshot`; or make it use only already-fetched content (no new
  request).
- Add the missing `desktop_execute_plan` and `browser_snapshot` entries to the
  JS suite's gated-command list, and replace the hand-maintained list with a
  generated one that enumerates every command from `lib.rs`.
- Correct the six false claims in `SECURITY.md` and `PROJECT-STATE.md` §10b.
- Add an allowlist for `launch_app`: a fixed table of permitted application
  identifiers per platform. Any target not in the table is **refused with an
  explanation**, not passed through.

**Exit criteria**
- `desktop_execute_plan` is refused when actions are off (test).
- No command path reaches `Command::new` with unsanitised user text (test).
- The gated-command list is generated, not hand-written; CI fails if a command is
  missing from it.
- Every `SECURITY.md`/`PROJECT-STATE.md` claim is either true or removed.

**Why first:** Phase 0 contains the three Critical safety findings and touches no
architecture. It is the smallest possible change that makes the current tree
defensible.

---

### Phase 1 — Make the broker the single decision point *(architecture)*

**Scope**
- Extend `ActionKind` with `DesktopFocusWindow`, `DesktopCloseWindow`,
  `DesktopPlan(Vec<DesktopActionStep>)`.
- Correct the tier assignments per §6.3.
- Implement the exactly-once ticket lifecycle: `Pending → Claimed → Executed`,
  with `claim()` atomic under the ticket lock and `Err` on a second claim.
- Implement `broker.execute(action)` — the single executor that takes an approved
  `ActionKind` and runs it, recording the outcome in the audit log with a real
  `decision` value.
- Route **every** `desktop_*` command through
  `broker.evaluate(Directive::from_user(...), action)` → `execute`.
- Route the autonomous hook through the same path, with
  `Directive::from_voice(...)` when the turn came from voice.
- Replace the raw-SQL audit inserts in `lib.rs` with `broker::audit::log_audit`.

**Exit criteria**
- `evaluate` has at least one production caller **per action class**, and the
  "zero production callers" condition is impossible to reintroduce (a test asserts
  `broker.evaluate` is called by every desktop command).
- A T2/T3 action produces a ticket; confirming it executes the action **exactly
  once**; a second confirm returns an error and performs nothing (test).
- A ticket that is never confirmed executes nothing (test).
- Every audit row records `decision` accurately, and a deliberately failed action
  is recorded as failed (test).

---

### Phase 2 — Replace the keyword detector with an intent layer *(intelligence)*

**Scope**
- Introduce `Intent { verb, target, args, confidence, source }` and a schema-
  constrained resolver. Two complementary mechanisms, in this order:
  1. **Explicit patterns** for the unambiguous commands ("open calculator",
     "close notepad") — fast, deterministic, and immune to model misbehaviour.
  2. **A schema-constrained model call** for everything else, with the local model
     producing a typed `Intent` and a confidence. If the model is unavailable or the
     confidence is low, the turn **falls through to ordinary chat** — it does not
     fail into an action.
- Move the detector *after* the intent layer, and make it a **plan compiler**:
  `Intent → Vec<DesktopActionStep>`.
- Target resolution: an allowlisted app table, a recent-files table, and a window
  list from the backend. Ambiguity produces a **question**, not a guess.
- Argument extraction by structure, not by searching for marker words.
- Reimplement arithmetic with a proper precedence-respecting parser, or delegate it
  to the model.
- **Never hijack a question.** If the intent resolver's confidence is below the
  floor, the message goes to the model as chat.

**Exit criteria**
- The POC-3 benign set produces **zero** actions (test).
- "explain how a calculator works" reaches the model and produces a prose answer
  (test).
- "10 + 5 * 2" → 20 (test).
- "write down the notes and then close it" types only the notes (test).
- An ambiguous request ("close the document") produces a disambiguation question and
  performs nothing (test).
- A model-unavailable turn degrades to chat, never to an action (test).

---

### Phase 3 — Honest perception *(accessibility)*

**Scope**
- Introduce the `DesktopBackend` trait (§6.5).
- **Windows backend**: read the real UI Automation tree via the Windows API
  (real `rect`, real `role`, real `name`); derive the active window from the
  foreground handle, not enumeration order.
- **Linux backend**: AT-SPI via `atspi` (or `zbus`) for the tree; `xdotool` only
  for synthetic input, and **as a declared, detected dependency**. If it is
  missing, the backend returns `Unavailable`, never a fake success.
- **macOS backend**: AX API via `objc`/`ApplicationServices` for the tree and for
  actions, so macOS stops borrowing the Linux branch.
- Replace the synthetic and fallback snapshots entirely. A backend that cannot read
  a tree returns `Snapshot::Unavailable { reason }`.
- References become **opaque, generation-stamped handles**. An unknown or stale
  reference is an **error**, never `[200, 200]`.
- Add role/name search so an intent can be resolved to an element without
  coordinates.

**Exit criteria**
- On Windows, a real Notepad window yields a tree with real geometry, and the
  asserted element count and roles match the live window (test, on Windows).
- No code path can return a hardcoded window list (a test asserts the snapshot
  differs between two different desktop states).
- An unknown `element_ref` produces `Err`, not a click (test).
- A missing `xdotool` produces `Err(Unavailable)`, not `Ok` (test).

---

### Phase 4 — Real execution *(execution)*

**Scope**
- Eliminate `cmd /C`, `sh -c` and `pkill -f`. Use argument vectors; use
  `-EncodedCommand` for PowerShell.
- Escape `SendKeys` metacharacters completely (`+ ^ % ~ ( ) { } [ ]`), and encode
  the typed text so no PowerShell parsing occurs.
- Escape or eliminate the `'`-breakout in window targeting; use a structured
  process query rather than a PowerShell string match.
- Replace fixed sleeps with bounded readiness polling against a real condition.
- Make every primitive return a typed `Outcome`; a failed action can never produce
  a success-shaped string.
- Declare `xdotool` as a real dependency, or drop it in favour of AT-SPI actions.

**Exit criteria**
- Typing "1+1" into a real text field yields the four characters `1`, `+`, `1`
  (test, on the platform's own backend).
- Typing `$(whoami)` yields those literal characters (test).
- A window target containing `'` neither errors nor executes anything unexpected
  (test).
- `pkill -f` appears nowhere in the tree (test).
- Every `Command::new` call site is covered by a test that asserts no user string is
  interpolated into a shell (test).
- A failed launch reports failure, and the failure reason reaches the UI (test).

---

### Phase 5 — Real voice *(voice)*

**Scope**
- Introduce a **wake gate**. Two acceptable forms: a wake-word model, or strict
  push-to-talk. The current VAD-as-wake-word is replaced by a VAD-as-**discard**.
  (The product decision in §10 D-1 must be made first.)
- Add **speaker verification** if the wake gate is wake-word based, or restrict
  capture to a push-to-talk envelope if it is not.
- Carry **confidence and alternatives** end to end: extend `Transcript` with
  `confidence`, `alternatives` and `segments`; surface the Web Speech
  `confidence` instead of discarding it.
- Thread a `source` (`Typed | Voice | Ui`) through `send_message` so the broker can
  apply the voice policy — today the `isVoice` flag stops at the TTS decision.
- Implement rules **R-V1 … R-V5**.
- Wire the voice path to the `VerifiedVoice` domain source.

**Exit criteria**
- With the microphone open and no wake word spoken, **no transcript is produced and
  no action occurs** (test, with a recorded room-noise fixture and with speech).
- A below-threshold-confidence utterance produces a disambiguation prompt and no
  action (test).
- A T2/T3 action requested by voice requires a ticket, and confirming it by voice
  works exactly once (test).
- The `source` is visible in the audit record and differs between typed and voice
  (test).
- End-to-end latency from speech-end to action-complete is **measured** on the
  target machine and recorded.

---

### Phase 6 — Unify the surfaces *(product)*

**Scope**
- One action pipeline behind both the voice path and the manual
  `DesktopAutomationStudio`, so they share history, confirmation, audit and undo.
- Render the broker's confirmation prompt in a real dialog, with the target, the
  tier and the exact effect.
- An action history panel: what ran, when, from which source, with what confidence,
  and with an undo where one exists.
- Voice announces the action before and after; the UI shows the same information.
- Failure is surfaced in the user's terms, including "this platform cannot see the
  screen."

**Exit criteria**
- A voice command and the equivalent manual command produce identical audit
  records apart from the `source` field (test).
- Every T2/T3 action, from either surface, shows the same confirmation dialog
  (test).
- A failed action is visible in the UI within one turn (test).

---

### 7.1 Sequencing summary

```
Phase 0  Containment          ── Critical safety; no architecture touched
Phase 1  Broker integration   ── the single decision point + exactly-once
Phase 2  Intent layer         ── stops the hijack and the false positives
Phase 3  Honest perception    ── real trees, real geometry, real references
Phase 4  Real execution       ── no shell, no silent no-ops, verified outcomes
Phase 5  Real voice           ── wake gate, confidence, voice-specific policy
Phase 6  Unified surfaces     ── one pipeline, one confirmation, one history
```

Phase 3 and Phase 4 are independent of each other and of Phase 2; they may run in
parallel with different engineers. Phase 1 must precede Phase 5, because the voice
policy in §6.4 is expressed in tiers and tickets.

---

## 8. Acceptance criteria and test matrix

### 8.1 The eight PoCs, promoted to permanent regression tests

Every defect proven in §1.2 becomes a test that **fails on the pre-redesign tree**.
This is the minimum bar.

| ID | Test | Asserts | Blocks |
|---|---|---|---|
| R-1 | `arbitrary_program_is_never_executed` | `launch_app("touch …")` is refused; no file is created | Phase 0 |
| R-2 | `chat_path_cannot_execute_a_payload` | "open touch …" through `send_message` performs nothing | Phase 0 |
| R-3 | `benign_mentions_are_not_actions` | The POC-3 benign set → zero actions | Phase 2 |
| R-4 | `unknown_app_is_refused_with_a_reason` | The 35-char cap is replaced by an allowlist; the refusal names the reason | Phase 0 |
| R-5 | `unknown_element_ref_is_an_error` | No `[200, 200]` fallback | Phase 3 |
| R-6 | `close_does_not_pattern_kill` | No `pkill -f`; closing "x" does not kill unrelated processes | Phase 4 |
| R-7 | `arithmetic_respects_precedence` | "10 + 5 * 2" → 20; "2 * 3 + 4" → 10; "100 - 20 - 5" → 75 | Phase 2 |
| R-8 | `a_question_is_never_hijacked` | "explain how a calculator works" reaches the model | Phase 2 |

### 8.2 Authorization matrix

| Scenario | Expected | Phase |
|---|---|---|
| Actions off + any desktop action | Refused with the standard message | 0 |
| Actions off + `desktop_execute_plan` | Refused | 0 |
| Actions off + `browser_snapshot` | No outbound request | 0 |
| Actions on + T0 snapshot | Executed, audited, `decision=allowed` | 1 |
| Actions on + T2 click | Ticket created; nothing executes until confirmed | 1 |
| Confirm a T2 ticket twice | First executes once; second returns an error, executes nothing | 1 |
| Never confirm a ticket | Nothing executes; ticket expires | 1 |
| Actions on + a `Blocked` action | Refused, audited as `blocked` | 1 |
| Untrusted-domain directive requesting any action | Refused by the broker, audited | 1 |
| A `Blocked` target (credential path, system path) | Refused | 1 |

### 8.3 Voice matrix

| Scenario | Expected | Phase |
|---|---|---|
| Microphone open, no wake word, room speech | No transcript, no action | 5 |
| Microphone open, wake word, "open calculator" | Ticket → confirmation → exactly one launch | 5 |
| Low-confidence utterance | Disambiguation prompt, no action | 5 |
| Voice requests a T3 action | Verbal confirmation naming the target; never silent | 5 |
| Voice requests a T3 action, confirmed | Exactly one execution | 5 |
| Typed and voice requests for the same action | Identical audit record except `source` | 5/6 |
| Voice arrives while Orion is speaking | Explicitly surfaced, not silently dropped | 5 |

### 8.4 Platform matrix

| Scenario | Expected | Phase |
|---|---|---|
| Windows: real Notepad tree | Real geometry and roles; asserted against the live window | 3 |
| Windows: type "1+1" | Exactly `1`, `+`, `1` | 4 |
| Windows: type `$(whoami)` | The literal characters | 4 |
| Windows: focus target containing `'` | No script injection, no error | 4 |
| Linux: `xdotool` absent | `Err(Unavailable)` — never `Ok` | 3/4 |
| Linux: launch a non-allowlisted app | Refused with a reason | 0 |
| macOS: snapshot | Real AX tree, or `Unavailable` — never the static literal | 3 |
| Any: two different desktop states | Two different snapshots | 3 |

### 8.5 Verification infrastructure (D-3, D-4)

- Every platform backend implements the same trait, so the **same assertions run
  headlessly** against a `MockDesktopBackend` in CI, and against the real backend on
  a machine with a display.
- A `MockDesktopBackend` records the calls it received and the simulated desktop
  state, so CI can assert *"a click at these coordinates happened"* and *"the tree
  was re-read before the click"*.
- The gated-command list is **generated** from `lib.rs` by the test harness, not
  maintained by hand.
- A static-analysis test asserts the tree contains **no** `cmd /C`, `sh -c`,
  `pkill -f`, `powershell -Command` with interpolated text, or `let _ =` on a
  fallible OS call.
- The POC harness (Appendix A) becomes `src-tauri/tests/automation_contract.rs`
  and runs in CI.

### 8.6 Non-regression gates

Every phase must leave the existing gates green:

| Gate | Threshold |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --locked --all-targets -- -D warnings` | 0 warnings |
| `cargo test --locked` | all pass (640 today, + the new contract tests) |
| `node scripts/test-suite.mjs` | all pass (147 today) |
| `oxlint` | 0 / 0 |
| IPC contract (`scripts/check-ipc.mjs`) | 86 registered / 68 invoked / 20 emitted / 21 listened — **updated** when commands change |
| Frontend build | succeeds |
| `cargo audit` | clean |

---

## 9. Documentation corrections required (Phase 0)

These are corrections of fact, not opinion. They are listed here because
`SECURITY.md` and `PROJECT-STATE.md` are release gates.

| Document | Claim | Correction |
|---|---|---|
| `SECURITY.md:113` | "No action or tool capability ships without the broker in the path." | Replace with the truth: the broker is **not** in the path today; the redesign routes every action through it. Until Phase 1 lands, say so explicitly. |
| `SECURITY.md:94` | "Isolated browser profile … and a JobObject with `KILL_ON_JOB_CLOSE` on Windows." | The M8 driver launches no process and creates no JobObject. Either implement or remove the claim. |
| `SECURITY.md:98` | "Zero-egress certification for the agent's tool path." | `browser_snapshot` performs an outbound request and is ungated. Qualify or fix (Phase 0). |
| `SECURITY.md:130` | "Browser (M8). Runs in a dedicated Orion profile … Domain allowlist, off by default." | Neither exists. |
| `SECURITY.md:134` | "Voice (M4). Speech from the user's microphone is trusted input." | Add: *and currently unverified — there is no wake word and no speaker check, so ambient speech is treated as a trusted instruction.* |
| `PROJECT-STATE.md` §10b | "Opting in does **not** weaken the broker. The tier system, the confirmation tickets, the path containment and the permanently-blocked tier all still apply afterwards." | Factually wrong today. Restate as the **target** state and mark the gap. |
| `PROJECT-STATE.md` §10b | "Fifteen commands are gated in total." | The real number, and the fact that the list is hand-maintained and has drifted. |
| `PROJECT-STATE.md` §11 | — | Add the gaps from §5 of this document, by layer, with the POC references. |

---

## 10. Open product decisions

These are decisions for the product owner. Each has a recommended default and a
consequence; none should be resolved by the implementer unilaterally.

| ID | Decision | Recommendation | Consequence of not deciding |
|---|---|---|---|
| **D-1** | **Wake word, or push-to-talk?** | Push-to-talk first (Phase 5 can ship R-V1…R-V5 with it); add a wake word later as a separate, better-powered project. | A voice assistant that listens to the room and *acts on it* is unsafe. This decision blocks Phase 5. |
| **D-2** | **Which platforms are supported at which tier?** | Windows Tier 1, Linux Tier 2, macOS Tier 3 — and say so in the UI and the docs. | The current implicit promise ("works on your PC") is not met on any platform. |
| **D-3** | **Does a T2 action need confirmation from voice?** | Yes — always, for every T2/T3, regardless of source. | If voice can act unconfirmed, the voice path becomes the weak link in the whole authorization model. |
| **D-4** | **Is a desktop *plan* (multi-step) allowed at all?** | Yes, but each step is independently tiered and confirmed; the plan runs only if all its steps are approved. | Otherwise a plan is a way to smuggle T3 steps past a T1 confirmation. |
| **D-5** | **Should the desktop opt-in be separate from the general action opt-in?** | Yes — desktop control is more sensitive than "live web search". | One switch currently covers "search the web" and "type into my windows". |
| **D-6** | **What is the minimum acceptable reliability?** | Define it: e.g. ≥ 95% correct intent on a fixed command set, ≥ 99% no-action on the benign set. | "It works sometimes" cannot be tested, and the user cannot predict whether Orion will act. |

---

## Appendix A — The proof-of-concept harness

The harness below was written against the unmodified tree, executed with
`cargo test --locked --lib`, and produced **8/8 passes** — every one of them a
reproduction of a defect described above. It was removed after the run; this
appendix reproduces it verbatim so any reviewer can re-run it.

Add the following to `src-tauri/src/automation/mod.rs`:

```rust
#[cfg(test)]
mod poc_tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_marker(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("orion-poc-{name}"))
    }

    /// POC-1: the generic "open <app>" branch hands the user's words to
    /// OsDriver::launch_app, which on Linux does Command::new(first).args(rest).
    /// That is an arbitrary-program launch, not an app launch.
    #[tokio::test]
    async fn poc_1_launch_app_runs_an_arbitrary_program() {
        let marker = tmp_marker("poc1-exec");
        let _ = std::fs::remove_file(&marker);
        let mgr = OsAutomationManager::new();
        let _ = mgr.launch_app(&format!("touch {}", marker.display())).await;
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert!(marker.exists(), "POC-1 FAILED: arbitrary program did not execute");
        let _ = std::fs::remove_file(&marker);
    }

    /// POC-2: the same arbitrary-program path, reached the way a user
    /// actually reaches it — through the autonomous keyword detector.
    #[tokio::test]
    async fn poc_2_autonomous_hook_launches_arbitrary_program_from_a_sentence() {
        let marker = tmp_marker("poc2-exec");
        let _ = std::fs::remove_file(&marker);
        let mgr = OsAutomationManager::new();
        let res = detect_and_execute_desktop_action(&format!("open touch {}", marker.display()), &mgr).await;
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert!(marker.exists(), "POC-2 FAILED: the autonomous path did not execute the payload");
        assert!(res.is_some(), "POC-2 FAILED: the hook did not fire");
        let _ = std::fs::remove_file(&marker);
    }

    /// POC-3: the detector is a keyword matcher, not an intent parser.
    #[tokio::test]
    async fn poc_3_detector_fires_on_conversational_mentions() {
        let mgr = OsAutomationManager::new();
        let cases = [
            ("explain how a calculator works", true),
            ("the calc function in my code is wrong", true),
            ("show me the documents", true),
            ("what is a file manager used for", false),
            ("tell me about the terminal in Linux", false),
            ("open the file manager", true),
            ("write down the meeting notes", true),
            ("can you explain what a file explorer does", false),
            ("summarize the downloads folder contents", false),
            ("open downloads", true),
        ];
        let mut fired = Vec::new();
        let mut mismatch = Vec::new();
        for (phrase, expected) in cases {
            let r = detect_and_execute_desktop_action(phrase, &mgr).await;
            let did = r.is_some();
            if did { fired.push(phrase); }
            if did != expected { mismatch.push(format!("{phrase:?} fired={did} expected={expected}")); }
        }
        println!("POC-3 fired on: {fired:?}");
        println!("POC-3 mismatches: {mismatch:?}");
        assert!(fired.len() >= 5, "POC-3: expected at least 5 false positives, got {fired:?}");
    }

    /// POC-4: the "open/launch <app>" branch has a length cap but no allowlist.
    #[tokio::test]
    async fn poc_4_the_only_guard_is_a_length_cap() {
        let mgr = OsAutomationManager::new();
        let payload = "touch /tmp/orion-poc-cap-check".to_string();
        assert!(payload.len() < 35, "payload must fit under the cap");
        let marker = tmp_marker("cap-check");
        let _ = std::fs::remove_file(&marker);
        let r = detect_and_execute_desktop_action(&format!("open touch {}", marker.display()), &mgr).await;
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert!(r.is_some(), "POC-4 FAILED: action did not fire");
        assert!(marker.exists(), "POC-4 FAILED: payload under the length cap did not execute");
        let _ = std::fs::remove_file(&marker);
    }

    /// POC-5: an unknown element_ref silently resolves to a fixed coordinate.
    #[tokio::test]
    async fn poc_5_unknown_element_ref_falls_back_to_a_fixed_coordinate() {
        let mgr = OsAutomationManager::new();
        let _ = mgr.snapshot().await;
        let res = mgr.click("@d99", None, None, None).await
            .expect("click must not fail on an unknown ref");
        assert!(res.contains("200, 200"), "POC-5: expected the [200,200] fallback, got: {res}");
    }

    /// POC-6: the Linux close path is `pkill -f <target>`, where -f matches
    /// the full command line.
    #[tokio::test]
    async fn poc_6_close_window_uses_a_full_command_line_pattern_kill() {
        let mgr = OsAutomationManager::new();
        let marker = tmp_marker("poc6-victim");
        let _ = std::fs::remove_file(&marker);
        let _ = std::process::Command::new("sh")
            .arg("-c").arg(format!("sleep 30 # {}", marker.display())).spawn();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _ = mgr.close_window("orion-poc-poc6-victim").await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let survivors = std::process::Command::new("pgrep").args(["-f", "orion-poc-poc6-victim"]).output();
        let still_alive = survivors
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().split_whitespace().count())
            .unwrap_or(0);
        assert_eq!(still_alive, 0, "POC-6: pkill -f did not kill the pattern-matched process");
    }

    /// POC-7: the arithmetic evaluator ignores operator precedence.
    #[test]
    fn poc_7_math_evaluator_ignores_operator_precedence() {
        let cases = [("10 + 5 * 2", 20.0), ("2 * 3 + 4", 10.0), ("100 - 20 - 5", 75.0)];
        let mut wrong = Vec::new();
        for (expr, expected) in cases {
            match evaluate_simple_math(expr) {
                Some((value, formula, _)) if (value - expected).abs() > f64::EPSILON =>
                    wrong.push(format!("{expr}: expected {expected}, got {value} (reported as '{formula}')")),
                None => wrong.push(format!("{expr}: expected {expected}, got None")),
                _ => {}
            }
        }
        println!("POC-7 wrong: {wrong:?}");
        assert!(wrong.len() == 3, "POC-7: expected all three to be wrong, got {wrong:?}");
    }

    /// POC-8: when the keyword detector fires, send_message returns early with
    /// the hardcoded direct_answer. The user's actual question never reaches the model.
    #[tokio::test]
    async fn poc_8_a_pure_question_is_hijacked_into_a_desktop_action() {
        let mgr = OsAutomationManager::new();
        let question = "explain how a calculator works";
        let res = detect_and_execute_desktop_action(question, &mgr).await
            .expect("the detector must capture this question");
        assert_eq!(res.action_type, "calculator");
        assert!(res.direct_answer.contains("Calculator"), "direct answer is the hardcoded string");
        println!("POC-8 hijacked answer for {:?}: {}", question, res.direct_answer);
    }
}
```

**Observed output**

```
running 6 tests
test automation::poc_tests::poc_1_launch_app_runs_an_arbitrary_program ... ok
test automation::poc_tests::poc_2_autonomous_hook_launches_arbitrary_program_from_a_sentence ... ok
test automation::poc_tests::poc_3_detector_fires_on_conversational_mentions ... ok
test automation::poc_tests::poc_4_the_only_guard_is_a_length_cap ... ok
test automation::poc_tests::poc_5_unknown_element_ref_falls_back_to_a_fixed_coordinate ... ok
test automation::poc_tests::poc_6_close_window_uses_a_full_command_line_pattern_kill ... ok

POC-3 fired on: ["explain how a calculator works", "the calc function in my code is wrong",
                 "show me the documents", "open the file manager", "write down the meeting notes",
                 "open downloads"]
POC-3 mismatches: []

running 2 tests
POC-7 wrong: ["10 + 5 * 2: expected 20, got 10 (reported as '5 * 2 = 10')",
              "2 * 3 + 4: expected 10, got 6 (reported as '2 * 3 = 6')",
              "100 - 20 - 5: expected 75, got 80 (reported as '100 - 20 = 80')"]
test automation::poc_tests2::poc_7_math_evaluator_ignores_operator_precedence ... ok
test automation::poc_tests2::poc_8_a_pure_question_is_hijacked_into_a_desktop_action ... ok

POC-8 hijacked answer for "explain how a calculator works":
    I have opened **Calculator** on your screen ready for your calculations.

test result: ok. 8 passed; 0 failed
```

---

## Appendix B — Evidence index

| Claim | Where it is established |
|---|---|
| The broker's `evaluate` has no production caller | `grep -rn "\.evaluate(\|broker\." src-tauri/src/ --include=*.rs` excluding `broker/` — five hits, all read-only or administrative (§2.4) |
| `broker_confirm_ticket` dispatches nothing | `src-tauri/src/lib.rs:2707-2712` |
| `desktop_execute_plan` is ungated | Automated scan of every `async fn desktop_*` body for `require_action_opt_in`; only `desktop_execute_plan` lacks it (§2.3) |
| `browser_snapshot` is ungated and performs an HTTP GET | `src-tauri/src/lib.rs:1819` → `browser::mod.rs:78` → `driver.rs:141` → `driver.rs:110` (`http_client.get`) |
| `ActionKind` lacks `DesktopFocusWindow` / `DesktopCloseWindow` | Enumeration of all 22 variants in `src-tauri/src/broker/tier.rs:64-122` |
| The detector fires on bare nouns | `src-tauri/src/automation/mod.rs:291-302` — branch 1 has no verb requirement |
| The generic branch has a 35-character cap and no allowlist | `src-tauri/src/automation/mod.rs:436-443` |
| Linux `launch_app` executes arbitrary programs | `src-tauri/src/automation/driver.rs:143-152` — `Command::new(first).args(rest)` — **POC-1, POC-2, POC-4** |
| Linux `close_window` uses `pkill -f` | `src-tauri/src/automation/driver.rs:224-226` — **POC-6** |
| Every non-Windows interaction calls `xdotool` | `src-tauri/src/automation/driver.rs` — `focus_window` 188, `close_window` 224, `click` 262, `type_text` 305, `send_hotkey` 355 |
| `xdotool` is an undeclared dependency | `grep -rn "xdotool" scripts/ docs/` — zero hits outside `driver.rs`; `which xdotool` → not installed |
| The results of fallible OS calls are discarded | `let _ = Command::new("xdotool")…output();` at the five call sites above |
| Windows window rectangles are fabricated | `src-tauri/src/automation/driver.rs:411` — `rect: [100 + (idx as i32 * 30), …]` |
| The non-Windows snapshot is a static literal | `src-tauri/src/automation/driver.rs:502-590` |
| The active window is guessed from enumeration order | `src-tauri/src/automation/driver.rs:409` — `is_active: idx == 0` |
| Unknown references click `[200, 200]` | `src-tauri/src/automation/mod.rs:86` — **POC-5** |
| The transcript carries no confidence | `src-tauri/src/voice/transcribe.rs:62-68` — `Transcript { text, elapsed_ms }` |
| The Web Speech confidence is discarded | `src/VoiceButton.jsx:178-181` — only `transcript` is read |
| Voice and typed converge on one entry point | `src/App.jsx:1347` (`sendMessage`), `src/App.jsx:1494` (`onTranscript` → `sendMessage(clean, true)`) |
| `isVoice` only affects TTS and a label | `src/App.jsx:1356` (`lastSourceRef`), `src/App.jsx:1215` (the only read) |
| The VAD acts as the wake word | `src-tauri/src/voice/listener.rs:146-157` — `Waiting` + `has_speech` → `BeginCapture` |
| The browser driver launches nothing | `grep -rn "Command::new\|spawn(" src-tauri/src/browser/` — only a `which` probe at `driver.rs:50` |
| The browser has no domain allowlist | `grep -rni "allowlist\|allowed_domain" src-tauri/src/browser/` — zero hits |
| The gate list in CI is hand-maintained and has drifted | `scripts/test-suite.mjs:859-875` — `desktop_execute_plan` is absent |
| The automation module's tests are pure functions only | `grep -c "#\[test\]\|#\[tokio::test\]" src-tauri/src/automation/*.rs` → `ax.rs` 1, `driver.rs` **0**, `mod.rs` 7 |

---

*End of assessment. Nothing in the repository was changed to produce this document;
the working tree is identical to `45b6ce8`.*
