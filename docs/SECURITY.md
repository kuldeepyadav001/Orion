# Security Model

Orion is designed on one assumption: **the language model will be wrong, and will eventually
be hijacked by text hidden in a document, a web page, or an email.** The system must hold
anyway.

This is not hypothetical. Through 2026 this exact failure mode produced remote code execution
in Google Antigravity, CrewAI (CVE-2026-2275 and three siblings), Cursor (CVE-2026-26268),
and Claude Cowork (CVE-2026-46331). Every one of those products shipped a "safe mode." In
every case the payload reached the OS through a path the safe mode did not classify as
dangerous.

**The lesson: sanitisation is not a boundary. Isolation is.**

> ### ⚠️ Current state of the controls below
>
> The architecture described in this document is the **target**. A full
> assessment of the gap — including an executable proof-of-concept for each
> finding — is in [`AUTOMATION-REDESIGN.md`](docs/AUTOMATION-REDESIGN.md).
>
> **Since Phase 1 the capability broker is in the production path.** Every
> capability Orion can act on — the eight `desktop_*` commands, the browser
> commands, `web_search`, `browse_and_summarize` and the spoken desktop path
> — is evaluated by `CapabilityBroker::evaluate`, and only `executor.rs` may
> act on the result. A capability above T1 is held for the user's
> confirmation and can be claimed exactly once.
>
> What is still true, and is not a small thing:
>
> - The **global action opt-in** is still the first gate. It is off by
>   default. The tiers sit *behind* it, not instead of it.
> - The browser driver performs outbound HTTP requests, so browser
>   navigation and snapshot are **T3** and need the user's confirmation.
>   `browser_status` makes no request at all.
> - The **undo journal does not yet restore external side effects**: a file
>   deleted through the broker is recorded, not restored.
> - The desktop driver is an **accessibility/HTTP driver**, not a real
>   browser process or a real accessibility bridge. See "Still open" below.
>
> **Since Phase 2 a sentence has to be understood before it can do
> anything.** The keyword matcher that opened Calculator for *"explain how a
> calculator works"* is gone. A message now goes through `intent/`, whose
> four layers can only stop an action:
>
> - a conversation-shaped sentence never reaches the model;
> - a sentence that is not closer to a request than to ordinary talk is
>   treated as chat;
> - a model answer below the confidence floor, naming a capability Orion
>   does not have, or written as prose instead of a structured call, is
>   treated as chat;
> - **if the model is not running, the answer is chat.** There is no
>   keyword fallback, because the keyword matcher is the defect this
>   replaced.
>
> A request that does survive those layers still has to pass the
> application allowlist, and a folder is chosen from a fixed list of
> well-known folders rather than being a path the user typed. The intent
> step produces a *plan*; only the broker may authorise it and only
> `executor.rs` may run it.
>
> Section 9 lists the exact corrections, including the ones Phase 1 closed.

---

## 1. The core rule — two domains that never touch

```
  UNTRUSTED DOMAIN                       TRUSTED DOMAIN
  documents · email bodies               you typed it · you said it
  web pages · file contents                        │
        │                                          ▼
        ▼                                ┌───────────────────┐
   chat / answers                        │ CAPABILITY BROKER │
   NO TOOL ACCESS  ─────────✗──────────► │  tiers · audit    │
                                         │  undo · sandbox   │
                                         └─────────┬─────────┘
                                                   ▼
                                              tool executes
```

Content Orion **reads** can never issue instructions. Only content the user **authored** can.

Where the domains must meet — "read this invoice and rename the file" — the crossing is a
single **structured value**, extracted and displayed for confirmation. Never free text
flowing into the agent's instruction stream.

---

## 2. Capability tiers

Enforced in Rust, in the broker. Never in a prompt.

| Tier | Examples | Gate |
|---|---|---|
| **T0 read** | list directory, read allowlisted file, page snapshot, read mail | automatic |
| **T1 reversible** | create/edit in workspace, draft a reply, open an app | notify + undo journal |
| **T2 destructive** | delete, mass rename, overwrite, install | typed confirmation |
| **T3 shell / network** | run a command, browser writes, send email | per-call approval + OS sandbox |
| **BLOCKED** | Orion's own config, allowlist, keys; `~/.ssh`, `.aws`, `.env`; git hooks; shell rc; startup folders | impossible |

That last row is what most vendors got wrong. **Orion has no write path to its own
permissions.** The CSA calls this Configuration-Based Sandbox Escape; in Antigravity it
survived uninstall and reinstall.

---

## 3. Implementation rules

- **No shell string interpolation, ever.** `argv` arrays only, always `--`-terminated. The
  Antigravity RCE was flag injection (`-X`) through a parameter never meant to carry flags.
- **Path containment resolves symlinks first, then checks.** Naive `starts_with()` loses to
  `../` and symlinks.
- **Deny by default.** An allowlist of permitted tools, not a blocklist of dangerous commands.
  Denylists fall to trivial obfuscation (MS-Agent CVE-2026-2256, CVSS 9.8).
- **Fail closed.** If the sandbox cannot start, the tool refuses. CrewAI's worst CVE was a
  *silent fallback* to an unsafe sandbox when Docker was unavailable.
- **Dry-run first** for any multi-step plan: show it, then execute.
- **Append-only audit log** the agent cannot write to, plus a full undo journal.
- **No network tool by default.**
- **Third-party MCP servers are not loaded by default** — a March 2026 audit found command
  injection in 43% of MCP v2.0 implementations.

---

## 4. Current posture

Implemented today:

- `llama-server` binds `127.0.0.1` on an **ephemeral port** with a **random 48-char bearer
  token** generated per session. Nothing is reachable off-machine.
- The **webview never receives** the port, the token, or filesystem paths. All privileged
  work happens behind explicit Tauri commands.
- **Narrow capability manifest** — no filesystem, HTTP, or arbitrary shell permission is
  granted to the frontend.
- **Strict CSP**, no remote script/style origins.
- CI blocks committed credentials and model weights.
- **Capability broker** (`src-tauri/src/broker/`): tiered capabilities T0-T3 plus
  `BLOCKED`, an allowlist, path rules, and an **append-only audit log** in an immutable
  SQLite WAL with an **undo journal**. Document/action separation is enforced at the
  broker, not at the call site — **and the broker is in the call path** (Phase 1).
- **One executor** (`src-tauri/src/executor.rs`): the only place an approved
  capability acts. Nothing else in the tree may touch the desktop or the
  network, and the executor re-checks the application allowlist.
- **PIN screen lock** — salted SHA-256, never stored in the clear.
- **Actions off by default** — a global opt-in (`src-tauri/src/actions.rs`)
  with an explicit warning screen at first launch. Until the user accepts
  it, Orion can chat and read the documents they imported, but it cannot
  open a window, drive the browser, reach the network, write a file or
  touch their mail. Opting in does not bypass the tiers below: it means
  actions may be *attempted*, not that they are *allowed*.
  `desktop_execute_plan`, `browser_snapshot` and `desktop_snapshot` are all
  covered by it. The CI check is a partition over every registered command:
  each must be gated or be listed with a reason, so a new command cannot be
  forgotten.
- **Isolated browser profile** (`~/.orion/browser_profile`) and a JobObject with
  `KILL_ON_JOB_CLOSE` on Windows, so a browser crash cannot outlive the app.
  **Not yet implemented** — the M8 driver performs an HTTP fetch and converts
  the HTML to accessibility nodes; it launches no browser process, creates no
  profile and no JobObject.
- **Zero-egress certification** for the agent's tool path, and **0/250** attack success
  rate on the BIPIA indirect-prompt-injection suite.

Still open:

- ~~**The broker is not in the production path.**~~ **Closed in Phase 1.**
  `CapabilityBroker::evaluate` now has production callers for every capability,
  and the desktop automation path and the direct `desktop_*` commands reach the
  operating system only through it.
- The broker's tier enforcement is implemented and tested, but the **undo journal does
  not yet restore external side effects** (a file deleted through the broker is recorded,
  not restored).
- OS-level sandboxing is delegated to the platform (`JobObject` on Windows); a
  Linux `seccomp`/`bubblewrap` equivalent is not implemented.
- ~~**The desktop launcher can execute arbitrary programs.**~~ **Closed.** The
  launcher is an allowlist of ten applications
  (`src-tauri/src/automation/apps.rs`); anything else is refused with a message
  naming what is available. No shell is involved on any platform. See
  `AUTOMATION-REDESIGN.md` §5.1 and Appendix A.
- ~~**`desktop_execute_plan` is not covered by the action opt-in.**~~ **Closed.**
  Neither is `browser_snapshot` or `desktop_snapshot`.

**Target state: no action or tool capability ships without the broker in the path.**
That is now true. The spoken desktop path was the last hold-out: it used to
match keywords and act directly, and it now produces a *plan* that the broker
prices before anything runs.

**Phase 2 closed the last way around it.** The spoken desktop path used to
match keywords and act *directly*; Phase 1 put the broker in front of it,
but the path in front of the broker was still a keyword matcher, so the
sentence that reached the broker was not the sentence the user meant.
"Explain how a calculator works" reached the broker as *launch Calculator*.
The intent step replaces the matcher, so the broker now prices what the user
actually asked for — and, when the sentence is not a request, nothing
reaches the broker at all.

**Still open on this path:**

- A multi-step plan is priced as its worst step and approved **as one
  workflow**, with every step named in the prompt. The product decision is
  that each step is approved separately. That is the first item of Phase 3.

---

## 5. Threats specific to planned features

**Email (M7).** An inbox is an unauthenticated input channel from the entire internet.
Bodies enter the untrusted domain only. HTML, hidden text, white-on-white and zero-width
characters are stripped before the model sees anything. Links are never auto-followed;
remote images are never fetched. Attachments are quarantined. **Orion drafts replies; the
user sends them.** There is no auto-send path.

**Browser (M8).** *Target:* runs in a dedicated Orion profile — never the user's
logged-in one, so session cookies and banking tabs are out of reach, with a domain
allowlist, off by default. Page content cannot trigger a new tool call. No credential
field is ever auto-filled. **Today:** the driver performs a plain HTTP fetch and
converts the HTML to accessibility nodes; there is no profile, no allowlist and no
browser process.

**Voice (M4).** Speech from the user's microphone is trusted input. Audio decoded from a
file or video is untrusted and cannot reach the action domain. **Today the trust is
unearned:** there is no wake word and no speaker verification — the voice-activity
detector alone starts a capture — so ambient speech in the room is treated as a
trusted instruction. See `AUTOMATION-REDESIGN.md` §5.2 (V-1, V-2) and §6.4.

**Model weights.** Only permissively licensed models (Apache-2.0 / MIT) are bundled.
Downloads are checksum-verified.

---

## 6. Reporting a vulnerability

Orion is pre-alpha and unreleased; there are no users to protect yet. Once released, please
report privately via GitHub Security Advisories on
[the repository](https://github.com/kuldeepyadav001/Orion) rather than opening a public issue.

The full policy — how to report, what to include, what is in scope, and what
to expect in return — is in [`SECURITY.md`](../SECURITY.md) at the repository
root, which is where GitHub looks for it.

---

## 7. What Orion does not protect against

Stated plainly, because overclaiming is its own security problem:

- A **compromised host**. If malware is already running as your user, Orion offers nothing.
- **Malicious model weights** you supply yourself.
- **Your own instructions.** If you tell Orion to delete something and confirm it, it will.
- **Physical access** to an unlocked machine.
