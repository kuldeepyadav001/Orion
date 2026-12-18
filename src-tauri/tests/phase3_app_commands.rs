//! The application layer, exercised through Tauri's own IPC.
//!
//! # WHY THIS FILE EXISTS
//!
//! Phase 3 proved that the platform can really be seen and really acted
//! on, but it proved it from the *managers*: `tests/phase3_browser.rs`
//! drove `BrowserManager` and `tests/phase3_accessibility.rs` drove
//! the accessibility backend. Both are below the application layer.
//!
//! Between the manager and the user there is a layer that nothing
//! covered: the Tauri command. A command that is never registered, a
//! command whose argument name does not match what the frontend sends,
//! a command that skips the broker, a command that forgets the global
//! action opt-in — every one of those is invisible to a test that calls
//! the manager directly, and every one of them is exactly the kind of
//! defect that makes a button do nothing.
//!
//! So these tests drive the *real* command list — `orion_lib::app_invoke_handler`,
//! the same list the shipped application registers — through Tauri's mock
//! runtime. The broker, the executor, the browser manager and the desktop
//! manager behind those commands are the real ones.
//!
//! # WHAT IS ASSERTED
//!
//! 1. The browser and desktop commands are registered and routed.
//! 2. A T2 action is held for the user's approval and is not run first.
//! 3. The confirmation prompt names the element in human words and never
//!    prints an internal reference.
//! 4. A reference that resolves to nothing is an error, not a click
//!    somewhere else.
//! 5. A command that is missing its argument is refused at the IPC
//!    boundary, where the mistake actually is.
//! 6. The global action opt-in still guards these paths.

use std::path::PathBuf;

use orion_lib::{actions, build_app_state, db::Db, profiler::HardwareProfile, profiler::Tier};
use serde_json::{json, Value};

type MockApp = tauri::App<tauri::test::MockRuntime>;
type MockWebview = tauri::WebviewWindow<tauri::test::MockRuntime>;

/// A throwaway application: its own database, its own data directory.
///
/// Everything is removed when the test ends, so a test can never touch
/// the user's own Orion data.
struct TempApp {
    dir: PathBuf,
}

impl Drop for TempApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A machine with just enough RAM to run something.
fn profile() -> HardwareProfile {
    HardwareProfile {
        total_ram_gib: 8.0,
        available_ram_gib: 4.0,
        cpu_cores: 2,
        cpu_brand: "test".into(),
        gpu_vendor: None,
        gpu_vram_gib: None,
        gpu_integrated: false,
        free_disk_gib: 20.0,
        os: "linux".into(),
        arch: "x86_64".into(),
        simulated: true,
    }
}

/// Build the application on a temporary database, with actions enabled.
///
/// Actions are enabled because every command under test is an action, and
/// the opt-in is itself asserted by its own test below.
fn temp_app(enable_actions: bool) -> (TempApp, MockApp, MockWebview) {
    let dir = std::env::temp_dir().join(format!("orion-app-cmd-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create the temporary directory");

    let db = Db::open(&dir.join("orion.db")).expect("open the temporary database");
    if enable_actions {
        actions::set(&db, true, true).expect("record the action opt-in");
    }

    let state = build_app_state(
        db,
        &dir,
        "test-session".to_string(),
        profile(),
        Tier::T1,
        Default::default(),
        Default::default(),
    );

    let app = tauri::test::mock_builder()
        .manage(state)
        .invoke_handler(orion_lib::app_invoke_handler())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("build the mock application");

    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();

    (TempApp { dir }, app, webview)
}

/// Send an IPC message.
///
/// The result is the body the frontend would receive on success, or the
/// error it would receive on failure. Both are JSON, and the tests below
/// say which they expect.
fn invoke(webview: &MockWebview, cmd: &str, body: Value) -> Value {
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::webview::InvokeRequest;

    let response = tauri::test::get_ipc_response(
        webview,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: "tauri://localhost".parse().unwrap(),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        },
    );

    match response {
        Ok(body) => body.deserialize::<Value>().expect("a JSON body"),
        Err(error) => error,
    }
}

/// The text of a failed call.
///
/// Tauri reports a command's own errors as a plain string; the runtime's
/// own refusals — a missing argument, an unknown command — come back as
/// an object. Both are read the same way here.
fn error_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(_) => value
            .get("message")
            .and_then(|m| m.as_str())
            .map(String::from)
            .unwrap_or_else(|| value.to_string()),
        other => other.to_string(),
    }
}

/// True when the call failed.
fn failed(value: &Value) -> bool {
    !value.get("status").is_some() || value.get("status").is_some_and(|s| s.is_null())
}

/// The confirmation ticket a held action carries.
fn ticket_of(value: &Value) -> String {
    value
        .get("confirmation")
        .and_then(|c| c.get("ticket_id"))
        .or_else(|| value.get("ticket_id"))
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .to_string()
}

/// The browser and desktop commands are registered and routed.
///
/// Before this, a command that was never added to the handler would have
/// answered "command not found" and the frontend's catch block would have
/// swallowed it.
#[test]
fn the_browser_and_desktop_commands_are_registered() {
    let (_temp, _app, webview) = temp_app(true);

    for cmd in [
        "browser_status",
        "browser_click",
        "browser_type",
        "browser_navigate",
        "browser_snapshot",
        "browser_last_page",
        "desktop_snapshot",
        "desktop_click",
    ] {
        let response = invoke(
            &webview,
            cmd,
            json!({ "elementRef": "e1", "url": "https://example.invalid", "text": "hello" }),
        );
        let message = error_text(&response);
        assert!(
            !message.contains("not found") && !message.contains("unknown command"),
            "'{cmd}' is not registered: {response}",
        );
    }
}

/// A browser click is T2, so the broker holds it for the user.
///
/// The point is not the tier — it is that the action did *not* run
/// before the user answered. The response carries a ticket, not a result.
#[test]
fn a_browser_click_waits_for_the_user_before_it_runs() {
    let (_temp, _app, webview) = temp_app(true);

    let response = invoke(
        &webview,
        "browser_click",
        json!({ "elementRef": "e1", "elementLabel": "Search" }),
    );

    let confirmation = response
        .get("confirmation")
        .unwrap_or_else(|| panic!("the click should have been held: {response}"));
    assert_eq!(
        confirmation.get("status").and_then(|s| s.as_str()),
        Some("needs_confirmation"),
        "a T2 action must be held for approval: {response}",
    );
    assert!(
        confirmation
            .get("ticket_id")
            .and_then(|t| t.as_str())
            .is_some(),
        "a held action must carry a ticket: {response}",
    );
    assert!(
        response.get("page").is_none() || response.get("page").is_some_and(|p| p.is_null()),
        "no page may be shown before the action ran: {response}",
    );
}

/// The confirmation prompt names the element, and never the reference.
///
/// An internal reference is a handle for Orion, not for the user. The
/// prompt is read by the user, so it says what will be pressed.
#[test]
fn the_confirmation_prompt_does_not_print_an_internal_reference() {
    let (_temp, _app, webview) = temp_app(true);

    let response = invoke(
        &webview,
        "browser_click",
        json!({ "elementRef": "e42", "elementLabel": "Search" }),
    );

    let prompt = response
        .get("confirmation")
        .and_then(|c| c.get("prompt"))
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();

    assert!(
        prompt.contains("Search"),
        "the prompt should name the element: {prompt}",
    );
    assert!(
        !prompt.contains("e42"),
        "the prompt must not print an internal reference: {prompt}",
    );
}

/// Typing is held as well, and the prompt names the element.
#[test]
fn a_browser_type_waits_for_the_user_before_it_runs() {
    let (_temp, _app, webview) = temp_app(true);

    let response = invoke(
        &webview,
        "browser_type",
        json!({ "elementRef": "e7", "text": "hello", "elementLabel": "Search box" }),
    );

    let confirmation = response
        .get("confirmation")
        .unwrap_or_else(|| panic!("the typing should have been held: {response}"));
    assert_eq!(
        confirmation.get("status").and_then(|s| s.as_str()),
        Some("needs_confirmation"),
        "a T2 action must be held for approval: {response}",
    );
    let prompt = confirmation
        .get("prompt")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(prompt.contains("Search box"), "prompt was: {prompt}");
    assert!(!prompt.contains("e7"), "prompt was: {prompt}");
}

/// A reference that resolves to nothing is an error.
///
/// This is the coordinate-fallback defence. The old desktop path looked a
/// reference up in the cached snapshot and, when it was not there, clicked
/// `[200, 200]` — which on a real desktop is how "click the thing I meant"
/// becomes "destroy whatever was in the corner". An unknown reference
/// must fail instead.
#[test]
fn a_desktop_click_on_an_unknown_reference_fails_instead_of_clicking_something_else() {
    let (_temp, _app, webview) = temp_app(true);

    // First the action is held for approval, exactly as a real one is.
    let held = invoke(
        &webview,
        "desktop_click",
        json!({ "elementRef": "@d999", "elementLabel": "Save" }),
    );
    assert_eq!(
        held.get("status").and_then(|s| s.as_str()),
        Some("needs_confirmation"),
        "held for approval: {held}",
    );

    // Then the user allows it, and the action runs — and fails, because
    // there is no such element. It must not click a coordinate instead.
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "held action had no ticket: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        failed(&confirmed),
        "clicking an element that is not there must fail: {confirmed}",
    );
    let message = error_text(&confirmed);
    assert!(
        message.contains("@d999") || message.contains("no element"),
        "the error should say the element is not there: {message}",
    );
}

/// The global opt-in still guards these paths.
///
/// The browser commands are actions on the user's machine. With actions
/// off, they must not run — not even the ones that only read.
#[test]
fn the_global_action_opt_in_still_guards_the_browser_commands() {
    let (_temp, _app, webview) = temp_app(false);

    let response = invoke(
        &webview,
        "browser_click",
        json!({ "elementRef": "e1", "elementLabel": "Search" }),
    );

    assert!(
        failed(&response),
        "with actions off, a browser click must be refused: {response}",
    );
    let message = error_text(&response);
    assert!(
        message.contains("turned off"),
        "the refusal should say actions are off: {message}",
    );
}

/// A command that is missing its argument is refused at the boundary.
///
/// The frontend sends `elementRef`; the backend asks for `element_ref`.
/// Tauri's IPC layer maps one onto the other. If that mapping breaks, the
/// mistake shows up here rather than as a silent no-op in the panel.
#[test]
fn a_browser_click_without_its_element_is_refused() {
    let (_temp, _app, webview) = temp_app(true);

    let response = invoke(&webview, "browser_click", json!({}));

    assert!(
        failed(&response),
        "a click with no element must be refused: {response}",
    );
    let message = error_text(&response);
    assert!(
        message.contains("elementRef") || message.contains("element"),
        "the refusal should name the missing argument: {message}",
    );
}

/// The browser reports no page until one has really been loaded.
///
/// The panel used to open on a page of canned Yahoo Finance text. The
/// first thing the command layer can say is the truth: nothing has been
/// loaded yet.
#[test]
fn there_is_no_page_until_one_has_been_loaded() {
    let (_temp, _app, webview) = temp_app(true);

    let response = invoke(&webview, "browser_last_page", json!({}));
    assert!(
        response.is_null(),
        "an unloaded browser must report no page: {response}",
    );
}

/* ------------------------------------------------------------------ */
/* the same paths, against a real browser and a real desktop           */
/* ------------------------------------------------------------------ */

/// The page the live test drives.
///
/// The button's `onclick` writes into the status line. That is the
/// proof that the page ran: a scraped page has no running script.
const LIVE_PAGE: &str = r#"<!doctype html>
<html>
  <head><title>Orion Application Layer Probe</title></head>
  <body>
    <h1>The Real Page</h1>
    <p>A paragraph of ordinary text.</p>
    <button id="the-button" onclick="document.getElementById('status').textContent='pressed'">
      Press me
    </button>
    <input id="the-field" type="text" aria-label="A real field">
    <div id="status">not pressed</div>
  </body>
</html>
"#;

/// Write the probe page and return its URL.
fn live_page_url() -> String {
    let dir = std::env::temp_dir().join("orion-phase3-app");
    std::fs::create_dir_all(&dir).expect("a work directory");
    let path = dir.join("probe.html");
    std::fs::write(&path, LIVE_PAGE).expect("writing the page");
    format!("file://{}", path.display())
}

/// A real page, navigated, pressed and typed into — through the commands.
///
/// This is the whole application path: the IPC boundary, the broker,
/// the confirmation ticket the user answers, the executor, and a real
/// Chromium process. The button's own script is what proves it.
#[test]
fn a_real_page_is_navigated_pressed_and_typed_through_the_application_layer() {
    if std::env::var("ORION_LIVE_BROWSER").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_BROWSER=1 to run the live browser test");
        return;
    }

    let (_temp, _app, webview) = temp_app(true);
    let url = live_page_url();

    // 1. The navigation is held for approval — it is an outbound
    //    request — and the user allows it.
    let held = invoke(&webview, "browser_navigate", json!({ "url": url }));
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "the navigation was not held: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        !failed(&confirmed),
        "the navigation should have run: {confirmed}",
    );

    // 2. The panel now has a real page.
    let page = invoke(&webview, "browser_last_page", json!({}));
    let tree = page
        .get("semantic_tree_text")
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        tree.contains("The Real Page") && tree.contains("Press me"),
        "the page should be the real one: {page}",
    );

    // 3. The button is found by the name the page gives it, and it is
    //    pressed by reference.
    let refs = page
        .get("interactive_refs")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default();
    let button = refs
        .iter()
        .find(|r| {
            r.get("role").and_then(|v| v.as_str()) == Some("button")
                && r.get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|n| n.contains("Press"))
        })
        .expect("the button on the page");
    let button_ref = button.get("ref_id").and_then(|v| v.as_str()).unwrap();
    let field = refs
        .iter()
        .find(|r| {
            r.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.contains("real field"))
        })
        .expect("the field on the page");
    let field_ref = field.get("ref_id").and_then(|v| v.as_str()).unwrap();

    let held = invoke(
        &webview,
        "browser_click",
        json!({ "elementRef": button_ref, "elementLabel": "Press me" }),
    );
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "the click was not held: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        !failed(&confirmed),
        "the click should have run: {confirmed}"
    );

    // 4. The page's own script ran. A scraper cannot do this.
    let after = invoke(&webview, "browser_last_page", json!({}));
    let tree = after
        .get("semantic_tree_text")
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        tree.contains("pressed"),
        "the page's own script should have run; the tree was:\n{tree}",
    );

    // 5. Typing goes through the same path.
    let held = invoke(
        &webview,
        "browser_type",
        json!({ "elementRef": field_ref, "text": "orion", "elementLabel": "A real field" }),
    );
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "the typing was not held: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        !failed(&confirmed),
        "the typing should have run: {confirmed}"
    );

    let after = invoke(&webview, "browser_last_page", json!({}));
    let tree = after
        .get("semantic_tree_text")
        .and_then(|t| t.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        tree.contains("orion"),
        "the field should hold what was typed into it; the tree was:\n{tree}",
    );
}

/// A real desktop control is pressed — through the commands.
///
/// The snapshot comes from the platform's own accessibility API, the
/// reference is the platform's own handle, and the press is the
/// platform's own "click" action. Nothing here is a coordinate.
#[test]
fn a_real_desktop_control_is_pressed_through_the_application_layer() {
    if std::env::var("ORION_LIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_DESKTOP=1 to run the live desktop test");
        return;
    }

    let expected_window =
        std::env::var("ORION_LIVE_EXPECT_WINDOW").unwrap_or_else(|_| "Orion Phase 3 Probe".into());

    let (_temp, _app, webview) = temp_app(true);

    // 1. The desktop is read through the real accessibility API.
    let snapshot = invoke(&webview, "desktop_snapshot", json!({}));
    let snap = snapshot.get("snapshot").cloned().unwrap_or(Value::Null);
    let active = snap
        .get("active_window")
        .and_then(|w| w.as_str())
        .unwrap_or_default();
    assert!(
        active.contains(&expected_window),
        "the active window should be {expected_window:?}, it was {active:?}",
    );

    let refs = snap
        .get("interactive_refs")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !refs.is_empty(),
        "the real desktop should have named some controls: {snapshot}",
    );

    // 2. One of them is pressed by reference — no coordinates at all.
    let target = refs
        .iter()
        .find(|r| {
            r.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("accept"))
        })
        .or_else(|| {
            refs.iter().find(|r| {
                r.get("role")
                    .and_then(|v| v.as_str())
                    .is_some_and(|role| role.eq_ignore_ascii_case("button"))
            })
        })
        .expect("a control to press");
    let target_ref = target.get("ref_id").and_then(|v| v.as_str()).unwrap();
    let target_name = target
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("the control");

    let held = invoke(
        &webview,
        "desktop_click",
        json!({ "elementRef": target_ref, "elementLabel": target_name }),
    );
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "the click was not held: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        !failed(&confirmed),
        "pressing {target_name:?} should have worked: {confirmed}",
    );

    // 3. A reference that is not on the screen is an error, and nothing
    //    is pressed instead.
    let held = invoke(
        &webview,
        "desktop_click",
        json!({ "elementRef": "@d9999", "elementLabel": "Nothing" }),
    );
    let ticket = ticket_of(&held);
    assert!(!ticket.is_empty(), "the click was not held: {held}");
    let confirmed = invoke(
        &webview,
        "broker_confirm_ticket",
        json!({ "ticketId": ticket }),
    );
    assert!(
        failed(&confirmed),
        "pressing an element that is not there must fail: {confirmed}",
    );
}
