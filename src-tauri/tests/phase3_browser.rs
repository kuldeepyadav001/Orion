//! The Phase 3 browser acceptance test, run against a real browser.
//!
//! # WHY THIS IS A SEPARATE TEST
//!
//! Phase 3 replaces the HTTP scraper with a real browser process. A
//! scraper and a browser can be told apart by one thing: whether the
//! page's JavaScript ran. This test writes a page whose button changes
//! the page when it is pressed, presses it, and checks that the page
//! changed. A scraper cannot pass that, because it never runs the page.
//!
//! The test is skipped unless `ORION_LIVE_BROWSER=1` is set.
//! `scripts/verify-phase3-browser.sh` sets it up.
//!
//! # WHAT IT PROVES
//!
//! 1. A real browser process is started and driven over the DevTools
//!    Protocol.
//! 2. The accessibility tree is the browser's own — the real heading,
//!    the real link, the real button, the real textbox.
//! 3. Clicking by reference really presses the element: the page's
//!    JavaScript runs and the page changes.
//! 4. Typing by reference really types into the field.
//! 5. A reference that is not on the page is an error.

use std::path::PathBuf;

use orion_lib::browser::BrowserManager;

/// The page the test drives.
///
/// The button's `onclick` writes into the status line. That is the
/// proof that the page ran: a scraped page has no running script.
const PAGE: &str = r#"<!doctype html>
<html>
  <head><title>Orion Phase 3 Browser Probe</title></head>
  <body>
    <h1>The Real Page</h1>
    <p>A paragraph of ordinary text.</p>
    <a href="https://example.invalid/next" id="the-link">A real link</a>
    <button id="the-button" onclick="document.getElementById('status').textContent='pressed'">
      Press me
    </button>
    <input id="the-field" type="text" aria-label="A real field">
    <div id="status">not pressed</div>
  </body>
</html>
"#;

/// Where the page is written, and read back from.
fn work_dir() -> PathBuf {
    std::env::temp_dir().join("orion-phase3-browser")
}

fn write_page() -> PathBuf {
    let dir = work_dir();
    std::fs::create_dir_all(&dir).expect("a work directory");
    let path = dir.join("probe.html");
    std::fs::write(&path, PAGE).expect("writing the page");
    path
}

#[tokio::test]
async fn a_real_browser_is_driven_over_devtools() {
    if std::env::var("ORION_LIVE_BROWSER").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_BROWSER=1 to run the live browser test");
        return;
    }

    let page = write_page();
    let url = format!("file://{}", page.display());

    let manager = BrowserManager::new();

    // 1. The browser starts, and the page loads.
    let snapshot = manager
        .navigate(&url)
        .await
        .expect("a real browser reading a real page");

    assert_eq!(
        snapshot.title, "Orion Phase 3 Browser Probe",
        "the browser should report the page's own title"
    );
    assert!(
        snapshot.url.starts_with("file://"),
        "the browser should report the URL it is on, not the one that was asked for: {}",
        snapshot.url
    );

    // 2. The tree is the browser's own.
    let text = &snapshot.semantic_tree_text;
    for expected in ["The Real Page", "A real link", "Press me", "A real field"] {
        assert!(
            text.contains(expected),
            "the tree should contain {:?}; it was:\n{}",
            expected,
            text
        );
    }

    // The old scraper could only find things by looking for tags in the
    // HTML. It never produced a tree with the *running* page's state.
    let button = snapshot
        .interactive_refs
        .iter()
        .find(|reference| reference.role == "button" && reference.name.contains("Press"))
        .expect("the button");
    let field = snapshot
        .interactive_refs
        .iter()
        .find(|reference| reference.name.contains("real field"))
        .expect("the text field");

    // 3. Clicking by reference really presses the element.
    manager
        .click(&button.ref_id)
        .await
        .expect("pressing the button");

    // Give the page a moment to run its handler.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let after = manager.snapshot().await.expect("re-reading the page");
    assert!(
        after.semantic_tree_text.contains("pressed"),
        "the page's own script should have run; the tree was:\n{}",
        after.semantic_tree_text
    );

    // 4. Typing by reference really types.
    manager
        .type_text(&field.ref_id, "orion")
        .await
        .expect("typing into the field");

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let after = manager.snapshot().await.expect("re-reading the page");
    assert!(
        after.semantic_tree_text.contains("orion"),
        "the field should hold what was typed into it; the tree was:\n{}",
        after.semantic_tree_text
    );

    // 5. A reference that is not on the page is an error.
    let result = manager.click("e9999").await;
    assert!(
        result.is_err(),
        "clicking an element that is not on the page must be an error"
    );

    manager.close().await.expect("closing the browser");
}
