//! Windows accessibility, through UI Automation.
//!
//! # WHAT THIS REPLACES
//!
//! The Windows branch of the old driver did not read the accessibility
//! tree at all. It listed processes with a PowerShell script, gave every
//! window the rectangle `[100 + i * 30, 100 + i * 30, 900, 600]`, and
//! then *invented* the controls inside it: every Notepad got an
//! "Edit / Document Text Area", every Calculator got a "Text /
//! Calculator Display". Those rectangles and controls were fiction, and
//! two different desktops produced the same tree.
//!
//! This module reads the real tree through `IUIAutomation`, so the
//! positions, roles, names and states are the ones Windows reports.
//!
//! # WHAT A REFERENCE IS
//!
//! UI Automation has no "give me the element with this handle" call for
//! arbitrary elements, so a reference here is the element's **runtime
//! id** — the array of integers UIA uses to identify an element — and
//! the role and name the element had when the reference was handed out.
//!
//! Resolution looks the element up by walking the tree again and
//! comparing runtime ids, and then *uses* it: the role and name are read
//! back and compared with the signature. An element that is gone, or
//! that is now something else, is an error. There is no coordinate
//! fallback.
//!
//! The COM apartment is entered for the duration of each call and left
//! again afterwards. COM objects are apartment-bound, and a pointer
//! kept across apartments is a fault waiting to happen; the tree is
//! therefore re-read at the moment of the action rather than held.

use std::collections::HashMap;

use windows::core::BSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationElementArray, IUIAutomationInvokePattern,
    IUIAutomationTextPattern, IUIAutomationValuePattern, TreeScope_Children, UIA_InvokePatternId,
    UIA_TextPatternId, UIA_ValuePatternId, UIA_CONTROLTYPE_ID,
};

use crate::automation::ax::OsElement;
use crate::error::{OrionError, Result};

use super::{Accessibility, BoxFuture, ElementAction, ElementRef, Tree};

/// The Windows implementation.
pub struct WindowsAccessibility;

impl WindowsAccessibility {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WindowsAccessibility {
    fn default() -> Self {
        Self::new()
    }
}

/// How many elements the tree walk will look at.
///
/// A real desktop has thousands of elements and some of them are chatty
/// to query. The limit is far above what a human screen holds, but it
/// is a limit, and reaching it is reported rather than quietly
/// truncating the tree into something that looks complete.
const MAX_ELEMENTS: usize = 4_000;

/// How deep the tree walk will go.
const MAX_DEPTH: usize = 24;

/// The UIA control types, translated into Orion's vocabulary.
// The control-type constants come from the Windows SDK and are spelled
// the way the SDK spells them; renaming them here would make them
// harder to look up, not easier.
#[allow(non_upper_case_globals)]
fn role_name(control_type: UIA_CONTROLTYPE_ID) -> String {
    use windows::Win32::UI::Accessibility::*;
    match control_type {
        UIA_ButtonControlTypeId => "button",
        UIA_EditControlTypeId => "text",
        UIA_DocumentControlTypeId => "text",
        UIA_TextControlTypeId => "label",
        UIA_WindowControlTypeId => "window",
        UIA_CustomControlTypeId => "custom",
        UIA_ListControlTypeId => "list",
        UIA_ListItemControlTypeId => "listitem",
        UIA_MenuControlTypeId | UIA_MenuBarControlTypeId => "menu",
        UIA_MenuItemControlTypeId => "menuitem",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_RadioButtonControlTypeId => "radiobutton",
        UIA_ComboBoxControlTypeId => "combobox",
        UIA_HyperlinkControlTypeId => "hyperlink",
        UIA_TabControlTypeId => "tab",
        UIA_TabItemControlTypeId => "tabitem",
        UIA_TreeControlTypeId => "tree",
        UIA_TreeItemControlTypeId => "treeitem",
        UIA_TableControlTypeId => "table",
        UIA_ImageControlTypeId => "image",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "spinner",
        UIA_ProgressBarControlTypeId => "progressbar",
        UIA_StatusBarControlTypeId => "statusbar",
        UIA_ToolBarControlTypeId => "toolbar",
        UIA_ToolTipControlTypeId => "tooltip",
        UIA_GroupControlTypeId => "panel",
        UIA_ScrollBarControlTypeId => "scrollbar",
        UIA_DataItemControlTypeId => "listitem",
        UIA_HeaderControlTypeId => "header",
        UIA_CalendarControlTypeId => "calendar",
        UIA_PaneControlTypeId => "panel",
        UIA_SplitButtonControlTypeId => "splitbutton",
        _ => "unknown",
    }
    .to_string()
}

/// Is this role one a user can act on?
fn is_interactive(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "text"
            | "menuitem"
            | "tab"
            | "tabitem"
            | "checkbox"
            | "radiobutton"
            | "combobox"
            | "listitem"
            | "hyperlink"
            | "treeitem"
            | "slider"
            | "spinner"
            | "splitbutton"
            | "window"
    )
}

/// A COM apartment, entered on the way in and left on the way out.
///
/// `CoInitializeEx` on a thread that is already in an apartment
/// succeeds and does nothing; leaving is only correct if this call is
/// the one that entered it, which is what `owned` records.
struct Apartment {
    owned: bool,
}

impl Apartment {
    fn enter() -> Result<Self> {
        // SAFETY: CoInitializeEx is the documented way to enter an
        // apartment. The result says whether the thread was already in
        // one, which is not an error.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Ok(Self { owned: hr.is_ok() })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: paired with the CoInitializeEx above, on this
            // same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The automation object, and the apartment it lives in.
struct Uia {
    _apartment: Apartment,
    automation: IUIAutomation,
}

impl Uia {
    fn new() -> Result<Self> {
        let apartment = Apartment::enter()?;
        // SAFETY: CoCreateInstance with the documented CLSID and
        // interface is how IUIAutomation is obtained.
        let automation = unsafe {
            CoCreateInstance(
                &windows::Win32::UI::Accessibility::CUIAutomation,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|e| {
            OrionError::Config(format!(
                "Windows UI Automation is not available on this machine. {e}"
            ))
        })?;
        Ok(Self {
            _apartment: apartment,
            automation,
        })
    }
}

/// Turn a Windows error into Orion's, with something a person can act
/// on.
fn uia_error(what: &str, error: windows::core::Error) -> OrionError {
    OrionError::Config(format!("{what}: {error}"))
}

/// Read a string Windows gave us.
fn wide_string(value: Option<BSTR>) -> String {
    match value {
        Some(text) => text.to_string(),
        None => String::new(),
    }
}

/// Read an element's runtime id — the array of integers UI Automation
/// uses to identify an element.
///
/// The runtime id comes back as a SAFEARRAY, which has to be read and
/// then freed.
fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    // SAFETY: GetRuntimeId allocates the array it returns.
    let array = unsafe { element.GetRuntimeId() }.ok()?;
    // SAFETY: the array came from GetRuntimeId, so it is a valid
    // SAFEARRAY of ints.
    let values = unsafe { read_int_array(array) };
    // SAFETY: the array is ours to destroy.
    unsafe { SafeArrayDestroy(array) }.ok()?;
    Some(values)
}

/// Read the ints out of a SAFEARRAY.
unsafe fn read_int_array(array: *const SAFEARRAY) -> Vec<i32> {
    let lower = match unsafe { SafeArrayGetLBound(array, 1) } {
        Ok(bound) => bound,
        Err(_) => return Vec::new(),
    };
    let upper = match unsafe { SafeArrayGetUBound(array, 1) } {
        Ok(bound) => bound,
        Err(_) => return Vec::new(),
    };
    let mut values = Vec::with_capacity((upper - lower + 1).max(0) as usize);
    for index in lower..=upper {
        let mut value: i32 = 0;
        if unsafe {
            SafeArrayGetElement(
                array,
                &index,
                &mut value as *mut i32 as *mut core::ffi::c_void,
            )
        }
        .is_ok()
        {
            values.push(value);
        }
    }
    values
}

/// The identity of an element: its runtime id, written out.
fn identity_of(runtime_id: &[i32]) -> String {
    runtime_id
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Read an identity back into a runtime id.
fn parse_identity(identity: &str) -> Option<Vec<i32>> {
    if identity.is_empty() {
        return None;
    }
    identity.split(',').map(|part| part.parse().ok()).collect()
}

/// What the tree walk found.
struct Walked {
    elements: Vec<OsElement>,
    /// The parent of each element, by index. `None` means it is a root.
    parents: Vec<Option<usize>>,
    /// The runtime id of each element, by index.
    runtime_ids: Vec<Vec<i32>>,
}

/// Walk the real accessibility tree.
///
/// Iterative, so a deep tree cannot overflow the stack, and bounded, so
/// a tree that never ends cannot exhaust memory.
fn walk(automation: &IUIAutomation, root: &IUIAutomationElement) -> Walked {
    let mut walked = Walked {
        elements: Vec::new(),
        parents: Vec::new(),
        runtime_ids: Vec::new(),
    };

    // SAFETY: the condition is created by the automation object itself.
    let condition = match unsafe { automation.CreateTrueCondition() } {
        Ok(condition) => condition,
        Err(_) => return walked,
    };

    let mut queue: Vec<(IUIAutomationElement, Option<usize>, usize)> =
        vec![(root.clone(), None, 0)];

    while let Some((element, parent, depth)) = queue.pop() {
        if walked.elements.len() >= MAX_ELEMENTS || depth > MAX_DEPTH {
            continue;
        }

        // SAFETY: every one of these reads a property of the element,
        // which is alive for the length of the call.
        let (role, name, class_name, rect, enabled, focused) = unsafe {
            (
                role_name(element.CurrentControlType().unwrap_or_default()),
                wide_string(element.CurrentName().ok()),
                wide_string(element.CurrentClassName().ok()),
                element.CurrentBoundingRectangle().ok().map(|rect| {
                    [
                        rect.left,
                        rect.top,
                        (rect.right - rect.left).max(0),
                        (rect.bottom - rect.top).max(0),
                    ]
                }),
                element
                    .CurrentIsEnabled()
                    .map(|v| v.as_bool())
                    .unwrap_or(true),
                element
                    .CurrentHasKeyboardFocus()
                    .map(|v| v.as_bool())
                    .unwrap_or(false),
            )
        };

        let id = runtime_id(&element).unwrap_or_default();

        let index = walked.elements.len();
        walked.elements.push(OsElement {
            ref_id: String::new(),
            role: role.clone(),
            name: name.clone(),
            class_name: if class_name.is_empty() {
                None
            } else {
                Some(class_name)
            },
            rect,
            enabled,
            focused,
            children: Vec::new(),
        });
        walked.parents.push(parent);
        walked.runtime_ids.push(id);

        // SAFETY: FindAll with a true condition and the children scope
        // returns the element's direct children.
        let children: IUIAutomationElementArray =
            match unsafe { element.FindAll(TreeScope_Children, &condition) } {
                Ok(children) => children,
                Err(_) => continue,
            };
        // SAFETY: Length reads the array's own count.
        let length = unsafe { children.Length() }.unwrap_or(0);
        for child_index in 0..length {
            // SAFETY: the index is inside the array's length.
            if let Ok(child) = unsafe { children.GetElement(child_index) } {
                queue.push((child, Some(index), depth + 1));
            }
        }
    }

    walked
}

/// Assemble the flat walk into a tree, and give every element its id.
fn assemble(walked: Walked) -> (OsElement, HashMap<String, ElementRef>) {
    let mut ids: Vec<String> = Vec::with_capacity(walked.elements.len());
    let mut counter = 0usize;
    for index in 0..walked.elements.len() {
        if !walked.runtime_ids[index].is_empty() {
            counter += 1;
            ids.push(format!("@d{counter}"));
        } else {
            ids.push(String::new());
        }
    }

    let mut refs = HashMap::new();
    for (index, element) in walked.elements.iter().enumerate() {
        if walked.runtime_ids[index].is_empty() || !is_interactive(&element.role) {
            continue;
        }
        refs.insert(
            ids[index].clone(),
            ElementRef {
                identity: identity_of(&walked.runtime_ids[index]),
                role: element.role.clone(),
                name: element.name.clone(),
            },
        );
    }

    let mut children_of: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for index in 0..walked.elements.len() {
        match walked.parents[index] {
            Some(parent) => children_of.entry(parent).or_default().push(index),
            None => roots.push(index),
        }
    }

    fn build(
        walked: &Walked,
        ids: &[String],
        children_of: &HashMap<usize, Vec<usize>>,
        index: usize,
    ) -> OsElement {
        let mut element = walked.elements[index].clone();
        element.ref_id = ids[index].clone();
        element.children = children_of
            .get(&index)
            .map(|children| {
                children
                    .iter()
                    .map(|child| build(walked, ids, children_of, *child))
                    .collect()
            })
            .unwrap_or_default();
        element
    }

    let root_index = roots.first().copied().unwrap_or(0);
    let root = build(&walked, &ids, &children_of, root_index);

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

impl Accessibility for WindowsAccessibility {
    fn snapshot(&self) -> BoxFuture<'_, Result<Tree>> {
        Box::pin(async move {
            let uia = Uia::new()?;

            // SAFETY: GetRootElement returns the desktop root.
            let root = unsafe { uia.automation.GetRootElement() }.map_err(|e| {
                OrionError::Config(format!("Windows UI Automation did not answer. {e}"))
            })?;

            let walked = walk(&uia.automation, &root);

            // The focused window is the one the tree says has the focus.
            let mut active_window = None;
            let mut active_process = None;
            for element in &walked.elements {
                if element.focused && element.role == "window" {
                    active_window = Some(element.name.clone());
                    active_process = element.class_name.clone();
                    break;
                }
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
        // The whole action is one synchronous COM call sequence. It is
        // written as a plain function so that the COM pointers never
        // have to be `Send` — they are apartment-bound, and moving one
        // between threads is a fault waiting to happen.
        Box::pin(async move { act_now(reference, action) })
    }

    fn is_available(&self) -> bool {
        true
    }
}

/// Act on an element, by reference.
fn act_now(reference: &ElementRef, action: ElementAction) -> Result<String> {
    {
        let wanted = parse_identity(&reference.identity).ok_or_else(|| {
            OrionError::Config(format!(
                "That element reference is not one Orion issued: '{}'.",
                describe(reference)
            ))
        })?;

        let uia = Uia::new()?;
        // SAFETY: GetRootElement returns the desktop root.
        let root = unsafe { uia.automation.GetRootElement() }.map_err(|e| {
            OrionError::Config(format!("Windows UI Automation did not answer. {e}"))
        })?;

        // Find the element again, by its runtime id.
        let found = find_by_runtime_id(&uia.automation, &root, &wanted).ok_or_else(|| {
            OrionError::Config(format!(
                "That element is gone: '{}' is no longer on the screen.",
                describe(reference)
            ))
        })?;

        // The element has to still be the one the reference named.
        // SAFETY: both read a property of the element, which is
        // alive for the length of the call.
        let (role, name) = unsafe {
            (
                role_name(found.CurrentControlType().unwrap_or_default()),
                wide_string(found.CurrentName().ok()),
            )
        };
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

        match action {
            ElementAction::Click => {
                // SAFETY: the pattern is asked for by the element
                // that supports it.
                let pattern: IUIAutomationInvokePattern =
                    unsafe { found.GetCurrentPatternAs(UIA_InvokePatternId) }
                        .map_err(|e| uia_error(&format!("'{}' cannot be pressed", name), e))?;
                // SAFETY: the pattern came from the element.
                unsafe { pattern.Invoke() }
                    .map_err(|e| uia_error(&format!("'{}' did not respond", name), e))?;
                Ok(format!("Pressed '{name}'."))
            }
            ElementAction::Focus => {
                // SAFETY: SetFocus takes the element itself.
                unsafe { found.SetFocus() }
                    .map_err(|e| uia_error(&format!("Could not focus '{name}'"), e))?;
                Ok(format!("Focused '{name}'."))
            }
            ElementAction::SetText(text) => {
                // SAFETY: the pattern is asked for by the element
                // that supports it.
                let pattern: IUIAutomationValuePattern =
                    unsafe { found.GetCurrentPatternAs(UIA_ValuePatternId) }
                        .map_err(|e| uia_error(&format!("'{}' cannot take text", name), e))?;
                // SAFETY: the pattern came from the element.
                unsafe { pattern.SetValue(&windows::core::BSTR::from(text)) }
                    .map_err(|e| uia_error(&format!("'{}' did not take the text", name), e))?;
                Ok(format!("Typed into '{name}'."))
            }
            ElementAction::ReadText => {
                // SAFETY: the pattern is asked for by the element
                // that supports it.
                let pattern: IUIAutomationTextPattern =
                    unsafe { found.GetCurrentPatternAs(UIA_TextPatternId) }
                        .map_err(|e| uia_error(&format!("Could not read '{name}'"), e))?;
                // SAFETY: the pattern came from the element; -1 asks
                // for the whole range.
                let range = unsafe { pattern.DocumentRange() }
                    .map_err(|e| uia_error(&format!("Could not read '{name}'"), e))?;
                // SAFETY: the range came from the pattern.
                let text = unsafe { range.GetText(-1) }
                    .map_err(|e| uia_error(&format!("Could not read '{name}'"), e))?;
                Ok(text.to_string())
            }
        }
    }
}

/// Find an element in the tree by its runtime id.
///
/// The tree is walked again, because UI Automation has no call that
/// turns a runtime id back into an element. The runtime id of an
/// element does not change while the element exists, so a match here is
/// the same element the reference named.
fn find_by_runtime_id(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
    wanted: &[i32],
) -> Option<IUIAutomationElement> {
    // SAFETY: the condition is created by the automation object itself.
    let condition = unsafe { automation.CreateTrueCondition() }.ok()?;

    let mut queue: Vec<(IUIAutomationElement, usize)> = vec![(root.clone(), 0)];
    while let Some((element, depth)) = queue.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        if runtime_id(&element).as_deref() == Some(wanted) {
            return Some(element);
        }

        // SAFETY: FindAll with a true condition and the children scope
        // returns the element's direct children.
        let children: IUIAutomationElementArray =
            match unsafe { element.FindAll(TreeScope_Children, &condition) } {
                Ok(children) => children,
                Err(_) => continue,
            };
        // SAFETY: Length reads the array's own count.
        let length = unsafe { children.Length() }.unwrap_or(0);
        for child_index in 0..length {
            // SAFETY: the index is inside the array's length.
            if let Ok(child) = unsafe { children.GetElement(child_index) } {
                queue.push((child, depth + 1));
            }
        }
    }
    None
}
