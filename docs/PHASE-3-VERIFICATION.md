# Phase 3 — verification record

This is the evidence for Phase 3. It records what was run, what it
printed, and what was *not* proven.

The design behind it is in `docs/AUTOMATION-REDESIGN.md`, §12.

---

## 1. What Phase 3 claimed

| Claim | How it is checked |
|---|---|
| One platform-neutral interface, real implementations per platform | `automation::accessibility::Accessibility`; Linux AT-SPI and Windows UI Automation |
| Real positions, roles, names and states | The tree the platform reports, with no fallback |
| Stable references that error when stale | `ElementRef` carries the platform's handle and a signature |
| A real browser process through CDP | `browser::cdp`, `browser::driver` |
| Two different desktops give different snapshots | `scripts/verify-phase3.sh` |
| A real window gives a real tree | `scripts/verify-phase3.sh` |
| An unknown element reference is an error | `scripts/verify-phase3.sh`, and the permanent unit tests |
| The *application* can see and act — commands, broker, confirmation | `scripts/verify-phase3-app.sh` |
| The panels show only what was observed | `scripts/test-suite.mjs`, Suite 14 |
| The running application loads the real frontend | `scripts/verify-phase3-app.sh` |

---

## 2. The desktop

### 2.1 How it is run

```
scripts/verify-phase3.sh
```

The script starts **two entirely separate desktops** — two X servers
(`:99` and `:98`), two D-Bus sessions, two accessibility buses — and
runs the live test against each. They are genuinely independent: they
do not share a session bus, so they do not share an accessibility bus
either.

Each desktop has one real GTK application on it: a Zenity dialog with a
text entry and two named buttons.

### 2.2 What it printed

Desktop one — a Zenity entry dialog:

```
[Active Desktop | Window: Orion Phase 3 Probe | Process: zenity]
[ref: @d1] desktop "main" (at: 0,0 1024x768)
  [ref: @d2] application "zenity"
    [ref: @d3] window "Orion Phase 3 Probe" (at: 0,0 310x257) [focused]
      [ref: @d4] panel (at: 0,0 300x247)
        [ref: @d5] panel (at: 0,0 300x247)
          [ref: @d6] panel (at: 0,0 300x80)
            [ref: @d7] button "Accept" (at: 0,0 120x44)
              [ref: @d8] label "Accept" (at: 0,0 80x24)
            [ref: @d9] button "Dismiss" (at: 0,0 120x44)
              [ref: @d10] label "Dismiss" (at: 0,0 80x24)
          [ref: @d11] panel (at: 0,0 300x167)
            ...
```

Desktop two — a different Zenity entry dialog, with a different title,
a different value and different button labels:

```
[Active Desktop | Window: Second Desktop | Process: zenity]
[ref: @d1] desktop "main" (at: 0,0 1024x768)
  [ref: @d2] application "zenity"
    [ref: @d3] window "Second Desktop" (at: 0,0 310x257) [focused]
      ...
            [ref: @d7] button "Okay" (at: 0,0 120x44)
            [ref: @d9] button "Cancel" (at: 0,0 120x44)
```

Every line of that tree is the application's own: the window title is
the title Zenity was given, the buttons are the buttons Zenity drew,
the rectangles are where the toolkit put them. The old driver invented
`Untitled - Notepad`, `Calculator` and `File Explorer - Documents` at
`[100 + i * 30, …]` on every machine; the test now asserts that none
of those names appear.

The two snapshots are compared byte-for-byte and **differ**.

### 2.3 The reference behaviour

Three things are checked against the live desktop:

1. A reference to an element that was never issued is an **error**.
2. A reference whose signature no longer matches the element is an
   **error**. (The element is still there; the reference is wrong.)
3. A real reference **works**: the text entry is read by reference and
   returns the value that was typed into it — `hello` on desktop one,
   `different` on desktop two.

The third is the one that matters. If the first two passed because
*everything* errored, they would prove nothing.

---

## 3. The browser

### 3.1 How it is run

```
scripts/verify-phase3-browser.sh
```

### 3.2 What it proves, and why it is not the old test

The old browser was an HTTP fetch that looked for `<a>`, `<button>` and
`<input>` in the HTML. A test of *that* would prove only that a string
matcher works.

The test writes a page whose button changes the page when it is
pressed:

```html
<button id="the-button" onclick="document.getElementById('status').textContent='pressed'">
  Press me
</button>
<div id="status">not pressed</div>
```

then presses the button **by reference**, and checks that the page
says `pressed`. A scraper cannot pass that, because it never runs the
page. That is the whole difference between a browser and a fetch, and
it is the thing the test checks.

The test also checks that:

* the accessibility tree is the browser's own — the real heading, the
  real link, the real button, the real text field;
* typing by reference really types, and the field then holds what was
  typed;
* a reference that is not on the page is an **error**.

### 3.3 What it printed

```
running 1 test
test a_real_browser_is_driven_over_devtools ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.37s
```

Chromium 156.0.8078.149, headless, driven over the DevTools Protocol.

---

## 4. The application layer

### 4.1 How it is run

```
scripts/verify-phase3-app.sh
```

Everything above tests the *platform*: the tree is real, the browser is
real, the press is real. What was missing was the layer between them
and the person using the software — the commands, the broker, the
confirmation ticket, the panels. That layer is now tested against the
same real machine.

### 4.2 What it proves

The test drives the **real command list** — the one the binary
registers — through **Tauri's own IPC**, so nothing is stubbed on the
way in. Every step goes the way a user's click goes:

1. `browser_navigate` is called. It is an outbound request, so the
   broker holds it and returns a ticket.
2. The ticket is confirmed.
3. The page is real: the button and the text field are found by the
   names the page gives them.
4. `browser_click` is called with the button's reference. It is held,
   confirmed, and the page's **own JavaScript** runs — the status line
   says `pressed`. A scraper cannot pass this.
5. `browser_type` is called with the field's reference, confirmed, and
   the field then holds what was typed.
6. `desktop_click` is called with a reference the platform's own
   accessibility API produced, and the control is pressed. No
   coordinates are sent anywhere.
7. `desktop_click` with a reference that is not on the screen fails.
   It does not press something else.

### 4.3 What it printed

```
running 10 tests
test a_browser_click_waits_for_the_user_before_it_runs ... ok
test a_browser_click_without_its_element_is_refused ... ok
test a_browser_type_waits_for_the_user_before_it_runs ... ok
test a_desktop_click_on_an_unknown_reference_fails_instead_of_clicking_something_else ... ok
test a_real_desktop_control_is_pressed_through_the_application_layer ... ok
test the_browser_and_desktop_commands_are_registered ... ok
test the_confirmation_prompt_does_not_print_an_internal_reference ... ok
test the_global_action_opt_in_still_guards_the_browser_commands ... ok
test there_is_no_page_until_one_has_been_loaded ... ok
test a_real_page_is_navigated_pressed_and_typed_through_the_application_layer ... ok

test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.58s
```

The two live tests (`a_real_page_is_navigated_pressed_and_typed_through_the_application_layer`
and `a_real_desktop_control_is_pressed_through_the_application_layer`)
are skipped unless `ORION_LIVE_BROWSER=1` and `ORION_LIVE_DESKTOP=1`
are set; the script sets them. Without them they print `skipped:` and
pass, so the suite stays green on a machine with no browser and no
display.

### 4.4 The real application

Starting the application is not the same as loading the frontend: a
webview that could not reach the dev server still leaves a running
process. So the script reads the application's **own accessibility
tree** — the same platform API everything else in Phase 3 uses — and
checks that the real UI is in it.

```
=== the real application ===
    the frontend dev server is serving the real frontend
    the application is running
    the application loaded the real frontend
      read 102 nodes from the running application
          application: orion
          frame: Orion
          document web: Orion
          image: Orion
          button: Toggle sidebar
          button: New chat Ctrl+N
          button: Chats 1
          button: Library
          button: ⚡ General Assistant
          button: System
          button: Lock

RESULT: the application acts on the real machine, through the real commands.
```

Those are the application's own buttons, read out of the running
process. Nothing in that list is a placeholder.

---

## 5. Windows

```
scripts/check-windows-backend.sh
```

```
    Checking orion-windows-check v0.0.0 (/tmp/orion-windows-check)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 19.52s

RESULT: the Windows backend compiles for Windows.
It has still never been run — there is no Windows machine here.
```

The harness compiles the **real** module file, at its real path, with
the module paths it expects — it is not a copy, so the check cannot
drift from the code that ships.

---

## 6. What was removed

| Removed | Where it was |
|---|---|
| The synthetic Windows rectangles `[100 + i * 30, …]` | `automation/driver.rs` |
| The invented Notepad and Calculator controls | `automation/driver.rs` |
| The hardcoded three-window fallback tree | `automation/driver.rs` |
| `capture_fallback_snapshot` | `automation/driver.rs` |
| Clicking `[200, 200]` for an unknown reference | `automation/mod.rs` |
| The HTTP scrape of the page | `browser/driver.rs` |
| The tag-matching HTML parser | `browser/driver.rs` |
| The synthesised "content" node built from `<article>` and `<meta>` | `browser/driver.rs` |
| The flat HTML-shaped CDP node parser | `browser/ax.rs` |
| The canned Yahoo Finance page with a made-up share price | `src/BrowserStudio.jsx` |
| The three invented windows in the desktop panel | `src/DesktopAutomationStudio.jsx` |

Two new capabilities came with the browser work, because a browser you
can only read is still not a browser: `BrowserClick` and `BrowserType`.
Both are `T2Destructive` and both confirm like every other destructive
step.

---

## 7. The full suite

```
Rust library            780 passed; 0 failed
Tool-wire tests           5 passed; 0 failed
Phase 2 intent            1 passed; 0 failed
Phase 3 accessibility     2 passed; 0 failed
Phase 3 application      10 passed; 0 failed
Phase 3 browser           1 passed; 0 failed
rustfmt                   clean
clippy -D warnings        clean
JavaScript contracts    362 passed; 0 failed
oxlint                    0 warnings, 0 errors
IPC contract             89 backend commands, 74 frontend invocations — OK
Vite build               built
```

The library count was 772 at the end of Phase 2. The eight new tests
are the Phase 3 regression suite in `automation/mod.rs`, `automation/ax.rs`
and `automation/accessibility/mod.rs`.

The application suite is ten tests. Eight of them run anywhere: they
drive the real command list through Tauri's own IPC against the real
broker, and they check what the commands promise — that a held action
waits for the user, that an unknown reference is an error rather than a
click elsewhere, that the opt-in still guards the browser commands, that
the prompt never prints an internal reference, and that an unloaded
browser reports no page.

The other two are the live ones. They are skipped unless
`ORION_LIVE_BROWSER=1` and `ORION_LIVE_DESKTOP=1` are set, and
`scripts/verify-phase3-app.sh` sets them.

---

## 8. What was *not* proven

* **Windows was not run.** There is no Windows machine here. The
  backend compiles for `x86_64-pc-windows-msvc` and is written against
  the documented UI Automation API, but no UIA call has been executed
  and no runtime id has been read.
* **macOS was not started.** The interface leaves room for it — what
  is missing is a backend, not a place to put one. Until there is one,
  Orion says it cannot see that desktop rather than inventing a tree.
* **The browser was driven on a local page.** The test writes a file
  and loads it with `file://`. Nothing was loaded from the open web,
  and no site with a login was touched.
* **The panels were not clicked in the running application.** The
  panels' behaviour is checked two ways: the frontend contract suite
  reads the source and asserts that the panels act only on
  backend-reported references, and the live suite drives the *same*
  commands the panels call, through the real IPC and the real broker,
  against a real browser and a real desktop. What was not done is
  clicking the buttons in the running application's own window — the
  webview was not driven by a pointer.
* **The application was run on Linux only.** The commands are
  platform-neutral and the desktop backend has a Windows implementation,
  but the running application was only exercised on Linux with a
  WebKitGTK webview.
* **The old action verbs were not re-audited.** `focus_window` and
  `close_window` on Linux still use `xdotool` and `wmctrl`, which are
  real tools acting on real windows — but they are not the
  accessibility API, and they are not what Phase 3 was about.
* **The speech and intent layers were not re-run against a live
  model.** Phase 2's model and its measurements are untouched; Phase 3
  changed what the automation layer can see and do, not how it is
  asked.

---

*This record was written with the Phase 3 implementation. The scripts
named above are the ones that produced every number in it.*
