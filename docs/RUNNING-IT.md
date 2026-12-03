# Running Orion on your own machine

Read this first, because it will save you an hour of confusion:

**There is no installer yet, and no single downloadable file.** That is M10.
What exists today is source code that you build yourself, and it gives you a
chat window talking to a local model. Most of the headline features are not in
this build — see [What you will and will not get](#what-you-will-and-will-not-get).

**Build `main`.** Every milestone M0 through M10 has been merged into it, so
there is no longer a choice of branch to make. The old `feat/*` branches are
kept for history but are superseded.

---

## What you will and will not get

Building `main` gives you:

| Works | Notes |
|---|---|
| Chat with a local model | Streaming, fully offline once the model is downloaded |
| Chat history | Stored in SQLite on your machine |
| Tray icon | Left click toggles the window |
| Global hotkey | `Win+O` (`Ctrl+Shift+O` etc. as fallbacks) — registered, but never exercised on a real desktop session |
| File drop | Documents are extracted, indexed and retrievable |
| Single instance | Launching twice focuses the existing window |
| Voice in and out | Optional; needs the extra sidecars and models (Step 5b) |
| Hardware-aware model picking | Picks a tier that fits your RAM and GPU |
| Capability broker | Tools are gated by tier, with an audit log and undo |

**Not in this build:**

- **A signed, single-file installer.** The stock Tauri bundler produces a
  `.deb` and an `.AppImage` on Linux and `.msi`/`.exe` on Windows. The build
  publishes `SHA256SUMS` beside the installers so you can check what you
  downloaded, but nothing is signed, so Windows will still show an
  "unknown publisher" warning.
- **macOS support.** Windows and Linux first; macOS lands after v1.
- **The global hotkey on a real desktop session.** It registers under a
  virtual display, but a virtual display has no session bus, so the
  registration itself has never been exercised on a real session.

So: this is worth running to see whether the core feels right, and to catch
things I cannot catch without a desktop. It is not a preview of the finished
product.

---

## Before you start

You need about **6 GB of free disk** (3 GB of Rust build artefacts, 2 GB
model, 1 GB toolchains) and a working internet connection for the build. The
app itself runs offline afterwards.

**Nothing here has ever been run on a real desktop.** It compiles, it passes
619 Rust tests and 134 JS assertions, clippy and the dependency audit are
clean — but the window and tray icon have only ever been seen under a virtual
display, and `Win+O` has never been pressed, because the machine I build on
has no display session. You are the first person to actually run it. Expect
problems, and see [When it breaks](#when-it-breaks).

**On first launch, Orion asks whether it may act on your machine.** It starts
with actions off: it can chat and read the documents you import, but it
cannot open windows, drive the browser, reach the network, write files or
touch your mail until you accept. There is a choice on that screen, and
"leave actions off" is a real one — you can turn them on later from the
System Panel.

---

## Step 1 — Install the toolchains

### Windows

Install in this order. The Visual Studio build tools are the step people skip,
and nothing works without them.

1. **Visual Studio Build Tools** — https://visualstudio.microsoft.com/visual-cpp-build-tools/
   Run the installer and tick **"Desktop development with C++"**. This is a
   several-GB download. Rust cannot link anything on Windows without it.
2. **Rust** — https://rustup.rs → download and run `rustup-init.exe`, accept
   the defaults.
3. **Node.js LTS** — https://nodejs.org → the LTS installer.
4. **Git** — https://git-scm.com/download/win

WebView2 is already present on Windows 10 and 11, so there is nothing to do
for it.

Then close and reopen your terminal so the `PATH` changes take effect.

### macOS

```bash
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
brew install node git
```

### Linux (Debian/Ubuntu)

```bash
sudo apt update
sudo apt install -y libwebkit2gtk-4.1-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev patchelf \
  build-essential curl wget file libssl-dev git

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"

# Node via nodesource, if your distro's is old
curl -fsSL https://deb.nodesource.com/setup_lts.x | sudo -E bash -
sudo apt install -y nodejs
```

`libayatana-appindicator3-dev` is what draws the tray icon on Linux. Without
it the app still runs but the tray is missing.

### Check it worked

```bash
rustc --version    # expect 1.100.1 — rust-toolchain.toml pins it
node --version     # expect v20 or newer
git --version
```

---

## Step 2 — Get the code

```bash
git clone https://github.com/kuldeepyadav001/Orion.git
cd Orion
```

`main` is the branch to build. Confirm you have it:

```bash
git branch --show-current      # must print main
git log --oneline -1
```

---

## Step 3 — Install the frontend packages

```bash
npm install
```

---

## Step 4 — Download llama-server

This is the inference engine. It is not committed to the repo.

**macOS / Linux:**

```bash
chmod +x scripts/*.sh
./scripts/fetch-sidecars.sh
```

**Windows (PowerShell):**

The script is bash, so either use Git Bash:

```bash
./scripts/fetch-sidecars.sh
```

or do it by hand:

1. Download `llama-b4585-bin-win-avx2-x64.zip` from
   https://github.com/ggml-org/llama.cpp/releases/tag/b4585
   (use `win-noavx-x64` instead if your CPU is pre-2013)
2. Unzip it
3. Copy `llama-server.exe` **and every `.dll` beside it** into
   `src-tauri\binaries\`
4. Rename the exe to `llama-server-x86_64-pc-windows-msvc.exe`

The long name is not optional — Tauri resolves sidecars by target triple. Get
your exact triple with `rustc -vV` and read the `host:` line.

Verify:

```bash
ls src-tauri/binaries/
```

You should see `llama-server-<your-triple>` plus several shared libraries.

---

## Step 5 — Download a model

```bash
./scripts/fetch-model.sh
```

About 2 GB — Qwen2.5 3B Instruct, Q4_K_M. It goes to:

| OS | Location |
|---|---|
| Linux | `~/.local/share/orion/models/` |
| macOS | `~/Library/Application Support/orion/models/` |
| Windows | `%APPDATA%\orion\models\` |

On Windows without Git Bash, download it manually from
https://huggingface.co/Qwen/Qwen2.5-3B-Instruct-GGUF/blob/main/qwen2.5-3b-instruct-q4_k_m.gguf
and put it in that folder.

---

## Step 5b — Voice (optional)

Speech input needs whisper.cpp and two models, about 80 MB in total:

```bash
./scripts/fetch-voice.sh
```

Windows without Git Bash: download `whisper-bin-x64.zip` from the
[whisper.cpp v1.9.2 release](https://github.com/ggml-org/whisper.cpp/releases/tag/v1.9.2),
copy `whisper-cli.exe` **and every `.dll` beside it** into
`src-tauri\binaries\` and also into `src-tauri\target\debug\`, then put
`ggml-tiny.en.bin` and `ggml-silero-v5.1.2.bin` in `%APPDATA%\orion\models\`.

Speech *output* needs Piper and a voice model, about 60 MB:

```bash
./scripts/fetch-tts.sh
```

This one also installs espeak-ng's phoneme tables into
`src-tauri\binaries\espeak-ng-data\`. Piper ships the espeak-ng library
but not the tables that library reads, and without them Piper exits
before producing a sound — the tables are what turn text into
phonemes. Orion points Piper at them with `ESPEAK_DATA_PATH`.

Orion works without either of these. The microphone button will simply
say what is missing instead of doing nothing, and replies will be shown
as text.

**Why `whisper-cli` and not `whisper-server`:** the server has no
authentication of any kind and does not honour `--host` — started on
127.0.0.1 it also binds the LAN interface, so it would expose an
unauthenticated transcription service to anyone on your network. The CLI
opens no socket. See the voice section of `docs/PROJECT-STATE.md`.

---

## Step 5c — Measuring it yourself

The numbers in `docs/PROJECT-STATE.md` were produced by two harnesses that
ship with the project. They need no weights of their own beyond the ones
you have already fetched.

**Retrieval quality against a live embedding model.** This starts the
embedding server, scores the 30-question suite three ways, prints Wilson
confidence intervals and a paired comparison, and stops the server again:

```bash
./scripts/run-eval.sh
./scripts/run-eval.sh --k 6 --no-headings   # ablation
./scripts/run-eval.sh --verbose            # per-question table
```

**Retrieval quality on a real corpus.** The suite above is 22 chunks, which
every retriever can ace. This one scores 43 questions against 459 chunks
of Orion's own documentation, with the ground truth given as text
anchors. The corpus is frozen in `eval/corpus/` so the numbers do not
move when a document is edited — a benchmark whose corpus is a moving
target cannot be compared against last week's result:

```bash
./scripts/run-eval.sh --real
./scripts/run-eval.sh --real --k 4 --show 1,25   # inspect individual questions
```

**How many characters a token costs.** The embedding budget is derived from
the measured density of real text, not from a guess:

```bash
python3 scripts/measure-embed-tokens.py 1200
```

**Retrieval latency and the headless cold-start phases:**

```bash
cd src-tauri
cargo run --release --bin orion_bench
cargo run --release --bin orion_bench -- --chunks 1000,10000,25000
```

**Model latency** — cold start, time to first token, generation rate:

```bash
node scripts/bench-model.mjs ~/.local/share/orion/models/qwen2.5-0.5b-instruct-q4_k_m.gguf
```

On Windows the model path is `%APPDATA%\orion\models\`.

**The IPC contract** — the frontend and the backend have to agree on
every command name, argument name and event name. The application cannot
be run headlessly, so this checker is what stops the two sides drifting
apart:

```bash
node scripts/check-ipc.mjs
```

It also runs as the last assertion in `node scripts/test-suite.mjs`.

**Voice latency** — the whole loop, against the shipping binaries. It
synthesises a sentence with Piper, transcribes it back with
`whisper-cli`, and prints the cold and warm latency of each half:

```bash
node scripts/bench-voice.mjs
node scripts/bench-voice.mjs --runs 5 --threads 4
node scripts/bench-voice.mjs --text "Orion is ready."   # the shortest utterance
```

---

## Step 6 — Run it

```bash
npm run tauri dev
```

**The first build takes 10–25 minutes.** It is compiling several hundred Rust
crates. Subsequent runs take seconds. It will look frozen at
`Compiling tauri v2...` — it is not.

A window should open. The model takes a few more seconds to load after the
window appears; that is deliberate, so the window is not held hostage to a
2 GB memory map.

### Testing voice

1. Press the **○** button left of the input box. It should turn violet and
   read "Listening".
2. **Speak.** The five bars should move and the label should turn green,
   reading "Hearing you". That is the proof the microphone is reaching Orion —
   a label alone could be lying.
3. Stop talking. After about a second the label reads "Transcribing…", then
   your words appear **in the input box**.
4. Read it, fix anything misheard, press Enter.

Transcripts are not sent automatically. Speech recognition mishears, and
auto-sending a wrong question wastes a slow generation.

If the button is greyed out, hover it: the tooltip says what is missing.

### Things to try

1. Send a message — it should stream back a token at a time.
2. Close the window with the X. **It should hide to the tray, not quit.**
3. Press `Win+O` (Linux/Windows) or `Cmd+O` (macOS) from another app.
4. Click the tray icon.
5. Right-click the tray icon → the menu, and **Quit Orion** to actually exit.
6. Drag a PDF onto the window — it should be extracted, chunked and
   indexed, and then answerable by asking about its contents.
7. Drag a `.png` on — it should be refused by name and type.

---

## Step 7 — Build a real installer (optional)

```bash
npm run tauri build
```

Output lands in `src-tauri/target/release/bundle/`:

- Windows → `.msi` and `.exe` in `msi/` and `nsis/`
- macOS → `.dmg` and `.app`
- Linux → `.deb` and `.AppImage`

This is **not** the single-file offline installer from the plan. It does not
bundle the model, and nothing is signed. It is the stock Tauri bundler, with
a fixup script for the Debian metadata.

The Linux outputs have been installed and launched end to end on Debian 13:
the `.deb` installs, the window opens at 980x720, the tray icon is created,
and the inference engine reaches `Ready` through the packaged sidecar. The
Windows bundle has not been rebuilt since those fixes, so it should be
treated as untested.

---

## When it breaks

Please send me the **exact** error text rather than a description — the first
line of a Rust error is usually enough to identify it.

### `error: linker 'cc' not found` / `link.exe not found`

Build tools missing. Windows: install the VS C++ workload from Step 1. Linux:
`sudo apt install build-essential`.

### `failed to run custom build command for 'orion'` → `resource path binaries/llama-server-... doesn't exist`

Step 4 was skipped, or the filename lacks the target triple. Run `rustc -vV`,
take the `host:` value, and make sure the file is named exactly
`llama-server-<that triple>` (plus `.exe` on Windows).

### `Package webkit2gtk-4.1 was not found`

Linux only, missing dev packages. Re-run the `apt install` line in Step 1. On
Fedora: `sudo dnf install webkit2gtk4.1-devel gtk3-devel libappindicator-gtk3-devel`.

### The window opens but says the engine failed to start

`llama-server` is present but not running. Test it directly:

```bash
./src-tauri/binaries/llama-server-<triple> --version
```

On Linux, if it complains about shared libraries, the `.so` files did not get
copied next to the binary — re-run `fetch-sidecars.sh`.

### No tray icon on Linux

Install `libayatana-appindicator3-dev` and rebuild. Some desktops (notably
GNOME without an extension) hide tray icons entirely; the hotkey still works.

### `Win+O` does nothing

Something else owns that chord. The app falls back to `Ctrl+Shift+O`, then
`Ctrl+Alt+O`, then `Ctrl+Shift+Space`. Check the terminal output — it logs
which one it registered. On Linux, Wayland restricts global hotkeys and they
may not work at all outside X11; that is a platform limit, not a bug I can fix
from here.

### It builds but the first run is enormously slow

Expected. First launch memory-maps a 2 GB model. Later launches are faster
because the OS caches it.

---

## What I most want to know

In rough priority order:

1. **Does `Win+O` work from inside another application** — a browser, a game,
   a full-screen editor? This is the one thing a virtual display cannot
   answer: there is no session bus there, so the hotkey registration has
   never actually been exercised.
2. **Does the window open on real hardware, and how long does it take from
   launch to visible?** The design budget is under one second. The headless
   phases measure 588.7 ms against that gate, but that is the database and
   config, not the window appearing on a display.
3. **Does the tray icon render**, and does left-click toggle correctly? Both
   have been seen under a virtual display, but a real desktop's notification
   area behaves differently.
4. **Does closing to tray feel right or surprising?**
5. Anything that crashes, hangs, or looks broken.

Timings and screenshots are more useful than "it worked".
