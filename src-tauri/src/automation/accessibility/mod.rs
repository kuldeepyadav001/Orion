//! Seeing and acting on the desktop.
//!
//! # WHAT THIS IS
//!
//! One interface, with one real implementation per platform. Before this
//! module there was no interface at all: the driver had a Windows branch
//! that invented window rectangles (`100 + i * 30`) and a "fallback"
//! branch that returned the same hardcoded three-window desktop on every
//! Linux and macOS machine. Two different desktops produced byte-identical
//! snapshots, and an unknown element reference was clicked at `[200, 200]`.
//!
//! A platform implements [`Accessibility`] and tells the truth. If a
//! platform cannot see, it says so — there is no fallback tree.
//!
//! # REFERENCES ARE RESOLVED, NOT GUESSED
//!
//! An element reference (`@d1`) is not an index and not a coordinate. It
//! carries the platform's own stable handle for the element — on Linux
//! the AT-SPI object reference, on Windows the UI Automation runtime id —
//! together with the role and name the element had when the reference
//! was handed out. At the moment of the action the element is looked up
//! again and it has to still be the thing the reference named.
//!
//! This is not a nicety. Measured against the real accessibility bus:
//!
//! * an out-of-range child index returns a proxy that resolves to
//!   *something*, so an index alone would have quietly become a click on
//!   the wrong control;
//! * and an object reference to a path that does not exist *also*
//!   builds successfully — the D-Bus proxy is lazy — so the reference
//!   has to be validated by actually calling it, not by constructing it.
//!
//! Both facts are why resolution here ends in a *use* of the element:
//! its role and name are read back and compared with the signature. A
//! reference that no longer matches is an error, and there is no
//! coordinate fallback anywhere in this module.
//!
//! # WHY THE TREE IS WALKED ITERATIVELY
//!
//! An accessibility tree can be deep. A recursive walk over it needs
//! boxing to compile inside an async function; a work queue needs
//! neither, and it cannot overflow the stack on a pathological tree.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use crate::error::Result;

use super::ax::OsElement;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows;

/// A boxed future, so the trait stays usable as a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What can be done to an element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementAction {
    /// Press it — a button, a link, a menu item.
    Click,
    /// Move the keyboard focus to it.
    Focus,
    /// Put text into it.
    SetText(String),
    /// Read what is in it.
    ReadText,
}

/// A reference to an element.
///
/// The identity is the platform's own handle for the element: the AT-SPI
/// object reference on Linux, the UI Automation runtime id on Windows.
/// It is opaque here — each backend encodes and decodes its own — because
/// a neutral type that carried both would be a neutral type carrying
/// two platforms' worth of detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementRef {
    /// The platform's stable handle for the element.
    pub identity: String,
    /// The role it had when the reference was handed out.
    pub role: String,
    /// The name it had when the reference was handed out.
    pub name: String,
}

/// What a platform saw.
///
/// The tree is platform-neutral: it is Orion's own [`OsElement`] shape,
/// so the formatting, the interactive-reference list and the prompt text
/// are written once and are the same on every platform.
#[derive(Debug, Clone)]
pub struct Tree {
    /// The whole tree, rooted at the desktop.
    pub root: OsElement,
    /// The reference for every element that can be acted on, keyed by
    /// the id it was given in the tree.
    pub refs: HashMap<String, ElementRef>,
    /// The title of the window that has the keyboard focus.
    pub active_window: Option<String>,
    /// The process name of the focused window.
    pub active_process: Option<String>,
}

/// One interface for seeing and acting on the desktop.
///
/// Every method can only report what is true. There is no fallback and
/// no default: a platform that cannot answer returns an error, and the
/// error says why.
pub trait Accessibility: Send + Sync {
    /// Look at the desktop and describe what is there.
    fn snapshot(&self) -> BoxFuture<'_, Result<Tree>>;

    /// Act on an element, by reference.
    ///
    /// The reference is resolved against the tree as it is now. If the
    /// element is gone, or is no longer the thing the reference named,
    /// this is an error — never a click somewhere else.
    fn act<'a>(
        &'a self,
        reference: &'a ElementRef,
        action: ElementAction,
    ) -> BoxFuture<'a, Result<String>>;

    /// Whether this platform can see at all.
    fn is_available(&self) -> bool {
        true
    }
}

/// The backend for the platform Orion is running on.
///
/// macOS is deferred, but it is not locked out: the interface has room
/// for an `AXUIElement` implementation, and until one exists the honest
/// answer is an error rather than an invented tree.
pub fn backend() -> Box<dyn Accessibility> {
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxAccessibility::new())
    }

    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsAccessibility::new())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Box::new(UnsupportedAccessibility)
    }
}

/// A platform Orion cannot see yet.
#[allow(dead_code)]
struct UnsupportedAccessibility;

impl Accessibility for UnsupportedAccessibility {
    fn snapshot(&self) -> BoxFuture<'_, Result<Tree>> {
        Box::pin(async {
            Err(crate::error::OrionError::Config(
                "Orion cannot see this operating system's desktop yet.".to_string(),
            ))
        })
    }

    fn act<'a>(
        &'a self,
        _reference: &'a ElementRef,
        _action: ElementAction,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async {
            Err(crate::error::OrionError::Config(
                "Orion cannot act on this operating system's desktop yet.".to_string(),
            ))
        })
    }

    fn is_available(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference carries what it pointed at, so a moved tree can be
    /// detected rather than silently acted on.
    #[test]
    fn a_reference_carries_a_signature() {
        let reference = ElementRef {
            identity: ":1.1|/org/gnome/Zenity/a11y/abc".into(),
            role: "button".into(),
            name: "Save".into(),
        };
        assert_eq!(reference.role, "button");
        assert_eq!(reference.name, "Save");
        assert!(reference.identity.contains("Zenity"));
    }

    /// Two references to different elements are not equal, even if one
    /// identity is a prefix of the other.
    #[test]
    fn references_are_compared_by_identity_and_signature() {
        let base = ElementRef {
            identity: ":1.1|/a".into(),
            role: "button".into(),
            name: "Save".into(),
        };
        let mut other = base.clone();
        other.identity.push_str("|/b");
        assert_ne!(base, other);

        let mut renamed = base.clone();
        renamed.name = "Cancel".into();
        assert_ne!(base, renamed);
    }
}
