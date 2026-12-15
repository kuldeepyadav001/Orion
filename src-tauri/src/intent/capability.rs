//! Turning a recognised capability into something the broker can price.
//!
//! # WHY THIS IS SEPARATE FROM THE INTENT STEP
//!
//! The intent step decides *what* the user asked for. This module turns
//! that into concrete steps: which application on the allowlist, which
//! folder, which URL.
//!
//! Keeping them apart means the allowlist is enforced in exactly one
//! place. A capability that names an application Orion is not allowed to
//! open becomes a refusal with a reason — not a launch.
//!
//! # WHY A FOLDER IS NOT A PATH
//!
//! "Open my documents" is a request for a folder, and a folder is a path.
//! If the user's words became the path, then "open /etc/shadow" would be
//! a request Orion could carry out. So the words are matched against a
//! fixed list of well-known folders, and the path comes from the
//! operating system.

use crate::automation::{apps, folders};
use crate::broker::tier::{CapabilityStep, DesktopActionStep};

use super::{Capability, CapabilityKind};

/// The search endpoint a web search goes to.
///
/// The plan is explicit about this: the search goes to a URL, not into a
/// search box. No keystrokes, no screen scraping.
pub const SEARCH_ENDPOINT: &str = "https://duckduckgo.com/?q=";

/// What a capability resolves to.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    /// Steps for the broker to price and the executor to run.
    Steps(Vec<CapabilityStep>),
    /// A web search that the chat path answers from.
    Search { query: String },
    /// The capability is answered without touching the computer.
    Answer(String),
    /// The request cannot be carried out, and this says why.
    Refusal(String),
}

/// Correct the *kind* of an "open" request when the named target is real
/// but is the other kind of thing.
///
/// # WHY THIS EXISTS
///
/// The model has to say whether "open the file manager" means opening an
/// application or opening a folder, and a small model gets it wrong: it
/// answered `open_folder` for "file manager" and `launch_app` for
/// "downloads". Both were wrong, and the first one was a *refusal*,
/// because "file manager" is not a folder.
///
/// But whether "file manager" is an application or a folder is not a
/// matter of opinion. It is a fact about Orion's allowlist, and Orion
/// already knows it: `file manager` is an alias of the file-explorer
/// application, and `downloads` is a known folder. The model decided
/// that the user wants something opened and named it; the mapping
/// decides which concrete action that name maps to.
///
/// # WHAT IT IS NOT
///
/// This is not the keyword matcher this phase replaced. That one chose
/// *whether to act* from the words in the sentence. This one runs after
/// the model has already decided to act and has named a target, and it
/// can only move a request between two allowlisted things: an
/// application on the list, or a known folder. It cannot introduce an
/// application, and it cannot produce a path.
///
/// # WHEN IT DOES NOT APPLY
///
/// Only to `launch_app` and `open_folder`, and only when the target is
/// not valid for the kind the model chose and *is* valid for the other
/// one. If the target is neither, the request is refused as before.
pub fn correct_target(mut capability: Capability) -> Capability {
    let Some(target) = capability.target.clone() else {
        return capability;
    };

    match capability.kind {
        CapabilityKind::LaunchApp
            if apps::resolve(&target).is_none() && folders::resolve(&target).is_some() =>
        {
            capability.kind = CapabilityKind::OpenFolder;
            capability.reason = format!(
                "{} ('{target}' is a folder, not an application)",
                capability.reason
            );
        }
        CapabilityKind::OpenFolder
            if folders::resolve(&target).is_none() && apps::resolve(&target).is_some() =>
        {
            capability.kind = CapabilityKind::LaunchApp;
            capability.reason = format!(
                "{} ('{target}' is an application, not a folder)",
                capability.reason
            );
        }
        _ => {}
    }

    capability
}

/// Resolve a capability into steps.
pub fn resolve(capability: &Capability) -> Resolved {
    match capability.kind {
        CapabilityKind::LaunchApp => launch_app(capability),
        CapabilityKind::OpenFolder => open_folder(capability),
        CapabilityKind::BrowseUrl => browse_url(capability),
        CapabilityKind::SearchWeb => search_web(capability),
        CapabilityKind::SearchInBrowser => search_in_browser(capability),
        CapabilityKind::TypeText => type_text(capability),
        CapabilityKind::CloseWindow => close_window(capability),
        CapabilityKind::FocusWindow => focus_window(capability),
        CapabilityKind::Calculate => calculate(capability),
    }
}

/// Open an application.
///
/// The allowlist is the boundary. A request for an application that is not
/// on it is refused with a message that names what *is* available.
fn launch_app(capability: &Capability) -> Resolved {
    let Some(target) = capability.target.as_deref() else {
        return Resolved::Refusal(format!(
            "Which application should I open? Orion can open: {}.",
            apps::names().join(", ")
        ));
    };

    let Some(entry) = apps::resolve(target) else {
        return Resolved::Refusal(apps::refusal_message(target));
    };

    // The canonical id is used, not the user's words, so the audit record
    // says which application ran however the user phrased it.
    Resolved::Steps(vec![CapabilityStep::Desktop(DesktopActionStep::Launch {
        app: entry.id.to_string(),
    })])
}

/// Open a folder in the file manager.
fn open_folder(capability: &Capability) -> Resolved {
    let Some(target) = capability.target.as_deref() else {
        return Resolved::Refusal(format!(
            "Which folder should I open? Orion can open: {}.",
            folders::names().join(", ")
        ));
    };

    let Some(folder) = folders::resolve(target) else {
        return Resolved::Refusal(folders::refusal_message(target));
    };

    let Some(path) = folders::path_for(folder) else {
        return Resolved::Refusal(format!(
            "This system does not have a '{}' folder.",
            folder.label
        ));
    };

    Resolved::Steps(vec![CapabilityStep::Desktop(
        DesktopActionStep::OpenFolder {
            path: path.to_string_lossy().to_string(),
        },
    )])
}

/// Open a web address.
fn browse_url(capability: &Capability) -> Resolved {
    let Some(target) = capability.target.as_deref() else {
        return Resolved::Refusal("Which address should I open?".to_string());
    };

    let url = normalise_url(target);
    Resolved::Steps(vec![CapabilityStep::BrowserNavigate { url }])
}

/// Search the web.
///
/// This is answered from the search results, not by opening a browser. The
/// user asked a question and wants an answer.
fn search_web(capability: &Capability) -> Resolved {
    let Some(text) = capability.text.as_deref() else {
        return Resolved::Refusal("What should I search for?".to_string());
    };

    if text.trim().is_empty() {
        return Resolved::Refusal("What should I search for?".to_string());
    }

    Resolved::Search {
        query: text.trim().to_string(),
    }
}

/// Open the browser and search for something.
///
/// The request is turned into a URL, so the search is a navigation and
/// not a set of keystrokes. The browser is opened first, because the user
/// asked to see it.
fn search_in_browser(capability: &Capability) -> Resolved {
    let Some(text) = capability.text.as_deref() else {
        return Resolved::Refusal("What should I search for?".to_string());
    };

    if text.trim().is_empty() {
        return Resolved::Refusal("What should I search for?".to_string());
    }

    let url = format!("{SEARCH_ENDPOINT}{}", percent_encode(text.trim()));

    Resolved::Steps(vec![
        CapabilityStep::Desktop(DesktopActionStep::Launch {
            app: "browser".to_string(),
        }),
        CapabilityStep::BrowserNavigate { url },
    ])
}

/// Write some text.
///
/// The text goes into Notepad, which is the only application Orion is
/// allowed to type into without the user naming a target.
fn type_text(capability: &Capability) -> Resolved {
    let Some(text) = capability.text.as_deref() else {
        return Resolved::Refusal("What should I write?".to_string());
    };

    Resolved::Steps(vec![
        CapabilityStep::Desktop(DesktopActionStep::Launch {
            app: "notepad".to_string(),
        }),
        CapabilityStep::Desktop(DesktopActionStep::Focus {
            target: "Notepad".to_string(),
        }),
        CapabilityStep::Desktop(DesktopActionStep::Type {
            text: text.to_string(),
        }),
    ])
}

/// Close a window.
fn close_window(capability: &Capability) -> Resolved {
    let Some(target) = capability.target.as_deref() else {
        return Resolved::Refusal("Which window should I close?".to_string());
    };

    Resolved::Steps(vec![CapabilityStep::Desktop(DesktopActionStep::Close {
        target: target.to_string(),
    })])
}

/// Bring a window to the front.
fn focus_window(capability: &Capability) -> Resolved {
    let Some(target) = capability.target.as_deref() else {
        return Resolved::Refusal("Which window should I bring forward?".to_string());
    };

    Resolved::Steps(vec![CapabilityStep::Desktop(DesktopActionStep::Focus {
        target: target.to_string(),
    })])
}

/// Work out a number.
///
/// This is answered, not performed. Opening a window to do arithmetic is
/// exactly the kind of unnecessary action the intent step exists to
/// avoid, and the answer is the same either way.
fn calculate(capability: &Capability) -> Resolved {
    let Some(text) = capability.text.as_deref() else {
        return Resolved::Refusal("What should I work out?".to_string());
    };

    match crate::automation::math::extract(text) {
        Some((_, _, result)) => Resolved::Answer(format!("That is {result}.")),
        None => Resolved::Refusal(
            "I could not work that out. I handle +, -, *, / and % with numbers in them."
                .to_string(),
        ),
    }
}

/// The reply sent when a plan runs.
pub fn success_answer(capability: &Capability) -> String {
    let target = capability.target.as_deref().unwrap_or("");
    match capability.kind {
        CapabilityKind::LaunchApp => format!("Opened {target}."),
        CapabilityKind::OpenFolder => format!("Opened the {target} folder."),
        CapabilityKind::BrowseUrl => format!("Opened {target}."),
        CapabilityKind::SearchInBrowser => format!(
            "Opened the browser and searched for '{}'.",
            capability.text.as_deref().unwrap_or("")
        ),
        CapabilityKind::TypeText => format!(
            "Wrote '{}' into Notepad.",
            capability.text.as_deref().unwrap_or("")
        ),
        CapabilityKind::CloseWindow => format!("Closed {target}."),
        CapabilityKind::FocusWindow => format!("Brought {target} to the front."),
        CapabilityKind::SearchWeb | CapabilityKind::Calculate => String::new(),
    }
}

/// The reply sent when a plan fails.
pub fn failure_answer(capability: &Capability, error: &str) -> String {
    let what = match capability.kind {
        CapabilityKind::LaunchApp => "open that application",
        CapabilityKind::OpenFolder => "open that folder",
        CapabilityKind::BrowseUrl => "open that address",
        CapabilityKind::SearchWeb => "run that search",
        CapabilityKind::SearchInBrowser => "run that search",
        CapabilityKind::TypeText => "write that text",
        CapabilityKind::CloseWindow => "close that window",
        CapabilityKind::FocusWindow => "bring that window forward",
        CapabilityKind::Calculate => "work that out",
    };
    format!("I could not {what}: {error}")
}

/// Add a scheme to an address that has none.
fn normalise_url(target: &str) -> String {
    let trimmed = target.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

/// Percent-encode a search phrase.
///
/// Only the characters that actually break a query string are encoded.
/// A space becomes `+`, which every search engine understands.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// The model names the target; Orion's allowlist says what kind of
    /// thing it is. These are the two ways the model gets it wrong, and
    /// both were seen from the real model.
    #[test]
    fn a_target_that_is_really_a_folder_is_corrected() {
        // The model said launch_app for "downloads".
        let capability = Capability {
            kind: CapabilityKind::LaunchApp,
            target: Some("downloads".into()),
            text: None,
            confidence: 0.9,
            reason: "the user asked to open downloads".into(),
        };
        let corrected = super::correct_target(capability);
        assert_eq!(corrected.kind, CapabilityKind::OpenFolder);
        assert!(
            corrected.reason.contains("is a folder"),
            "the correction must be visible in the reason: {}",
            corrected.reason
        );
    }

    #[test]
    fn a_target_that_is_really_an_application_is_corrected() {
        // The model said open_folder for "file manager".
        let capability = Capability {
            kind: CapabilityKind::OpenFolder,
            target: Some("file manager".into()),
            text: None,
            confidence: 1.0,
            reason: "the user asked to open the file manager".into(),
        };
        let corrected = super::correct_target(capability);
        assert_eq!(corrected.kind, CapabilityKind::LaunchApp);
        assert!(
            corrected.reason.contains("is an application"),
            "the correction must be visible in the reason: {}",
            corrected.reason
        );
    }

    /// A target that is neither is left alone, so the refusal still says
    /// the right thing.
    #[test]
    fn a_target_that_is_neither_is_left_alone() {
        let capability = Capability {
            kind: CapabilityKind::LaunchApp,
            target: Some("curl".into()),
            text: None,
            confidence: 0.9,
            reason: "test".into(),
        };
        let corrected = super::correct_target(capability);
        assert_eq!(corrected.kind, CapabilityKind::LaunchApp);
        assert_eq!(corrected.reason, "test");
    }

    /// A right answer is not touched.
    #[test]
    fn a_correct_target_is_not_changed() {
        let capability = Capability {
            kind: CapabilityKind::LaunchApp,
            target: Some("notepad".into()),
            text: None,
            confidence: 0.9,
            reason: "test".into(),
        };
        let corrected = super::correct_target(capability);
        assert_eq!(corrected.kind, CapabilityKind::LaunchApp);
        assert_eq!(corrected.reason, "test");

        let capability = Capability {
            kind: CapabilityKind::OpenFolder,
            target: Some("pictures".into()),
            text: None,
            confidence: 0.9,
            reason: "test".into(),
        };
        let corrected = super::correct_target(capability);
        assert_eq!(corrected.kind, CapabilityKind::OpenFolder);
    }

    use super::*;

    fn capability(kind: CapabilityKind, target: Option<&str>, text: Option<&str>) -> Capability {
        Capability {
            kind,
            target: target.map(|t| t.to_string()),
            text: text.map(|t| t.to_string()),
            confidence: 0.9,
            reason: String::new(),
        }
    }

    #[test]
    fn an_allowlisted_application_becomes_a_launch() {
        let resolved = resolve(&capability(
            CapabilityKind::LaunchApp,
            Some("notepad"),
            None,
        ));
        match resolved {
            Resolved::Steps(steps) => {
                assert_eq!(steps.len(), 1);
                assert_eq!(
                    steps[0],
                    CapabilityStep::Desktop(DesktopActionStep::Launch {
                        app: "notepad".to_string()
                    })
                );
            }
            other => panic!("expected steps, got {other:?}"),
        }
    }

    #[test]
    fn an_application_off_the_allowlist_is_refused_with_a_reason() {
        let resolved = resolve(&capability(CapabilityKind::LaunchApp, Some("curl"), None));
        match resolved {
            Resolved::Refusal(reason) => {
                assert!(reason.contains("allowlist"), "the reason was: {reason}");
                assert!(
                    reason.contains("Notepad"),
                    "it should say what is allowed: {reason}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_web_search_is_answered_from_the_results() {
        let resolved = resolve(&capability(
            CapabilityKind::SearchWeb,
            None,
            Some("rust programming"),
        ));
        match resolved {
            Resolved::Search { query } => assert_eq!(query, "rust programming"),
            other => panic!("expected a search, got {other:?}"),
        }
    }

    #[test]
    fn a_search_in_the_browser_becomes_a_url_and_opens_the_browser() {
        let resolved = resolve(&capability(
            CapabilityKind::SearchInBrowser,
            None,
            Some("rust programming"),
        ));
        match resolved {
            Resolved::Steps(steps) => {
                assert_eq!(steps.len(), 2);
                assert_eq!(
                    steps[0],
                    CapabilityStep::Desktop(DesktopActionStep::Launch {
                        app: "browser".to_string()
                    })
                );
                match &steps[1] {
                    CapabilityStep::BrowserNavigate { url } => {
                        assert!(url.starts_with(SEARCH_ENDPOINT), "the url was: {url}");
                        assert!(url.contains("rust+programming"), "the url was: {url}");
                    }
                    other => panic!("expected a navigation, got {other:?}"),
                }
            }
            other => panic!("expected steps, got {other:?}"),
        }
    }

    #[test]
    fn a_search_phrase_cannot_break_out_of_the_query_string() {
        let resolved = resolve(&capability(
            CapabilityKind::SearchInBrowser,
            None,
            Some("cats & dogs? \"quoted\""),
        ));
        match resolved {
            Resolved::Steps(steps) => match &steps[1] {
                CapabilityStep::BrowserNavigate { url } => {
                    // The query is everything after the endpoint. The
                    // endpoint itself holds one question mark, which is the
                    // separator between the path and the query.
                    let query = url.strip_prefix(SEARCH_ENDPOINT).unwrap_or(url);
                    assert!(!query.contains('&'), "the ampersand must be encoded: {url}");
                    assert!(
                        !query.contains('?'),
                        "the question mark must be encoded: {url}"
                    );
                    assert!(query.contains("%26"), "the url was: {url}");
                }
                other => panic!("expected a navigation, got {other:?}"),
            },
            other => panic!("expected steps, got {other:?}"),
        }
    }

    #[test]
    fn an_address_without_a_scheme_gets_one() {
        let resolved = resolve(&capability(
            CapabilityKind::BrowseUrl,
            Some("example.com"),
            None,
        ));
        match resolved {
            Resolved::Steps(steps) => match &steps[0] {
                CapabilityStep::BrowserNavigate { url } => {
                    assert_eq!(url, "https://example.com");
                }
                other => panic!("expected a navigation, got {other:?}"),
            },
            other => panic!("expected steps, got {other:?}"),
        }
    }

    #[test]
    fn a_calculation_is_answered_and_touches_nothing() {
        let resolved = resolve(&capability(
            CapabilityKind::Calculate,
            None,
            Some("10 + 5 * 2"),
        ));
        match resolved {
            Resolved::Answer(answer) => assert!(answer.contains("20"), "the answer was: {answer}"),
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    #[test]
    fn a_folder_is_resolved_from_the_known_list_not_from_the_words() {
        let resolved = resolve(&capability(
            CapabilityKind::OpenFolder,
            Some("downloads"),
            None,
        ));
        match resolved {
            Resolved::Steps(steps) => match &steps[0] {
                CapabilityStep::Desktop(DesktopActionStep::OpenFolder { path }) => {
                    assert!(
                        path.to_lowercase().contains("download"),
                        "the path should be the real Downloads folder: {path}"
                    );
                }
                other => panic!("expected a folder step, got {other:?}"),
            },
            other => panic!("expected steps, got {other:?}"),
        }
    }

    #[test]
    fn an_arbitrary_path_is_not_a_folder() {
        let resolved = resolve(&capability(
            CapabilityKind::OpenFolder,
            Some("/etc/shadow"),
            None,
        ));
        match resolved {
            Resolved::Refusal(reason) => {
                assert!(
                    reason.contains("Documents"),
                    "it should list them: {reason}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_capability_without_its_target_is_refused() {
        for kind in [
            CapabilityKind::LaunchApp,
            CapabilityKind::OpenFolder,
            CapabilityKind::BrowseUrl,
            CapabilityKind::TypeText,
            CapabilityKind::CloseWindow,
            CapabilityKind::FocusWindow,
        ] {
            let resolved = resolve(&capability(kind, None, None));
            assert!(
                matches!(resolved, Resolved::Refusal(_)),
                "{kind:?} without a target must be refused"
            );
        }
    }
}
