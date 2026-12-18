//! OS Desktop UI Automation Native Driver (Milestone 9).
//!
//! Provides cross-platform OS automation primitives:
//! 1. Window enumeration and accessibility inspection
//! 2. Application launching (Notepad, Calculator, File Explorer, Terminal)
//! 3. Mouse clicking and cursor positioning
//! 4. Text typing and hotkey dispatching

use super::ax::{
    collect_os_interactive_refs, format_os_tree_to_text, OsElement, OsSnapshot, WindowSummary,
};
use crate::error::{OrionError, Result};
use std::process::Command;

/// High-level OS automation driver.
#[derive(Debug, Default)]
pub struct OsDriver;

impl OsDriver {
    pub fn new() -> Self {
        Self
    }

    /// Captures a live snapshot of desktop windows and accessible controls.
    ///
    /// The snapshot comes from the platform's own accessibility API —
    /// UI Automation on Windows, AT-SPI2 on Linux — so what it reports
    /// is what is on the screen.
    ///
    /// There is no fallback. The old driver had one: a Windows branch
    /// that gave every window the rectangle `[100 + i * 30, ...]` and
    /// invented a "Document Text Area" for every Notepad, and a
    /// non-Windows branch that returned the same hardcoded three-window
    /// desktop on every machine. Two different desktops produced
    /// byte-identical snapshots, and the invented controls could be
    /// acted on. That is gone; if the platform cannot be seen, the
    /// snapshot fails and says why.
    pub async fn capture_snapshot(&self) -> Result<OsSnapshot> {
        let tree = super::accessibility::backend().snapshot().await?;
        Ok(snapshot_from_tree(tree))
    }

    /// Acts on an element, by reference.
    ///
    /// The reference is the platform's own handle for the element. It
    /// is resolved at the moment of the action, and an element that is
    /// gone — or that is no longer the thing the reference named — is
    /// an error. Nothing falls back to coordinates.
    pub async fn act_on_element(
        &self,
        reference: &super::accessibility::ElementRef,
        action: super::accessibility::ElementAction,
    ) -> Result<String> {
        super::accessibility::backend().act(reference, action).await
    }

    /// Launches a desktop application.
    ///
    /// Only applications on the allowlist in [`super::apps`] may be launched.
    /// Anything else is refused with a message that names what *is* available.
    ///
    /// No shell is involved on any platform. The old implementation used
    /// `cmd /C start "" <target>` on Windows — `cmd.exe` re-parses its
    /// argument list as a command line, so a target containing `&` or `|` ran
    /// further commands — and `Command::new(first).args(rest)` on Linux, where
    /// `first` was the first word of whatever the user said. Both were
    /// reproduced against the real tree; see `docs/AUTOMATION-REDESIGN.md`.
    pub async fn launch_app(&self, app_name: &str) -> Result<String> {
        let entry = super::apps::resolve(app_name)
            .ok_or_else(|| OrionError::Security(super::apps::refusal_message(app_name)))?;

        #[cfg(target_os = "windows")]
        {
            let mut last_err: Option<std::io::Error> = None;
            let mut launched: Option<&str> = None;
            for candidate in entry.windows {
                match Command::new(candidate).args(entry.windows_args).spawn() {
                    Ok(_) => {
                        launched = Some(candidate);
                        break;
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            match launched {
                Some(candidate) => {
                    return Ok(format!("Launched '{}' ({}).", entry.label, candidate));
                }
                None => {
                    let detail = last_err
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "no candidate executable".to_string());
                    return Err(OrionError::Config(format!(
                        "Could not launch '{}': {detail}",
                        entry.label
                    )));
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            let mac_target = entry.macos.ok_or_else(|| {
                OrionError::Config(format!("'{}' is not supported on macOS.", entry.label))
            })?;
            Command::new("open")
                .args(["-a", mac_target])
                .spawn()
                .map_err(|e| {
                    OrionError::Config(format!("Failed to launch '{mac_target}' on macOS: {e}"))
                })?;
            return Ok(format!("Launched '{}' ({}).", entry.label, mac_target));
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let candidates: Vec<&str> = entry.linux.to_vec();
            let found = candidates
                .iter()
                .find_map(|name| super::apps::find_on_path(name))
                .ok_or_else(|| {
                    OrionError::Config(format!(
                        "'{}' is not installed on this system. Orion looked for: {}.",
                        entry.label,
                        candidates.join(", ")
                    ))
                })?;

            Command::new(&found).spawn().map_err(|e| {
                OrionError::Config(format!("Failed to launch '{}': {e}", entry.label))
            })?;

            let name = found.file_name().unwrap_or_default().to_string_lossy();
            Ok(format!("Launched '{}' ({}).", entry.label, name))
        }
    }

    /// Brings a specific window or application process to the foreground.
    pub async fn focus_window(&self, target: &str) -> Result<String> {
        let clean_target = target.trim();
        #[cfg(target_os = "windows")]
        {
            // The target is embedded in a PowerShell single-quoted string.
            // A single quote inside it used to close the literal and let the
            // rest of the sentence run as PowerShell, so the target was
            // escaped by doubling every quote.
            let escaped = ps_single_quote(clean_target);
            let ps_script = format!(
                "$p = Get-Process | Where-Object {{ ($_.MainWindowTitle -like '*{escaped}*' -or $_.ProcessName -like '*{escaped}*') -and $_.MainWindowHandle -ne 0 }} | Select-Object -First 1; \
                 if ($p) {{ \
                     $sig = '[DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(IntPtr hWnd); [DllImport(\"user32.dll\")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);'; \
                     $type = Add-Type -MemberDefinition $sig -Name Win32Focuser -Namespace Win32Utils -PassThru; \
                     $type::ShowWindow($p.MainWindowHandle, 9); \
                     $type::SetForegroundWindow($p.MainWindowHandle); \
                     Write-Output 'OK'; \
                 }} else {{ Write-Output 'NOT_FOUND'; }}"
            );
            let output = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
                .output()
                .map_err(|e| OrionError::Config(format!("Focus window failed: {e}")))?;
            let out_str = String::from_utf8_lossy(&output.stdout);
            if out_str.contains("NOT_FOUND") {
                return Ok(format!("Window matching '{clean_target}' was not found."));
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            // `xdotool search --name` matches by window title. The `--`
            // separator stops a target beginning with `-` from being read as
            // an option.
            let status = Command::new("xdotool")
                .args(["search", "--name", "--", clean_target, "windowactivate"])
                .status();
            match status {
                Ok(s) if s.success() => {}
                Ok(_) => {
                    return Ok(format!("Window matching '{clean_target}' was not found."));
                }
                Err(e) => {
                    return Err(OrionError::Config(format!(
                        "Focusing a window needs xdotool, which is not installed on this system: {e}"
                    )));
                }
            }
        }

        Ok(format!(
            "Brought window '{clean_target}' to the foreground."
        ))
    }

    /// Opens a folder in the file manager.
    ///
    /// The path is never taken from the user's words. It has already been
    /// resolved from the fixed list of well-known folders by the intent
    /// step, so what arrives here is a path the operating system itself
    /// named.
    pub async fn open_folder(&self, path: &std::path::Path) -> Result<String> {
        if !path.is_dir() {
            return Err(OrionError::Config(format!(
                "That folder is not there: {}",
                path.display()
            )));
        }

        #[cfg(target_os = "windows")]
        {
            Command::new("explorer")
                .arg(path)
                .spawn()
                .map_err(|e| OrionError::Config(format!("Could not open the folder: {e}")))?;
            return Ok(format!("Opened the folder '{}'.", path.display()));
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(path)
                .spawn()
                .map_err(|e| OrionError::Config(format!("Could not open the folder: {e}")))?;
            return Ok(format!("Opened the folder '{}'.", path.display()));
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            // `xdg-open` is the desktop's own handler. It takes the path as
            // an argument, so no shell is involved and the path is never
            // re-read as a command.
            if let Some(program) = super::apps::find_on_path("xdg-open") {
                Command::new(program)
                    .arg(path)
                    .spawn()
                    .map_err(|e| OrionError::Config(format!("Could not open the folder: {e}")))?;
                return Ok(format!("Opened the folder '{}'.", path.display()));
            }

            // No desktop handler: open the file manager directly, with the
            // folder as its argument.
            let candidates = super::apps::resolve("explorer")
                .map(|entry| entry.linux.to_vec())
                .unwrap_or_default();
            let found = candidates
                .iter()
                .find_map(|name| super::apps::find_on_path(name))
                .ok_or_else(|| {
                    OrionError::Config(
                        "No file manager is installed on this system, so the folder could not be opened."
                            .to_string(),
                    )
                })?;
            Command::new(found)
                .arg(path)
                .spawn()
                .map_err(|e| OrionError::Config(format!("Could not open the folder: {e}")))?;
            Ok(format!("Opened the folder '{}'.", path.display()))
        }
    }

    /// Closes a running window or process gracefully.
    pub async fn close_window(&self, target: &str) -> Result<String> {
        let clean_target = target.trim();
        #[cfg(target_os = "windows")]
        {
            let escaped = ps_single_quote(clean_target);
            let ps_script = format!(
                "$p = Get-Process | Where-Object {{ ($_.MainWindowTitle -like '*{escaped}*' -or $_.ProcessName -like '*{escaped}*') -and $_.MainWindowHandle -ne 0 }} | Select-Object -First 1; \
                 if ($p) {{ \
                     $p.CloseMainWindow() | Out-Null; \
                     Write-Output 'OK'; \
                 }} else {{ Write-Output 'NOT_FOUND'; }}"
            );
            let output = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
                .output()
                .map_err(|e| OrionError::Config(format!("Close window failed: {e}")))?;
            let out_str = String::from_utf8_lossy(&output.stdout);
            if out_str.contains("NOT_FOUND") {
                return Ok(format!("Window matching '{clean_target}' was not found."));
            }
            Ok(format!("Closed window '{clean_target}'."))
        }

        #[cfg(target_os = "macos")]
        {
            // Ask the application itself to quit, rather than signalling the
            // process. The bundle name is escaped for an AppleScript string
            // literal so a quote in the title cannot break out of it.
            let escaped = apple_script_quote(clean_target);
            let script = format!("tell application \"{escaped}\" to quit");
            let status = Command::new("osascript")
                .args(["-e", &script])
                .status()
                .map_err(|e| OrionError::Config(format!("Close window failed: {e}")))?;
            if !status.success() {
                return Ok(format!("Window matching '{clean_target}' was not found."));
            }
            Ok(format!("Closed window '{clean_target}'."))
        }

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            // The old implementation used `pkill -f <target>`. `-f` matches
            // the *full command line* of every process on the machine, so
            // "close anything" became a pattern-kill across the whole system
            // (reproduced against the real tree — see
            // `docs/AUTOMATION-REDESIGN.md`, Appendix A, test 6).
            //
            // Closing a window is a window-manager operation. `wmctrl -c`
            // closes a window by its exact title; `xdotool` is the fallback.
            // Neither is a pattern match, and when neither is installed the
            // caller is told so instead of being given a false success.
            if super::apps::find_on_path("wmctrl").is_some() {
                let status = Command::new("wmctrl")
                    .args(["-c", clean_target])
                    .status()
                    .map_err(|e| OrionError::Config(format!("Close window failed: {e}")))?;
                if status.success() {
                    return Ok(format!("Closed window '{clean_target}'."));
                }
                return Ok(format!("Window matching '{clean_target}' was not found."));
            }

            if super::apps::find_on_path("xdotool").is_some() {
                let status = Command::new("xdotool")
                    .args(["search", "--name", "--", clean_target, "windowkill"])
                    .status()
                    .map_err(|e| OrionError::Config(format!("Close window failed: {e}")))?;
                if status.success() {
                    return Ok(format!("Closed window '{clean_target}'."));
                }
                return Ok(format!("Window matching '{clean_target}' was not found."));
            }

            Err(OrionError::Config(
                "Closing a window on Linux needs wmctrl or xdotool, and neither is installed."
                    .to_string(),
            ))
        }
    }

    /// Simulates a mouse click at specific coordinates or active control center.
    pub async fn click(&self, x: i32, y: i32, button: &str) -> Result<String> {
        #[cfg(target_os = "windows")]
        {
            let is_right = button.eq_ignore_ascii_case("right");
            let mouse_flags = if is_right { "0x18" } else { "0x06" }; // RightDown/Up=0x18, LeftDown/Up=0x06

            let ps_script = format!(
                "[System.Reflection.Assembly]::LoadWithPartialName('System.Windows.Forms') | Out-Null; \
                 [System.Reflection.Assembly]::LoadWithPartialName('System.Drawing') | Out-Null; \
                 $type = Add-Type -MemberDefinition '[DllImport(\"user32.dll\")] public static extern void mouse_event(int flags, int dx, int dy, int cButtons, int extraInfo);' -Name Win32Mouse -Namespace Win32Utils -PassThru; \
                 [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point({x}, {y}); \
                 $type::mouse_event({mouse_flags}, 0, 0, 0, 0);"
            );

            let output = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
                .output()
                .map_err(|e| OrionError::Config(format!("Click simulation failed: {e}")))?;

            if !output.status.success() {
                let err_msg = String::from_utf8_lossy(&output.stderr);
                tracing::warn!(error = %err_msg, "PowerShell click returned non-zero status");
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            // Linux/X11 simulation if xdotool exists
            let btn_num = if button.eq_ignore_ascii_case("right") {
                "3"
            } else {
                "1"
            };
            let _ = Command::new("xdotool")
                .args([
                    "mousemove",
                    &x.to_string(),
                    &y.to_string(),
                    "click",
                    btn_num,
                ])
                .output();
        }

        Ok(format!(
            "Simulated {button} click at coordinates ({x}, {y})"
        ))
    }

    /// Types text into the focused window.
    pub async fn type_text(&self, text: &str) -> Result<String> {
        #[cfg(target_os = "windows")]
        {
            // Two separate escaping layers, in this order.
            //
            // 1. `SendKeys` metacharacters. `+ ^ % ~ ( ) [ ]` are modifiers
            //    and groups to SendKeys, and `{ }` delimit a literal key. The
            //    old code escaped only `{` and `}`, so typing `1+1` sent
            //    SHIFT+1 and then 1 — the user got `11`.
            // 2. PowerShell string escaping. The result is embedded in a
            //    PowerShell double-quoted string, where `$` opens a
            //    subexpression. The old code did not escape it, so typing
            //    `$(whoami)` *ran* `whoami` instead of typing it.
            let escaped_text = ps_double_quote(&sendkeys_escape(text));

            let ps_script = format!(
                "[System.Reflection.Assembly]::LoadWithPartialName('System.Windows.Forms') | Out-Null; \
                 [System.Windows.Forms.SendKeys]::SendWait(\"{escaped_text}\");"
            );

            let output = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
                .output()
                .map_err(|e| OrionError::Config(format!("Type text failed: {e}")))?;

            if !output.status.success() {
                let err_msg = String::from_utf8_lossy(&output.stderr);
                return Err(OrionError::Config(format!(
                    "Typing into the active window failed: {}",
                    err_msg.trim()
                )));
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let status = Command::new("xdotool")
                .args(["type", "--delay", "12", "--", text])
                .status();
            match status {
                Ok(s) if s.success() => {}
                Ok(_) => {
                    return Err(OrionError::Config(
                        "Typing into the active window failed.".to_string(),
                    ));
                }
                Err(e) => {
                    return Err(OrionError::Config(format!(
                        "Typing into the active window needs xdotool, which is not installed on this system: {e}"
                    )));
                }
            }
        }

        Ok(format!(
            "Successfully typed {} characters into active window",
            text.len()
        ))
    }

    /// Dispatches an OS keyboard shortcut or sequence.
    pub async fn send_hotkey(&self, keys: &[String]) -> Result<String> {
        let combo = keys.join("+");

        #[cfg(target_os = "windows")]
        {
            let mut sendkeys_str = String::new();
            let mut main_key = String::new();

            for k in keys {
                let lower = k.to_lowercase();
                match lower.as_str() {
                    "ctrl" | "control" => sendkeys_str.push('^'),
                    "alt" => sendkeys_str.push('%'),
                    "shift" => sendkeys_str.push('+'),
                    "enter" | "return" => main_key = "{ENTER}".into(),
                    "tab" => main_key = "{TAB}".into(),
                    "esc" | "escape" => main_key = "{ESC}".into(),
                    "backspace" => main_key = "{BS}".into(),
                    "space" => main_key = " ".into(),
                    "delete" | "del" => main_key = "{DEL}".into(),
                    "up" => main_key = "{UP}".into(),
                    "down" => main_key = "{DOWN}".into(),
                    "left" => main_key = "{LEFT}".into(),
                    "right" => main_key = "{RIGHT}".into(),
                    other => main_key = other.to_uppercase(),
                }
            }
            sendkeys_str.push_str(&main_key);

            // The key names come from the user, and the result is embedded in
            // a PowerShell double-quoted string. `$(...)` in a key name would
            // otherwise be executed rather than typed.
            let escaped = ps_double_quote(&sendkeys_str);

            let ps_script = format!(
                "[System.Reflection.Assembly]::LoadWithPartialName('System.Windows.Forms') | Out-Null; \
                 [System.Windows.Forms.SendKeys]::SendWait(\"{escaped}\");"
            );

            let status = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
                .status()
                .map_err(|e| OrionError::Config(format!("Hotkey failed: {e}")))?;
            if !status.success() {
                return Err(OrionError::Config(format!(
                    "Sending the hotkey '{combo}' failed."
                )));
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            // Only well-known key names are dispatched. An arbitrary string
            // is not a key, and refusing it is better than handing it to an
            // external tool to fail on.
            for k in keys {
                if !is_known_key(k) {
                    return Err(OrionError::Config(format!(
                        "'{k}' is not a key Orion knows how to press."
                    )));
                }
            }
            let status = Command::new("xdotool").args(["key", "--", &combo]).status();
            match status {
                Ok(s) if s.success() => {}
                Ok(_) => {
                    return Err(OrionError::Config(format!(
                        "Sending the hotkey '{combo}' failed."
                    )));
                }
                Err(e) => {
                    return Err(OrionError::Config(format!(
                        "Sending hotkeys needs xdotool, which is not installed on this system: {e}"
                    )));
                }
            }
        }

        Ok(format!("Dispatched keyboard hotkey sequence: {combo}"))
    }
}

/// Turn what a platform saw into Orion's snapshot shape.
///
/// The tree is already Orion's own element shape, so this is a
/// re-wrapping rather than a translation: the windows are listed, the
/// interactive elements are collected, and the text the model reads is
/// formatted from the same tree.
pub fn snapshot_from_tree(tree: super::accessibility::Tree) -> OsSnapshot {
    let active_window = tree.active_window.clone().unwrap_or_default();
    let active_process = tree.active_process.clone().unwrap_or_default();

    // Every window in the tree is a top-level thing the user could
    // switch to.
    let mut visible_windows = Vec::new();
    fn collect_windows(nodes: &[OsElement], out: &mut Vec<WindowSummary>) {
        for node in nodes {
            if node.role == "window" {
                out.push(WindowSummary {
                    handle_id: node.ref_id.clone(),
                    title: node.name.clone(),
                    process_name: node.class_name.clone().unwrap_or_default(),
                    is_active: node.focused,
                    rect: node.rect.unwrap_or([0, 0, 0, 0]),
                });
            }
            collect_windows(&node.children, out);
        }
    }
    collect_windows(&tree.root.children, &mut visible_windows);
    if visible_windows.is_empty() {
        // A tree whose root is itself a window is still a tree with a
        // window in it.
        collect_windows(std::slice::from_ref(&tree.root), &mut visible_windows);
    }

    let mut interactive_refs = Vec::new();
    collect_os_interactive_refs(&tree.root, &active_window, &mut interactive_refs);

    let tree_text = format!(
        "[Active Desktop | Window: {} | Process: {}]\n{}\n",
        if active_window.is_empty() {
            "none"
        } else {
            &active_window
        },
        if active_process.is_empty() {
            "none"
        } else {
            &active_process
        },
        format_os_tree_to_text(&tree.root, 0)
    );

    OsSnapshot {
        active_window,
        active_process,
        visible_windows,
        interactive_refs,
        semantic_tree_text: tree_text,
    }
}

// ---------------------------------------------------------------------------
// Escaping helpers
//
// Every one of these exists because user-supplied text used to reach a
// PowerShell script or a `SendKeys` string unescaped, and in both cases the
// text could change what the script did rather than what it typed.
// ---------------------------------------------------------------------------

/// Escape a value for embedding inside a PowerShell **single-quoted** string.
///
/// A single quote closes the literal. Doubling it keeps the value inside the
/// string, so a target like `x'; Remove-Item C:\; '` is a window title
/// rather than three PowerShell statements.
// The escaping helpers below are used by the Windows and macOS backends.
// On a Linux build they are unused, but they are still compiled and tested
// so that the escaping rules cannot rot on a platform that does not need
// them yet.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
fn ps_single_quote(value: &str) -> String {
    value.replace('\'', "''")
}

/// Escape a value for embedding inside a PowerShell **double-quoted** string.
///
/// Three characters are special there: the backtick, the double quote, and
/// the dollar sign. The dollar sign is the dangerous one — `$(...)` is a
/// subexpression, so an unescaped `$` turns typed text into executed code.
// The escaping helpers below are used by the Windows and macOS backends.
// On a Linux build they are unused, but they are still compiled and tested
// so that the escaping rules cannot rot on a platform that does not need
// them yet.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
fn ps_double_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for c in value.chars() {
        match c {
            '`' => out.push_str("``"),
            '"' => out.push_str("`\""),
            '$' => out.push_str("`$"),
            _ => out.push(c),
        }
    }
    out
}

/// Escape text for a `SendKeys` string.
///
/// `SendKeys` treats `+ ^ % ~` as modifiers, `( ) [ ]` as groups, and `{ }`
/// as literal-key delimiters. Wrapping a metacharacter in braces makes
/// `SendKeys` type it literally, which is what the user meant.
// The escaping helpers below are used by the Windows and macOS backends.
// On a Linux build they are unused, but they are still compiled and tested
// so that the escaping rules cannot rot on a platform that does not need
// them yet.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
fn sendkeys_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '+' | '^' | '%' | '~' | '(' | ')' | '[' | ']' => {
                out.push('{');
                out.push(c);
                out.push('}');
            }
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            _ => out.push(c),
        }
    }
    out
}

/// Escape a value for an AppleScript string literal.
// The escaping helpers below are used by the Windows and macOS backends.
// On a Linux build they are unused, but they are still compiled and tested
// so that the escaping rules cannot rot on a platform that does not need
// them yet.
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
fn apple_script_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The key names Orion knows how to press.
///
/// Anything else is refused rather than handed to an external tool to fail
/// on — and, more importantly, rather than being interpolated into a
/// command.
fn is_known_key(key: &str) -> bool {
    const KNOWN: &[&str] = &[
        "ctrl",
        "control",
        "alt",
        "shift",
        "super",
        "win",
        "meta",
        "command",
        "cmd",
        "fn",
        "enter",
        "return",
        "tab",
        "esc",
        "escape",
        "backspace",
        "space",
        "delete",
        "del",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
        "insert",
        "printscreen",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f6",
        "f7",
        "f8",
        "f9",
        "f10",
        "f11",
        "f12",
    ];
    let lower = key.trim().to_lowercase();
    if KNOWN.contains(&lower.as_str()) {
        return true;
    }
    // A single character is a printable key.
    lower.chars().count() == 1
}

#[cfg(test)]
mod escaping_tests {
    use super::*;

    #[test]
    fn a_single_quote_cannot_close_a_powershell_literal() {
        let payload = "x'; Remove-Item -Recurse C:\\; '";
        let escaped = ps_single_quote(payload);
        // Every quote in the payload must be doubled, so no lone quote can
        // close the literal and let the rest run as PowerShell.
        assert_eq!(
            escaped.matches('\'').count(),
            payload.matches('\'').count() * 2,
            "each quote must be doubled: {escaped}"
        );
        assert_eq!(escaped, "x''; Remove-Item -Recurse C:\\; ''");
    }

    #[test]
    fn a_dollar_sign_cannot_open_a_powershell_subexpression() {
        let escaped = ps_double_quote("$(whoami)");
        assert!(
            !escaped.starts_with("$("),
            "the dollar sign must be escaped: {escaped}"
        );
        assert_eq!(escaped, "`$(whoami)");
    }

    #[test]
    fn a_backtick_cannot_escape_the_escape() {
        let escaped = ps_double_quote("a`b");
        assert_eq!(escaped, "a``b");
    }

    #[test]
    fn a_quote_is_escaped_for_powershell() {
        assert_eq!(ps_double_quote("say \"hi\""), "say `\"hi`\"");
    }

    #[test]
    fn sendkeys_metacharacters_are_made_literal() {
        assert_eq!(sendkeys_escape("1+1"), "1{+}1");
        assert_eq!(sendkeys_escape("50%"), "50{%}");
        assert_eq!(sendkeys_escape("a^b"), "a{^}b");
        assert_eq!(sendkeys_escape("x~y"), "x{~}y");
        assert_eq!(sendkeys_escape("(a)"), "{(}a{)}");
        assert_eq!(sendkeys_escape("[a]"), "{[}a{]}");
    }

    #[test]
    fn sendkeys_braces_are_made_literal() {
        assert_eq!(sendkeys_escape("{enter}"), "{{enter}}");
    }

    #[test]
    fn ordinary_text_is_untouched() {
        let text = "Hello, world! Meeting notes for tomorrow.";
        assert_eq!(sendkeys_escape(text), text);
    }

    #[test]
    fn an_apple_script_quote_cannot_close_the_literal() {
        assert_eq!(apple_script_quote("a\"b"), "a\\\"b");
    }

    #[test]
    fn only_known_keys_are_accepted() {
        assert!(is_known_key("ctrl"));
        assert!(is_known_key("CTRL"));
        assert!(is_known_key("f5"));
        assert!(is_known_key("a"));
        assert!(!is_known_key("; rm -rf /"));
        assert!(!is_known_key("$(whoami)"));
        assert!(!is_known_key(""));
    }
}
