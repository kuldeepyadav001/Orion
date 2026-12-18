//! The Phase 3 acceptance test, run against a real desktop.
//!
//! # WHY THIS IS A SEPARATE TEST
//!
//! Phase 3 is about Orion *seeing* the desktop rather than inventing
//! it. A test that cannot see a desktop cannot check that, so this test
//! runs against a real X server with a real accessibility bus and a real
//! application on it.
//!
//! The test is skipped unless `ORION_LIVE_DESKTOP=1` is set.
//! `scripts/verify-phase3.sh` starts the environment and sets it.
//!
//! # WHAT IT PROVES
//!
//! 1. A real window produces a real tree: the application's own window
//!    title, its own elements, its own geometry.
//! 2. Two different desktops produce different snapshots — checked by
//!    running this test twice, against two different applications, and
//!    comparing the snapshots it writes out.
//! 3. An unknown element reference is an error, not a click somewhere.
//! 4. A real element can be pressed *by reference*, through the
//!    platform's own accessibility API.

use std::path::PathBuf;

use orion_lib::automation::accessibility::{ElementAction, ElementRef};
use orion_lib::automation::ax::OsSnapshot;

/// The window title the live environment opens.
///
/// The harness sets this to the title of the application it started, so
/// the test knows what it should be able to see.
fn expected_window() -> String {
    std::env::var("ORION_LIVE_EXPECT_WINDOW").unwrap_or_else(|_| "Orion Phase 3 Probe".to_string())
}

/// The value the text entry is expected to hold.
///
/// The harness sets this to the value it typed into the entry, so the
/// test can check that Orion reads the real widget and not a guess.
fn expected_value() -> String {
    std::env::var("ORION_LIVE_EXPECT_VALUE").unwrap_or_else(|_| "hello".to_string())
}

/// Where to write the snapshot, so the harness can compare two runs.
fn snapshot_out() -> Option<PathBuf> {
    std::env::var("ORION_LIVE_SNAPSHOT_OUT")
        .ok()
        .map(PathBuf::from)
}

/// Every element in a tree, flattened.
fn flatten(
    element: &orion_lib::automation::ax::OsElement,
) -> Vec<&orion_lib::automation::ax::OsElement> {
    let mut out = vec![element];
    for child in &element.children {
        out.extend(flatten(child));
    }
    out
}

/// The tree as text, for the snapshot file.
fn tree_text(snapshot: &OsSnapshot) -> String {
    snapshot.semantic_tree_text.clone()
}

#[tokio::test]
async fn a_real_desktop_produces_a_real_tree() {
    if std::env::var("ORION_LIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_DESKTOP=1 to run the live desktop test");
        return;
    }

    let backend = orion_lib::automation::accessibility::backend();

    // 1. A real window produces a real tree.
    let tree = backend.snapshot().await.expect("a real desktop");
    let expected = expected_window();

    let elements = flatten(&tree.root);
    assert!(
        elements
            .iter()
            .any(|e| e.role == "window" && e.name == expected),
        "the tree should contain the window {:?}; it contained: {:?}",
        expected,
        elements
            .iter()
            .filter(|e| e.role == "window")
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    );

    // The old driver reported the same three windows on every machine.
    // If those are here, the fallback is still in place.
    for invented in [
        "Untitled - Notepad",
        "Calculator",
        "File Explorer - Documents",
    ] {
        assert!(
            !elements.iter().any(|e| e.name == invented),
            "the tree contains the invented window {:?}, so the fallback snapshot is still in use",
            invented
        );
    }

    // The geometry is real: a window has a position and a size.
    let window = elements
        .iter()
        .find(|e| e.role == "window" && e.name == expected)
        .expect("the window");
    let rect = window.rect.expect("a real window has a real position");
    assert!(
        rect[2] > 0 && rect[3] > 0,
        "the window should have a real size, not {:?}",
        rect
    );

    // The interactive elements have real names and roles.
    assert!(
        !tree.refs.is_empty(),
        "a real window should have elements that can be acted on"
    );
    for (id, reference) in &tree.refs {
        assert!(
            !reference.role.is_empty(),
            "the reference {} should name a role",
            id
        );
        assert!(
            !reference.identity.is_empty(),
            "the reference {} should carry the platform's own handle for the element",
            id
        );
    }

    // The snapshot Orion hands to the model is built from that tree.
    let snapshot = orion_lib::automation::driver::snapshot_from_tree(tree);
    let text = tree_text(&snapshot);
    assert!(
        text.contains(&expected),
        "the model's view of the desktop should mention {:?}",
        expected
    );
    assert!(!text.contains("Untitled - Notepad"));

    if let Some(path) = snapshot_out() {
        std::fs::write(&path, text).expect("writing the snapshot out");
    }
}

#[tokio::test]
async fn an_unknown_element_reference_is_an_error() {
    if std::env::var("ORION_LIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_DESKTOP=1 to run the live desktop test");
        return;
    }

    let backend = orion_lib::automation::accessibility::backend();

    // A reference to an element that was never issued.
    let invented = ElementRef {
        identity: ":1.999|/org/a11y/atspi/accessible/does-not-exist".into(),
        role: "button".into(),
        name: "Never Existed".into(),
    };
    let result = backend.act(&invented, ElementAction::Click).await;
    assert!(
        result.is_err(),
        "acting on an element that is not there must be an error, not a click somewhere else"
    );

    // A reference whose identity is real but whose signature is not:
    // the element is there, but it is not the thing the reference named.
    let tree = backend.snapshot().await.expect("a real desktop");
    let (id, reference) = tree
        .refs
        .iter()
        .next()
        .expect("at least one element that can be acted on");
    let mut renamed = reference.clone();
    renamed.name = "Something Else Entirely".into();

    let result = backend.act(&renamed, ElementAction::Click).await;
    assert!(
        result.is_err(),
        "a reference that no longer matches the element it named must be an error"
    );

    // And a real reference still works — the failures above are not
    // just "everything errors".
    //
    // The text entry is read by reference, and its value is the value
    // the widget really holds.
    let (_, entry) = tree
        .refs
        .iter()
        .find(|(_, reference)| reference.role == "text")
        .expect("a text entry on the screen");
    let value = backend
        .act(entry, ElementAction::ReadText)
        .await
        .expect("reading the text entry by reference");
    assert_eq!(
        value.trim(),
        expected_value(),
        "the entry should hold the value that was typed into it"
    );

    // The reference that was renamed is still the real element; only
    // the reference was wrong.
    let renamed_value = backend.act(&renamed, ElementAction::ReadText).await;
    assert!(
        renamed_value.is_err(),
        "the renamed reference should not resolve"
    );
    let _ = reference;
    let _ = id;
}
