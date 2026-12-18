//! Linux accessibility, through AT-SPI2.
//!
//! # WHY THIS IS PURE RUST
//!
//! AT-SPI2 is a D-Bus protocol. The `atspi` crate speaks it directly,
//! over `zbus`, with no GObject and no `libatspi`. That matters for
//! three reasons:
//!
//! * the binary does not grow a new native dependency,
//! * it does not need a C toolchain or a sysroot to build,
//! * and it does not need the AT-SPI library version on the machine to
//!   match the one it was built against — which is the usual way a
//!   D-Bus client breaks on a user's Linux.
//!
//! # WHAT IT NEEDS
//!
//! A session bus, an accessibility bus, and at least one application
//! that publishes an accessibility tree. If any of those is missing,
//! this says so. It does not fall back to a made-up tree.
//!
//! # WHAT A REFERENCE IS
//!
//! An AT-SPI object reference — the application's bus name and the
//! object's path — is the element's real identity. It is what this
//! module stores and looks up.
//!
//! It is not enough on its own, and the reason is worth writing down:
//! building a D-Bus proxy is *lazy*, so a reference to a path that does
//! not exist builds without complaint. The proxy has to be *used* before
//! it means anything. So resolution here reads the element's role and
//! name back and compares them with the signature the reference carries.
//! A reference to an element that is gone, or that is now something
//! else, is an error.

use std::collections::HashMap;

use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::proxy_ext::ProxyExt;
use atspi::{AccessibilityConnection, CoordType, ObjectRefOwned, Role, State};

use crate::automation::ax::OsElement;
use crate::error::{OrionError, Result};

use super::{Accessibility, BoxFuture, ElementAction, ElementRef, Tree};

/// The separator between the bus name and the object path in an
/// identity.
///
/// Neither a bus name nor an object path can contain a control
/// character, so this cannot occur inside either half.
const SEPARATOR: char = '\u{1}';

/// The Linux implementation.
pub struct LinuxAccessibility;

impl LinuxAccessibility {
    pub fn new() -> Self {
        Self
    }
}

impl Default for LinuxAccessibility {
    fn default() -> Self {
        Self::new()
    }
}

/// The role names Orion uses, translated from AT-SPI's own vocabulary.
///
/// Orion's vocabulary is the one the models have been trained on
/// ("button", "text", "window"), and AT-SPI's is longer and more
/// precise. The mapping is one way: a role Orion has no name for keeps
/// AT-SPI's name, which is still more use than a guess.
fn role_name(role: Role) -> String {
    let name = format!("{role:?}").to_lowercase();
    match name.as_str() {
        "button" | "pushbutton" => "button".to_string(),
        "text" | "entry" | "passwordtext" | "editable" => "text".to_string(),
        "label" => "label".to_string(),
        "frame" | "window" | "dialog" | "alert" => "window".to_string(),
        "application" => "application".to_string(),
        "panel" | "filler" | "section" | "scroller" => "panel".to_string(),
        "list" | "listbox" => "list".to_string(),
        "listitem" => "listitem".to_string(),
        "menu" | "menubar" => "menu".to_string(),
        "menuitem" => "menuitem".to_string(),
        "checkbox" => "checkbox".to_string(),
        "radiobutton" => "radiobutton".to_string(),
        "combobox" => "combobox".to_string(),
        "hyperlink" | "link" => "hyperlink".to_string(),
        "tab" => "tab".to_string(),
        "table" => "table".to_string(),
        "icon" | "image" => "image".to_string(),
        "progressbar" => "progressbar".to_string(),
        "slider" => "slider".to_string(),
        "togglebutton" => "togglebutton".to_string(),
        "desktopframe" => "desktop".to_string(),
        _ => name,
    }
}

/// Is this role one a user can act on?
fn is_interactive(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "text"
            | "menuitem"
            | "tab"
            | "checkbox"
            | "radiobutton"
            | "combobox"
            | "listitem"
            | "hyperlink"
            | "togglebutton"
            | "slider"
            | "window"
    )
}

/// The identity of an element: its bus name and its object path.
fn identity_of(object: &ObjectRefOwned) -> Option<String> {
    let bus = object.name_as_str()?;
    let path = object.path_as_str();
    Some(format!("{bus}{SEPARATOR}{path}"))
}

/// Split an identity back into its two halves.
fn split_identity(identity: &str) -> Option<(String, String)> {
    let (bus, path) = identity.split_once(SEPARATOR)?;
    Some((bus.to_string(), path.to_string()))
}

/// Build a proxy for an object reference.
async fn proxy_for<'a>(
    conn: &'a atspi::zbus::Connection,
    bus: &str,
    path: &str,
) -> Option<AccessibleProxy<'a>> {
    AccessibleProxy::builder(conn)
        .destination(bus.to_string())
        .ok()?
        .path(path.to_string())
        .ok()?
        .build()
        .await
        .ok()
}

/// Build a proxy for a child object.
async fn child_proxy<'a>(
    conn: &'a atspi::zbus::Connection,
    object: &ObjectRefOwned,
) -> Option<AccessibleProxy<'a>> {
    let bus = object.name_as_str()?;
    let path = object.path_as_str();
    proxy_for(conn, bus, path).await
}

/// What the tree walk found.
struct Walked {
    elements: Vec<OsElement>,
    /// The parent of each element, by index. `None` means it is a root.
    parents: Vec<Option<usize>>,
    /// The identity of each element, by index.
    identities: Vec<Option<String>>,
    /// The name of the application each element belongs to, by index.
    apps: Vec<String>,
}

/// Walk the tree, building Orion's element tree and the reference map.
///
/// Iterative on purpose: see the note in the module above.
async fn walk(connection: &AccessibilityConnection, root: &AccessibleProxy<'_>) -> Walked {
    let conn = connection.connection();

    let mut walked = Walked {
        elements: Vec::new(),
        parents: Vec::new(),
        identities: Vec::new(),
        apps: Vec::new(),
    };

    let mut queue: Vec<(
        AccessibleProxy<'_>,
        Option<ObjectRefOwned>,
        Option<usize>,
        String,
    )> = vec![(root.clone(), None, None, String::new())];

    while let Some((proxy, object, parent, app)) = queue.pop() {
        let role = proxy
            .get_role()
            .await
            .map(role_name)
            .unwrap_or_else(|_| "unknown".to_string());
        let name = proxy.name().await.unwrap_or_default();

        let proxies = proxy.proxies().await.ok();
        let rect = match &proxies {
            Some(proxies) => match proxies.component().await {
                Ok(component) => component
                    .get_extents(CoordType::Screen)
                    .await
                    .ok()
                    .map(|(x, y, w, h)| [x, y, w, h]),
                Err(_) => None,
            },
            None => None,
        };

        // AT-SPI says two different things here, and they mean two
        // different things.
        //
        // `Sensitive` is what says an element can be interacted with. A
        // desktop frame or an application has no `Sensitive` state at
        // all, because it is not something you interact with — reading
        // that as "disabled" would put `[disabled]` on the desktop and
        // on every application in the tree, which is nonsense.
        //
        // `Focused` is the keyboard focus, which belongs to the entry
        // the caret is in. The *window* that has the focus is marked
        // `Active` instead, and that is what identifies the window the
        // user is looking at.
        let states = proxy.get_state().await.unwrap_or_default();
        let interactive = is_interactive(&role);
        let enabled =
            !interactive || states.contains(State::Sensitive) || states.contains(State::Enabled);
        let focused =
            states.contains(State::Focused) || (role == "window" && states.contains(State::Active));

        // The application element is the ancestor that names the
        // program; it is what a user would call the process.
        let app = if role == "application" && !name.is_empty() {
            name.clone()
        } else {
            app
        };

        let identity = object.as_ref().and_then(identity_of);

        let index = walked.elements.len();
        walked.elements.push(OsElement {
            ref_id: String::new(),
            role: role.clone(),
            name: name.clone(),
            class_name: None,
            rect,
            enabled,
            focused,
            children: Vec::new(),
        });
        walked.parents.push(parent);
        walked.identities.push(identity);
        walked.apps.push(app.clone());

        let child_objects = match proxy.get_children().await {
            Ok(children) => children,
            Err(_) => continue,
        };
        for object in child_objects.iter() {
            if let Some(child) = child_proxy(conn, object).await {
                queue.push((child, Some(object.clone()), Some(index), app.clone()));
            }
        }
    }

    walked
}

/// A node of the tree, before the references are numbered.
struct Node {
    /// The index of the element in the flat walk.
    index: usize,
    children: Vec<Node>,
}

/// Assemble the flat walk into a tree, and number it in reading order.
///
/// The numbers are assigned after the tree is built, so that they run
/// down the page in the order a person reads it. Numbering them during
/// the walk instead — which is what the first version did — produced a
/// tree whose ids jumped about, because the walk visits siblings
/// breadth-first and the tree is read depth-first.
fn assemble(walked: Walked) -> (OsElement, HashMap<String, ElementRef>) {
    // Children are collected first and attached afterwards, so that
    // attaching one child never loses a child attached earlier.
    let mut children_of: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for (index, parent) in walked.parents.iter().enumerate() {
        match parent {
            Some(parent) => children_of.entry(*parent).or_default().push(index),
            None => roots.push(index),
        }
    }

    fn build_tree(children_of: &HashMap<usize, Vec<usize>>, index: usize) -> Node {
        Node {
            index,
            children: children_of
                .get(&index)
                .map(|children| {
                    children
                        .iter()
                        .map(|child| build_tree(children_of, *child))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    // Number every element in reading order. The desktop itself is
    // `@d0`: it is not something to act on, but it is the first thing
    // in the tree and it should not look like it was skipped.
    let mut ids: HashMap<usize, String> = HashMap::new();
    let mut counter = 0usize;
    fn number(node: &Node, ids: &mut HashMap<usize, String>, counter: &mut usize) {
        *counter += 1;
        ids.insert(node.index, format!("@d{counter}"));
        for child in &node.children {
            number(child, ids, counter);
        }
    }
    let root_node = build_tree(&children_of, roots.first().copied().unwrap_or(0));
    number(&root_node, &mut ids, &mut counter);

    fn build(walked: &Walked, ids: &HashMap<usize, String>, node: &Node) -> OsElement {
        let mut element = walked.elements[node.index].clone();
        element.ref_id = ids.get(&node.index).cloned().unwrap_or_default();
        element.children = node
            .children
            .iter()
            .map(|child| build(walked, ids, child))
            .collect();
        element
    }
    let root = build(&walked, &ids, &root_node);

    // Only elements that have an identity can be acted on, and only
    // those get a reference.
    let mut refs = HashMap::new();
    for (index, element) in walked.elements.iter().enumerate() {
        let Some(identity) = walked.identities[index].clone() else {
            continue;
        };
        if !is_interactive(&element.role) {
            continue;
        }
        let Some(ref_id) = ids.get(&index) else {
            continue;
        };
        refs.insert(
            ref_id.clone(),
            ElementRef {
                identity,
                role: element.role.clone(),
                name: element.name.clone(),
            },
        );
    }

    (root, refs)
}

/// How an element is described to a person.
fn describe(reference: &ElementRef) -> String {
    if reference.name.is_empty() {
        reference.role.clone()
    } else {
        format!("{} '{}'", reference.role, reference.name)
    }
}

impl Accessibility for LinuxAccessibility {
    fn snapshot(&self) -> BoxFuture<'_, Result<Tree>> {
        Box::pin(async move {
            let connection = AccessibilityConnection::new().await.map_err(|e| {
                OrionError::Config(format!(
                    "This Linux desktop has no accessibility bus, so Orion cannot see it. {e}"
                ))
            })?;

            let root = connection
                .root_accessible_on_registry()
                .await
                .map_err(|e| {
                    OrionError::Config(format!("The accessibility bus did not answer. {e}"))
                })?;

            let walked = walk(&connection, &root).await;

            // The focused window is the one the tree says has the focus,
            // and the application above it is the process.
            let mut active_window = None;
            let mut active_process = None;
            for (index, element) in walked.elements.iter().enumerate() {
                if element.focused && element.role == "window" {
                    active_window = Some(element.name.clone());
                    active_process = Some(walked.apps[index].clone());
                    break;
                }
            }
            if active_process.as_deref() == Some("") {
                active_process = None;
            }

            let (root, refs) = assemble(walked);

            Ok(Tree {
                root,
                refs,
                active_window,
                active_process,
            })
        })
    }

    fn act<'a>(
        &'a self,
        reference: &'a ElementRef,
        action: ElementAction,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let (bus, path) = split_identity(&reference.identity).ok_or_else(|| {
                OrionError::Config(format!(
                    "That element reference is not one Orion issued: '{}'.",
                    describe(reference)
                ))
            })?;

            let connection = AccessibilityConnection::new().await.map_err(|e| {
                OrionError::Config(format!("This Linux desktop has no accessibility bus. {e}"))
            })?;
            let conn = connection.connection();

            let proxy = proxy_for(conn, &bus, &path).await.ok_or_else(|| {
                OrionError::Config(format!(
                    "That element is gone: '{}' is no longer on the screen.",
                    describe(reference)
                ))
            })?;

            // A D-Bus proxy is lazy: building one proves nothing. Using
            // it does. So the element is read back and checked against
            // the signature the reference carries.
            let role = proxy.get_role().await.map(role_name).map_err(|_| {
                OrionError::Config(format!(
                    "That element is gone: '{}' is no longer on the screen.",
                    describe(reference)
                ))
            })?;
            let name = proxy.name().await.unwrap_or_default();
            if role != reference.role || name != reference.name {
                return Err(OrionError::Config(format!(
                    "That element is no longer the one it was: it was '{}' and it is now '{}'.",
                    describe(reference),
                    if name.is_empty() {
                        role.as_str()
                    } else {
                        name.as_str()
                    }
                )));
            }

            let proxies = proxy
                .proxies()
                .await
                .map_err(|e| OrionError::Config(format!("Could not read that element. {e}")))?;

            match action {
                ElementAction::Click => {
                    let action_proxy = proxies.action().await.map_err(|e| {
                        OrionError::Config(format!(
                            "'{}' cannot be pressed. {e}",
                            describe(reference)
                        ))
                    })?;
                    let actions = action_proxy.get_actions().await.unwrap_or_default();
                    let index = actions
                        .iter()
                        .position(|a| {
                            let name = a.name.to_ascii_lowercase();
                            name.contains("click")
                                || name.contains("press")
                                || name.contains("activate")
                        })
                        .unwrap_or(0);
                    let done = action_proxy.do_action(index as i32).await.unwrap_or(false);
                    if !done {
                        return Err(OrionError::Config(format!(
                            "'{}' did not respond to being pressed.",
                            describe(reference)
                        )));
                    }
                    Ok(format!("Pressed '{name}'."))
                }
                ElementAction::Focus => {
                    let component = proxies.component().await.map_err(|e| {
                        OrionError::Config(format!("Could not focus that element. {e}"))
                    })?;
                    component.grab_focus().await.map_err(|e| {
                        OrionError::Config(format!("Could not focus that element. {e}"))
                    })?;
                    Ok(format!("Focused '{name}'."))
                }
                ElementAction::SetText(text) => {
                    let editable = proxies.editable_text().await.map_err(|e| {
                        OrionError::Config(format!(
                            "'{}' cannot take text. {e}",
                            describe(reference)
                        ))
                    })?;
                    let done = editable.set_text_contents(&text).await.unwrap_or(false);
                    if !done {
                        return Err(OrionError::Config(format!(
                            "'{}' did not take the text.",
                            describe(reference)
                        )));
                    }
                    Ok(format!("Typed into '{name}'."))
                }
                ElementAction::ReadText => {
                    let text_proxy = proxies.text().await.map_err(|e| {
                        OrionError::Config(format!("Could not read that element. {e}"))
                    })?;
                    let count = text_proxy.character_count().await.unwrap_or(0);
                    let value = text_proxy.get_text(0, count).await.unwrap_or_default();
                    Ok(value)
                }
            }
        })
    }

    fn is_available(&self) -> bool {
        true
    }
}
