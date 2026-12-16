// The accessibility side of the backend: snapshots of the frontmost window and direct element
// actions.
// Invariants: at most two batched reads per visited element
// (AXUIElementCopyMultipleAttributeValues): a cheap first one that says what the element is and
// where, and a second one, only for elements that are on screen, with just the attributes that
// element needs; the value attribute is never requested from a secure field; the walk stops at the
// element budget or the deadline and says so (`truncated`); element ids come from `IdMap` and
// are stable while the element keeps appearing; nothing here posts input or changes an
// application, except asking Chromium and Electron applications to expose their web content,
// which is undone when the state is dropped (not when the process is killed: the switch then
// stays on in that application until it quits). A snapshot never describes this process: when
// our own window has the focus, the application behind it is read.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use opendive_core::clock;
use opendive_core::platform::ElementAction;
use opendive_core::types::{
    Element, ElementId, Flags, PermissionKind, Rect, Role, Snapshot, SnapshotOpts,
};
use opendive_core::{Error, Result};

use crate::ffi::{self, cfstr, cfstring_to_string, AXError, CFTypeRef, Cf};
use crate::idmap::IdMap;
use crate::order::{clean_text, format_number, sort_reading_order};
use crate::roles;
use crate::sys::{self, AppInfo, Engine};

/// Longest label, in characters.
const MAX_LABEL: usize = 120;
/// Longest value, in characters.
const MAX_VALUE: usize = 200;
/// Longest text gathered from an element's children for its label.
const MAX_GATHER: usize = 160;
/// Most children of one element that are walked.
const MAX_CHILDREN: usize = 2000;
/// Unanswered reads after which the walk gives up on the application.
const MAX_FAILURES: u32 = 3;
/// Pause between looks at an application that was just asked to expose its web content.
const WAKE_POLL: Duration = Duration::from_millis(15);

// Indices into the first read of every element (`Names::core_attrs`). These attributes are
// cheap in every toolkit measured; the expensive ones (children, description, title element)
// are only requested, in a second read, from elements that are on screen and need them.
const C_ROLE: usize = 0;
const C_SUBROLE: usize = 1;
const C_TITLE: usize = 2;
const C_POS: usize = 3;
const C_SIZE: usize = 4;
const C_ENABLED: usize = 5;
const C_FOCUSED: usize = 6;
const C_SELECTED: usize = 7;
const C_EXPANDED: usize = 8;
const CORE_ATTRS: [&str; 9] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXPosition",
    "AXSize",
    "AXEnabled",
    "AXFocused",
    "AXSelected",
    "AXExpanded",
];

// Indices into the per-application attribute batch (`Names::app_attrs`).
const A_FOCUSED_WINDOW: usize = 0;
const A_MAIN_WINDOW: usize = 1;
const A_TITLE: usize = 2;
const A_MENU_BAR: usize = 3;
const A_FOCUSED_UI: usize = 4;
const APP_ATTRS: [&str; 5] = [
    "AXFocusedWindow",
    "AXMainWindow",
    "AXTitle",
    "AXMenuBar",
    "AXFocusedUIElement",
];

/// Attribute and action names as CFStrings, built once.
struct Names {
    core_attrs: Cf,
    app_attrs: Cf,
    role: Cf,
    value: Cf,
    parent: Cf,
    focused: Cf,
    frontmost: Cf,
    windows: Cf,
    focused_app: Cf,
    manual: Cf,
    enhanced: Cf,
    press: Cf,
    show_menu: Cf,
    children: Cf,
    visible_children: Cf,
    visible_rows: Cf,
    header: Cf,
    description: Cf,
    title_ui: Cf,
    placeholder: Cf,
    help: Cf,
    mark: Cf,
    string_id: ffi::CFTypeID,
    number_id: ffi::CFTypeID,
    boolean_id: ffi::CFTypeID,
    array_id: ffi::CFTypeID,
    element_id: ffi::CFTypeID,
    axvalue_id: ffi::CFTypeID,
}

fn names() -> &'static Names {
    static NAMES: OnceLock<Names> = OnceLock::new();
    NAMES.get_or_init(|| {
        let list = |items: &[&str]| -> Cf {
            let strings: Vec<Cf> = items.iter().map(|s| cfstr(s)).collect();
            let ptrs: Vec<CFTypeRef> = strings.iter().map(|s| s.as_ptr()).collect();
            // An empty string stands in if creation fails; every read then reports an error.
            ffi::cfarray(&ptrs).unwrap_or_else(|| cfstr(""))
        };
        // SAFETY: type id getters take no arguments and have no side effects.
        unsafe {
            Names {
                core_attrs: list(&CORE_ATTRS),
                app_attrs: list(&APP_ATTRS),
                role: cfstr("AXRole"),
                value: cfstr("AXValue"),
                parent: cfstr("AXParent"),
                focused: cfstr("AXFocused"),
                frontmost: cfstr("AXFrontmost"),
                windows: cfstr("AXWindows"),
                focused_app: cfstr("AXFocusedApplication"),
                manual: cfstr("AXManualAccessibility"),
                enhanced: cfstr("AXEnhancedUserInterface"),
                press: cfstr("AXPress"),
                show_menu: cfstr("AXShowMenu"),
                children: cfstr("AXChildren"),
                visible_children: cfstr("AXVisibleChildren"),
                visible_rows: cfstr("AXVisibleRows"),
                header: cfstr("AXHeader"),
                description: cfstr("AXDescription"),
                title_ui: cfstr("AXTitleUIElement"),
                placeholder: cfstr("AXPlaceholderValue"),
                help: cfstr("AXHelp"),
                mark: cfstr("AXMenuItemMarkChar"),
                string_id: ffi::CFStringGetTypeID(),
                number_id: ffi::CFNumberGetTypeID(),
                boolean_id: ffi::CFBooleanGetTypeID(),
                array_id: ffi::CFArrayGetTypeID(),
                element_id: ffi::AXUIElementGetTypeID(),
                axvalue_id: ffi::AXValueGetTypeID(),
            }
        }
    })
}

/// The values of one batched attribute read.
struct Batch(Cf);

impl Batch {
    /// The value at `i`, borrowed. Null when the attribute is missing or unsupported.
    fn get(&self, i: usize) -> CFTypeRef {
        // SAFETY: self.0 is a CFArray; the index is checked against its count.
        unsafe {
            if (i as ffi::CFIndex) < ffi::CFArrayGetCount(self.0.as_ptr()) {
                ffi::CFArrayGetValueAtIndex(self.0.as_ptr(), i as ffi::CFIndex)
            } else {
                std::ptr::null()
            }
        }
    }
}

/// The value at an optional position of an optional answer; null when either is missing.
fn at(batch: &Option<Batch>, index: Option<usize>) -> CFTypeRef {
    match (batch, index) {
        (Some(b), Some(i)) => b.get(i),
        _ => std::ptr::null(),
    }
}

fn type_of(v: CFTypeRef) -> ffi::CFTypeID {
    if v.is_null() {
        0
    } else {
        // SAFETY: `v` is a live CF object borrowed from a batch or owned by the caller.
        unsafe { ffi::CFGetTypeID(v) }
    }
}

fn read_batch(el: CFTypeRef, attrs: &Cf) -> std::result::Result<Batch, AXError> {
    let mut out: ffi::CFArrayRef = std::ptr::null();
    // SAFETY: `el` is a live AXUIElement, `attrs` a CFArray of CFStrings; `out` receives a +1
    // array on success.
    let err =
        unsafe { ffi::AXUIElementCopyMultipleAttributeValues(el, attrs.as_ptr(), 0, &mut out) };
    match (err, Cf::from_owned(out)) {
        (ffi::kAXErrorSuccess, Some(arr)) => Ok(Batch(arr)),
        (ffi::kAXErrorSuccess, None) => Err(ffi::kAXErrorFailure),
        (e, _) => Err(e),
    }
}

/// The attributes of an element's second read, chosen per element. Each `add` returns the
/// position of the attribute's value in the answer.
struct Request {
    attrs: [CFTypeRef; 10],
    len: usize,
}

impl Request {
    fn new() -> Self {
        Self {
            attrs: [std::ptr::null(); 10],
            len: 0,
        }
    }

    fn add(&mut self, attr: &Cf) -> Option<usize> {
        if self.len >= self.attrs.len() {
            return None;
        }
        self.attrs[self.len] = attr.as_ptr();
        self.len += 1;
        Some(self.len - 1)
    }

    fn add_if(&mut self, wanted: bool, attr: &Cf) -> Option<usize> {
        if wanted {
            self.add(attr)
        } else {
            None
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn read(&self, el: CFTypeRef) -> std::result::Result<Batch, AXError> {
        let list = ffi::cfarray(&self.attrs[..self.len]).ok_or(ffi::kAXErrorFailure)?;
        read_batch(el, &list)
    }
}

fn read_attr(el: CFTypeRef, attr: &Cf) -> std::result::Result<Cf, AXError> {
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: `el` is a live AXUIElement and `attr` a CFString; `out` receives a +1 object.
    let err = unsafe { ffi::AXUIElementCopyAttributeValue(el, attr.as_ptr(), &mut out) };
    match (err, Cf::from_owned(out)) {
        (ffi::kAXErrorSuccess, Some(v)) => Ok(v),
        (ffi::kAXErrorSuccess, None) => Err(ffi::kAXErrorNoValue),
        (e, _) => Err(e),
    }
}

fn get_string(n: &Names, v: CFTypeRef, max_units: usize) -> (String, bool) {
    if type_of(v) == n.string_id {
        cfstring_to_string(v, max_units)
    } else {
        (String::new(), false)
    }
}

fn get_label(n: &Names, v: CFTypeRef) -> String {
    let (s, cut) = get_string(n, v, MAX_LABEL * 3);
    if s.is_empty() {
        s
    } else {
        clean_text(&s, MAX_LABEL, cut)
    }
}

fn get_bool(n: &Names, v: CFTypeRef) -> Option<bool> {
    let t = type_of(v);
    if t == n.boolean_id {
        // SAFETY: `v` is a CFBoolean.
        Some(unsafe { ffi::CFBooleanGetValue(v) != 0 })
    } else if t == n.number_id {
        get_number(n, v).map(|x| x != 0.0)
    } else {
        None
    }
}

fn get_number(n: &Names, v: CFTypeRef) -> Option<f64> {
    let t = type_of(v);
    if t == n.number_id {
        let mut out = 0f64;
        // SAFETY: `v` is a CFNumber and `out` is a valid f64 destination.
        unsafe {
            ffi::CFNumberGetValue(
                v,
                ffi::kCFNumberFloat64Type,
                &mut out as *mut f64 as *mut c_void,
            )
        };
        Some(out)
    } else if t == n.boolean_id {
        // SAFETY: `v` is a CFBoolean.
        Some(if unsafe { ffi::CFBooleanGetValue(v) != 0 } {
            1.0
        } else {
            0.0
        })
    } else {
        None
    }
}

fn get_point(n: &Names, v: CFTypeRef) -> Option<ffi::CGPoint> {
    if type_of(v) != n.axvalue_id {
        return None;
    }
    let mut p = ffi::CGPoint::default();
    // SAFETY: `v` is an AXValue; AXValueGetValue checks the requested type and fills `p`.
    let ok = unsafe {
        ffi::AXValueGetValue(v, ffi::kAXValueCGPointType, &mut p as *mut _ as *mut c_void)
    };
    (ok != 0).then_some(p)
}

fn get_size(n: &Names, v: CFTypeRef) -> Option<ffi::CGSize> {
    if type_of(v) != n.axvalue_id {
        return None;
    }
    let mut s = ffi::CGSize::default();
    // SAFETY: as in `get_point`.
    let ok = unsafe {
        ffi::AXValueGetValue(v, ffi::kAXValueCGSizeType, &mut s as *mut _ as *mut c_void)
    };
    (ok != 0).then_some(s)
}

fn get_element(n: &Names, v: CFTypeRef) -> Option<Cf> {
    if type_of(v) == n.element_id {
        Cf::from_borrowed(v)
    } else {
        None
    }
}

/// The AXUIElements in a CFArray value, at most `max` of them. Returns the elements and
/// whether some were left out.
fn get_elements(n: &Names, v: CFTypeRef, max: usize) -> Option<(Vec<Cf>, bool)> {
    if type_of(v) != n.array_id {
        return None;
    }
    // SAFETY: `v` is a CFArray; indices are below its count.
    unsafe {
        let count = ffi::CFArrayGetCount(v).max(0) as usize;
        let take = count.min(max);
        let mut out = Vec::with_capacity(take);
        for i in 0..take {
            let item = ffi::CFArrayGetValueAtIndex(v, i as ffi::CFIndex);
            if type_of(item) == n.element_id {
                if let Some(c) = Cf::from_borrowed(item) {
                    out.push(c);
                }
            }
        }
        Some((out, count > take))
    }
}

fn intersect(a: &Rect, b: &Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

/// A value attribute, decoded.
enum Val {
    None,
    Text(String, bool),
    Num(f64),
}

/// One element kept during the walk: either a candidate for the output or an element whose
/// label is gathered from its children.
struct Node {
    el: Cf,
    role: Role,
    label: String,
    gathered: String,
    value: Option<String>,
    rect: Rect,
    flags: Flags,
    depth: u8,
    emit: bool,
    group: u8,
    title_ui: Option<Cf>,
}

/// One pending element of the depth-first walk.
struct Frame {
    el: Cf,
    depth: u8,
    clip: Rect,
    in_tab_group: bool,
    absorber: Option<usize>,
    root: bool,
}

/// What kind of subtree a walk starts from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootKind {
    Window,
    MenuBar,
    Menu,
}

struct Walk<'a> {
    names: &'static Names,
    opts: &'a SnapshotOpts,
    deadline: Instant,
    nodes: Vec<Node>,
    emitted: usize,
    visited: usize,
    reads: u32,
    failures: u32,
    truncated: bool,
    api_disabled: bool,
    root_title: String,
    root_rect: Rect,
    /// Print every visited element to stderr (set OPENDIVE_AX_DEBUG).
    debug: bool,
}

impl Walk<'_> {
    fn out_of_budget(&mut self) -> bool {
        if self.api_disabled || self.failures >= MAX_FAILURES {
            return true;
        }
        if self.emitted >= self.opts.max_elements
            || self.visited
                >= self
                    .opts
                    .max_elements
                    .saturating_mul(12)
                    .saturating_add(400)
            || Instant::now() >= self.deadline
        {
            self.truncated = true;
            return true;
        }
        false
    }

    fn note_error(&mut self, err: AXError) {
        match err {
            ffi::kAXErrorAPIDisabled => self.api_disabled = true,
            ffi::kAXErrorCannotComplete => {
                // The application did not answer in time: what is below this element is
                // missing from the snapshot, so it is partial.
                self.failures += 1;
                self.truncated = true;
            }
            _ => {}
        }
    }

    fn decode_value(&self, v: CFTypeRef) -> Val {
        if type_of(v) == self.names.string_id {
            let (s, cut) = cfstring_to_string(v, MAX_VALUE * 3);
            Val::Text(s, cut)
        } else if let Some(x) = get_number(self.names, v) {
            Val::Num(x)
        } else {
            Val::None
        }
    }

    fn gather(&mut self, into: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        let g = &mut self.nodes[into].gathered;
        let have = g.chars().count();
        if have >= MAX_GATHER {
            return;
        }
        if !g.is_empty() {
            g.push(' ');
        }
        g.extend(text.chars().take(MAX_GATHER - have));
    }

    /// Walk the subtree under `root` depth first, in document order.
    fn run(&mut self, root: Cf, kind: RootKind, group: u8, clip: Rect) {
        let n = self.names;
        let mut stack = vec![Frame {
            el: root,
            depth: 0,
            clip,
            in_tab_group: false,
            absorber: None,
            root: true,
        }];
        while let Some(frame) = stack.pop() {
            if self.out_of_budget() {
                break;
            }
            self.visited += 1;
            self.reads += 1;
            let t_read = Instant::now();
            let core = match read_batch(frame.el.as_ptr(), &n.core_attrs) {
                Ok(b) => b,
                Err(e) => {
                    self.note_error(e);
                    continue;
                }
            };
            self.failures = 0;
            let core_us = t_read.elapsed().as_micros();

            let (ax_role, _) = get_string(n, core.get(C_ROLE), 64);
            let (subrole, _) = get_string(n, core.get(C_SUBROLE), 64);
            let role = roles::map_role(
                &ax_role,
                &subrole,
                if frame.in_tab_group { "AXTabGroup" } else { "" },
            );

            // Geometry and visibility.
            let pos = get_point(n, core.get(C_POS));
            let size = get_size(n, core.get(C_SIZE));
            let rect = match (pos, size) {
                (Some(p), Some(s)) => Some(ffi::rect_from_cg(ffi::CGRect { origin: p, size: s })),
                _ => None,
            };
            let on_screen = match &rect {
                // An element that reports an empty frame, or one outside what its ancestors
                // show, is not on screen; neither is anything below it.
                Some(r) => !r.is_empty() && r.intersects(&frame.clip),
                None => true,
            };
            if !on_screen {
                if self.debug {
                    eprintln!(
                        "[ax] {core_us:>5}us       {:indent$}{ax_role} (off screen)",
                        "",
                        indent = frame.depth as usize * 2
                    );
                }
                continue;
            }
            let visible = rect.is_some();
            let is_window_root = frame.root && kind == RootKind::Window;
            let walk_root = frame.root && kind != RootKind::Menu;

            let mut label = get_label(n, core.get(C_TITLE));
            if is_window_root {
                self.root_title = label.clone();
                self.root_rect = rect.unwrap_or_default();
            }
            let selected = get_bool(n, core.get(C_SELECTED)).unwrap_or(false);
            let mut flags = Flags::default();
            flags.set(
                Flags::DISABLED,
                get_bool(n, core.get(C_ENABLED)) == Some(false),
            );
            flags.set(
                Flags::FOCUSED,
                get_bool(n, core.get(C_FOCUSED)) == Some(true),
            );
            flags.set(Flags::SELECTED, selected);
            flags.set(
                Flags::EXPANDED,
                get_bool(n, core.get(C_EXPANDED)) == Some(true),
            );
            let secure = roles::is_secure(&ax_role, &subrole);
            flags.set(Flags::SECURE, secure);
            if role.editable() && !flags.has(Flags::DISABLED) && ax_role != "AXPopUpButton" {
                flags.set(Flags::EDITABLE, true);
            }

            // What the second read has to bring, if anything.
            let under = frame.absorber;
            let under_row = under
                .map(|a| self.nodes[a].role == Role::Row)
                .unwrap_or(false);
            let absorbs = roles::absorbs_text(role);
            let open_menu_holder = selected && matches!(role, Role::MenuItem | Role::MenuBarItem);
            let may_descend = walk_root
                || (!roles::never_descend(&ax_role)
                    && (!absorbs
                        || label.is_empty()
                        || roles::descend_when_labelled(role)
                        || open_menu_holder));
            let indicator = matches!(
                ax_role.as_str(),
                "AXProgressIndicator" | "AXLevelIndicator" | "AXBusyIndicator"
            );
            let wants_label = label.is_empty()
                && !walk_root
                && visible
                && !(role == Role::Cell && under_row)
                && (role.interactive()
                    || indicator
                    || matches!(role, Role::Heading | Role::Image | Role::Dialog));
            let has_title_element = matches!(
                role,
                Role::TextField
                    | Role::TextArea
                    | Role::ComboBox
                    | Role::Slider
                    | Role::CheckBox
                    | Role::Radio
            );
            let table_like = matches!(ax_role.as_str(), "AXTable" | "AXOutline");
            let list_like = matches!(ax_role.as_str(), "AXList" | "AXContentList");

            let mut req = Request::new();
            // Static text normally carries its text as the value, but some toolkits put it in
            // the description instead.
            let text_fallback = role == Role::Text && label.is_empty() && visible;
            let i_desc = req.add_if(wants_label || text_fallback, &n.description);
            let i_title_ui = req.add_if(wants_label && has_title_element, &n.title_ui);
            let i_placeholder = req.add_if(wants_label && role.editable(), &n.placeholder);
            let i_help = req.add_if(wants_label, &n.help);
            // The value travels in the second read so that it is never requested from a
            // secure field: by now the role and subrole are known.
            let i_value = req.add_if(
                visible && !secure && roles::wants_value(role, &ax_role),
                &n.value,
            );
            let i_mark = req.add_if(role == Role::MenuItem, &n.mark);
            // Tables and lists are asked for what is visible first, so that thousands of
            // scrolled-away rows are never built or sent.
            let i_rows = req.add_if(may_descend && table_like, &n.visible_rows);
            let i_header = req.add_if(may_descend && table_like, &n.header);
            let i_visible = req.add_if(may_descend && list_like, &n.visible_children);
            let i_children = req.add_if(may_descend && !table_like && !list_like, &n.children);
            let more = if req.is_empty() {
                None
            } else {
                self.reads += 1;
                match req.read(frame.el.as_ptr()) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        self.note_error(e);
                        None
                    }
                }
            };
            let more_us = t_read.elapsed().as_micros() - core_us;
            // The label: title, description, the title element (resolved after the walk),
            // placeholder, help, and for the window buttons a name for their subrole.
            if label.is_empty() {
                label = get_label(n, at(&more, i_desc));
            }
            let title_ui = if label.is_empty() {
                get_element(n, at(&more, i_title_ui))
            } else {
                None
            };
            if label.is_empty() && title_ui.is_none() {
                label = get_label(n, at(&more, i_placeholder));
                if label.is_empty() {
                    label = get_label(n, at(&more, i_help));
                }
                if label.is_empty() {
                    if let Some(s) = roles::subrole_label(&subrole) {
                        label = s.to_string();
                    }
                }
            }
            if i_mark.is_some() {
                let (mark, _) = get_string(n, at(&more, i_mark), 8);
                flags.set(Flags::CHECKED, !mark.trim().is_empty());
            }

            let mut value: Option<String> = None;
            let mut value_text = String::new();
            if i_value.is_some() {
                match self.decode_value(at(&more, i_value)) {
                    Val::Text(s, cut) => match role {
                        Role::Text => {
                            let t = clean_text(&s, MAX_LABEL, cut);
                            if !t.is_empty() {
                                label = t;
                            }
                        }
                        Role::TextField | Role::TextArea | Role::ComboBox => {
                            let t = clean_text(&s, MAX_VALUE, cut);
                            value_text = t.clone();
                            value = Some(t);
                        }
                        Role::Slider => value = Some(clean_text(&s, MAX_VALUE, cut)),
                        _ => {}
                    },
                    Val::Num(x) => match role {
                        Role::CheckBox | Role::Radio => {
                            flags.set(Flags::CHECKED, x == 1.0);
                            if x == 2.0 {
                                value = Some("mixed".to_string());
                            }
                        }
                        Role::Tab => flags.set(Flags::SELECTED, selected || x == 1.0),
                        Role::Slider | Role::Other => value = Some(format_number(x)),
                        Role::Button => flags.set(Flags::EXPANDED, x == 1.0),
                        Role::TextField | Role::ComboBox => value = Some(format_number(x)),
                        _ => {}
                    },
                    Val::None => {
                        if matches!(role, Role::TextField | Role::TextArea) {
                            value = Some(String::new());
                        }
                    }
                }
            }

            if self.debug {
                eprintln!(
                    "[ax] {core_us:>5}us {more_us:>5}us {:indent$}{ax_role} {subrole} {:?} asked {} more; label {} chars, value {:?} chars",
                    "",
                    rect.map(|r| (r.x, r.y, r.w, r.h)),
                    req.len,
                    label.chars().count(),
                    value.as_ref().map(|v| v.chars().count()),
                    indent = frame.depth as usize * 2
                );
            }

            // Decide whether the element is listed, and who collects the text below it.
            let mut emit = false;
            let mut keep_node = false;
            let mut child_absorber = under;
            let mut descend = may_descend;
            match role {
                Role::Text => {
                    match under {
                        Some(a) => self.gather(a, &label),
                        None => emit = self.opts.include_text && !label.is_empty(),
                    }
                    descend = false;
                }
                Role::Cell if under_row => {
                    // A cell inside a row is not a target of its own: its text names the row.
                    if let Some(a) = under {
                        self.gather(a, &label);
                    }
                }
                Role::Heading if under.is_some() => {
                    if let Some(a) = under {
                        self.gather(a, &label);
                    }
                    descend = label.is_empty();
                }
                Role::Image => match under {
                    Some(a) => self.gather(a, &label),
                    None => emit = self.opts.include_text && !label.is_empty(),
                },
                _ if roles::absorbs_text(role) => {
                    emit = role.interactive() || self.opts.include_text;
                    keep_node = true;
                    child_absorber = Some(self.nodes.len());
                    // A highlighted menu title or menu item may have its menu open.
                    descend = descend
                        && (label.is_empty()
                            || roles::descend_when_labelled(role)
                            || open_menu_holder);
                }
                Role::TextField | Role::TextArea | Role::ComboBox | Role::Slider => {
                    emit = true;
                    if under_row && !secure {
                        if let Some(a) = under {
                            self.gather(a, &value_text);
                        }
                    }
                }
                Role::Dialog => emit = !frame.root,
                Role::Menu => child_absorber = None,
                Role::Other => emit = self.opts.include_text && !label.is_empty() && indicator,
                _ => {}
            }
            if !visible {
                emit = false;
            }
            if walk_root {
                emit = false;
                keep_node = false;
                child_absorber = None;
                descend = true;
            }

            if emit || keep_node {
                if emit {
                    self.emitted += 1;
                }
                self.nodes.push(Node {
                    el: frame.el.clone(),
                    role,
                    label,
                    gathered: String::new(),
                    value,
                    rect: rect.unwrap_or_default(),
                    flags,
                    depth: frame.depth,
                    emit,
                    group,
                    title_ui,
                });
            }

            if !descend {
                continue;
            }
            let mut children: Vec<Cf> = Vec::new();
            let mut cut = false;
            let mut have = false;
            if let Some((rows, more_rows)) = get_elements(n, at(&more, i_rows), MAX_CHILDREN) {
                children = rows;
                cut = more_rows;
                have = true;
                if let Some(h) = get_element(n, at(&more, i_header)) {
                    children.insert(0, h);
                }
            } else if let Some((kids, more_kids)) =
                get_elements(n, at(&more, i_visible), MAX_CHILDREN)
            {
                if !kids.is_empty() {
                    children = kids;
                    cut = more_kids;
                    have = true;
                }
            } else if let Some((kids, more_kids)) =
                get_elements(n, at(&more, i_children), MAX_CHILDREN)
            {
                children = kids;
                cut = more_kids;
                have = true;
            }
            if !have && i_children.is_none() {
                // The table or list does not say what is visible: take all of its children.
                self.reads += 1;
                match read_attr(frame.el.as_ptr(), &n.children) {
                    Ok(v) => {
                        if let Some((kids, more_kids)) = get_elements(n, v.as_ptr(), MAX_CHILDREN) {
                            children = kids;
                            cut = more_kids;
                        }
                    }
                    Err(e) => self.note_error(e),
                }
            }
            if cut {
                self.truncated = true;
            }
            let clip = match &rect {
                Some(r) if roles::clips_children(&ax_role) => intersect(&frame.clip, r),
                _ => frame.clip,
            };
            let in_tab_group = ax_role == "AXTabGroup";
            let depth = frame.depth.saturating_add(1);
            for child in children.into_iter().rev() {
                stack.push(Frame {
                    el: child,
                    depth,
                    clip,
                    in_tab_group,
                    absorber: child_absorber,
                    root: false,
                });
            }
        }
    }
}

/// What we know about one application we have read.
struct AppEntry {
    info: AppInfo,
    element: Cf,
    set_manual: bool,
    set_enhanced: bool,
}

/// How a snapshot spent its time, for the probe and for tuning.
#[derive(Clone, Copy, Debug, Default)]
pub struct SnapshotStats {
    /// Elements visited (one or two batched reads each).
    pub visited: u32,
    /// Accessibility calls made in total.
    pub reads: u32,
    /// True when this snapshot was the first for its application and asked it to expose web
    /// content (Chromium and Electron build their accessibility tree after this request).
    pub woke_app: bool,
    /// The web engine of the frontmost application: "native", "electron" or "chromium".
    pub engine: &'static str,
}

/// Everything the accessibility side remembers between calls.
pub struct AxState {
    seq: u64,
    ids: IdMap<Cf>,
    latest: HashMap<ElementId, Cf>,
    apps: HashMap<i32, AppEntry>,
    system: Option<Cf>,
    /// The process that was frontmost at the last snapshot of the frontmost application.
    last_front: Option<i32>,
    last_stats: SnapshotStats,
}

/// Pay the one-time costs of the Accessibility client before the first snapshot needs them:
/// its first read in a process, and its first read from each application (measured at about
/// 20 ms per application, every later read from it taking well under a millisecond). Reads
/// one attribute from the frontmost application and then from every other running one.
/// Read-only; does nothing without the Accessibility permission, and never prompts.
pub fn warm_up() {
    let n = names();
    // SAFETY: a plain C query, then the creation of the system-wide object (no IPC).
    let system = unsafe {
        if ffi::AXIsProcessTrusted() == 0 {
            return;
        }
        Cf::from_owned(ffi::AXUIElementCreateSystemWide())
    };
    let Some(system) = system else { return };
    let mut front = 0i32;
    if let Ok(app) = read_attr(system.as_ptr(), &n.focused_app) {
        if app.type_id() == n.element_id {
            // SAFETY: `app` is an AXUIElement and `front` a valid destination.
            unsafe { ffi::AXUIElementGetPid(app.as_ptr(), &mut front) };
            let _ = read_batch(app.as_ptr(), &n.app_attrs);
        }
    }
    for (pid, _) in sys::running_apps() {
        if pid == front {
            continue;
        }
        // SAFETY: creates an accessibility object for a process id (no IPC), then limits how
        // long this one object waits for an application that does not answer.
        let app = unsafe {
            let app = Cf::from_owned(ffi::AXUIElementCreateApplication(pid));
            if let Some(a) = &app {
                ffi::AXUIElementSetMessagingTimeout(a.as_ptr(), 1.0);
            }
            app
        };
        if let Some(app) = app {
            let _ = read_attr(app.as_ptr(), &n.role);
        }
    }
}

impl AxState {
    pub fn new() -> Self {
        // SAFETY: creates the system-wide accessibility object; no IPC happens here.
        let system = Cf::from_owned(unsafe { ffi::AXUIElementCreateSystemWide() });
        Self {
            seq: 0,
            ids: IdMap::new(),
            latest: HashMap::new(),
            apps: HashMap::new(),
            system,
            last_front: None,
            last_stats: SnapshotStats::default(),
        }
    }

    /// Statistics of the most recent snapshot.
    pub fn last_stats(&self) -> SnapshotStats {
        self.last_stats
    }

    /// The frontmost application's accessibility object and process id.
    /// The frontmost application. The system-wide object is asked first; it can refuse (seen
    /// with a full-screen Chrome window: "cannot complete"), and then the candidates are, in
    /// order, the application that was frontmost last time, the one AppKit names and the
    /// owner of the frontmost window: the first that says it is frontmost wins.
    ///
    /// This process is never the answer: when its own window has the focus (OpenDive's bar),
    /// the application meant is the one behind it, the owner of the frontmost window that is
    /// not ours.
    fn front_app(&mut self, stats: &mut SnapshotStats) -> Result<(Cf, i32)> {
        let n = names();
        let own = std::process::id() as i32;
        let mut own_is_front = false;
        if let Some(system) = &self.system {
            stats.reads += 1;
            match read_attr(system.as_ptr(), &n.focused_app) {
                Ok(app) if app.type_id() == n.element_id => {
                    let mut pid = 0i32;
                    // SAFETY: `app` is an AXUIElement and `pid` a valid destination.
                    if unsafe { ffi::AXUIElementGetPid(app.as_ptr(), &mut pid) }
                        == ffi::kAXErrorSuccess
                        && pid > 0
                    {
                        if pid != own {
                            self.last_front = Some(pid);
                            return Ok((app, pid));
                        }
                        own_is_front = true;
                    }
                }
                Err(ffi::kAXErrorAPIDisabled) => {
                    return Err(Error::Permission(PermissionKind::Accessibility))
                }
                _ => {}
            }
        }
        // SAFETY: plain C query.
        if unsafe { ffi::AXIsProcessTrusted() } == 0 {
            return Err(Error::Permission(PermissionKind::Accessibility));
        }
        let app_for = |pid: i32| -> Option<Cf> {
            // SAFETY: creates an accessibility object for a process id; no IPC happens here.
            Cf::from_owned(unsafe { ffi::AXUIElementCreateApplication(pid) })
        };
        let mut tried: [i32; 2] = [0; 2];
        let candidates = if own_is_front {
            [None, None]
        } else {
            [self.last_front, sys::frontmost_pid_appkit()]
        };
        for (slot, candidate) in candidates.into_iter().enumerate() {
            let Some(pid) = candidate.filter(|p| *p > 0 && *p != own && !tried.contains(p)) else {
                continue;
            };
            tried[slot] = pid;
            let Some(app) = app_for(pid) else { continue };
            stats.reads += 1;
            if let Ok(v) = read_attr(app.as_ptr(), &n.frontmost) {
                if get_bool(n, v.as_ptr()) == Some(true) {
                    self.last_front = Some(pid);
                    return Ok((app, pid));
                }
            }
        }
        // Neither is frontmost any more: the window server's list is always current.
        let pid = sys::front_window_owner()
            .or_else(|| sys::frontmost_pid_appkit().filter(|p| *p != own))
            .ok_or_else(|| Error::NotFound("no frontmost application".into()))?;
        let app = app_for(pid).ok_or_else(|| {
            Error::Os("could not create the application's accessibility object".into())
        })?;
        self.last_front = Some(pid);
        Ok((app, pid))
    }

    /// Ask a Chromium or Electron application to expose its web content. Done once per process.
    fn wake(app: &Cf, info: &AppInfo) -> (bool, bool) {
        let n = names();
        // SAFETY: `app` is a live AXUIElement; the attribute names are CFStrings and the value
        // is the constant kCFBooleanTrue.
        unsafe {
            match info.engine {
                Engine::Electron => {
                    // Electron applies this even though the call may report the attribute as
                    // unsupported, so the result is not checked.
                    let m = ffi::AXUIElementSetAttributeValue(
                        app.as_ptr(),
                        n.manual.as_ptr(),
                        ffi::kCFBooleanTrue,
                    );
                    if std::env::var_os("OPENDIVE_AX_DEBUG").is_some() {
                        eprintln!("[ax] wake: AXManualAccessibility -> {m}");
                    }
                    (true, false)
                }
                Engine::Chromium => {
                    let already = read_attr(app.as_ptr(), &n.enhanced)
                        .ok()
                        .and_then(|v| get_bool(n, v.as_ptr()))
                        .unwrap_or(false);
                    if already {
                        (false, false)
                    } else {
                        // Applications built on a renamed Electron may only know one of the two.
                        let m = ffi::AXUIElementSetAttributeValue(
                            app.as_ptr(),
                            n.manual.as_ptr(),
                            ffi::kCFBooleanTrue,
                        );
                        let e = ffi::AXUIElementSetAttributeValue(
                            app.as_ptr(),
                            n.enhanced.as_ptr(),
                            ffi::kCFBooleanTrue,
                        );
                        if std::env::var_os("OPENDIVE_AX_DEBUG").is_some() {
                            eprintln!("[ax] wake: AXManualAccessibility -> {m}, AXEnhancedUserInterface -> {e}");
                        }
                        (true, true)
                    }
                }
                Engine::Native => (false, false),
            }
        }
    }

    /// Build a snapshot of the frontmost application's focused window.
    pub fn snapshot(&mut self, opts: &SnapshotOpts) -> Result<Snapshot> {
        self.snapshot_of(None, opts)
    }

    /// Build a snapshot of the focused (or main, or first) window of the process `pid`, which
    /// does not have to be frontmost. Nothing is brought forward.
    pub fn snapshot_pid(&mut self, pid: i32, opts: &SnapshotOpts) -> Result<Snapshot> {
        self.snapshot_of(Some(pid), opts)
    }

    fn snapshot_of(&mut self, target: Option<i32>, opts: &SnapshotOpts) -> Result<Snapshot> {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(opts.deadline_ms as u64);
        let n = names();
        let mut stats = SnapshotStats::default();

        // One unresponsive application must not hold the caller for the default six seconds.
        if let Some(system) = &self.system {
            let secs = (opts.deadline_ms as f32 / 1000.0 * 3.0).clamp(0.4, 2.0);
            // SAFETY: sets a process-local timeout on the system-wide object; no IPC.
            unsafe { ffi::AXUIElementSetMessagingTimeout(system.as_ptr(), secs) };
        }

        let debug = std::env::var_os("OPENDIVE_AX_DEBUG").is_some();
        let phase = |what: &str| {
            if debug {
                eprintln!("[ax] phase {what} at {} us", started.elapsed().as_micros());
            }
        };
        phase("start");
        let (app_el, pid) = match target {
            Some(pid) => {
                // SAFETY: creates an accessibility object for a process id; no IPC happens here.
                let app = Cf::from_owned(unsafe { ffi::AXUIElementCreateApplication(pid) })
                    .ok_or_else(|| {
                        Error::Os("could not create the application's accessibility object".into())
                    })?;
                (app, pid)
            }
            None => self.front_app(&mut stats)?,
        };
        phase("front application known");
        if let Entry::Vacant(slot) = self.apps.entry(pid) {
            let info = sys::app_info(pid).unwrap_or(AppInfo {
                name: String::new(),
                engine: Engine::Native,
            });
            let (set_manual, set_enhanced) = Self::wake(&app_el, &info);
            stats.woke_app = set_manual || set_enhanced;
            slot.insert(AppEntry {
                info,
                element: app_el.clone(),
                set_manual,
                set_enhanced,
            });
            // Forget applications that have quit.
            if self.apps.len() > 64 {
                self.apps
                    .retain(|&p, _| p == pid || sys::app_info(p).is_some());
            }
        }
        let (app_name, engine) = self
            .apps
            .get(&pid)
            .map(|e| (e.info.name.clone(), e.info.engine))
            .unwrap_or((String::new(), Engine::Native));
        stats.engine = match engine {
            Engine::Native => "native",
            Engine::Electron => "electron",
            Engine::Chromium => "chromium",
        };

        phase("application looked up");
        stats.reads += 1;
        let app_batch = match read_batch(app_el.as_ptr(), &n.app_attrs) {
            Ok(b) => b,
            Err(ffi::kAXErrorAPIDisabled) => {
                return Err(Error::Permission(PermissionKind::Accessibility))
            }
            Err(e) => {
                // SAFETY: plain C query.
                if unsafe { ffi::AXIsProcessTrusted() } == 0 {
                    return Err(Error::Permission(PermissionKind::Accessibility));
                }
                return Err(Error::Os(format!(
                    "the frontmost application did not answer (AXError {e})"
                )));
            }
        };
        let mut window = get_element(n, app_batch.get(A_FOCUSED_WINDOW))
            .or_else(|| get_element(n, app_batch.get(A_MAIN_WINDOW)));
        if window.is_none() {
            stats.reads += 1;
            if let Ok(list) = read_attr(app_el.as_ptr(), &n.windows) {
                window = get_elements(n, list.as_ptr(), 1).and_then(|(v, _)| v.into_iter().next());
            }
        }
        let app_title = get_label(n, app_batch.get(A_TITLE));
        let menu_bar = get_element(n, app_batch.get(A_MENU_BAR));
        let focused_el = get_element(n, app_batch.get(A_FOCUSED_UI));

        phase("application attributes read");
        let displays = sys::displays();
        let desktop = sys::desktop_bounds(&displays);
        phase("displays read");

        // An open menu is what the user is looking at, so it is walked first and cannot be
        // cut off by a large window.
        let menu_root = focused_el
            .as_ref()
            .and_then(|f| self.open_menu_root(f, &mut stats));
        phase("open menu looked for");
        let walk_all = || -> Walk<'_> {
            let mut walk = Walk {
                names: n,
                opts,
                deadline,
                nodes: Vec::with_capacity(opts.max_elements.min(512) + 64),
                emitted: 0,
                visited: 0,
                reads: 0,
                failures: 0,
                truncated: false,
                api_disabled: false,
                root_title: String::new(),
                root_rect: Rect::default(),
                debug,
            };
            if let Some(m) = &menu_root {
                walk.run(m.clone(), RootKind::Menu, 2, desktop);
            }
            if opts.include_menu_bar {
                if let Some(mb) = &menu_bar {
                    walk.run(mb.clone(), RootKind::MenuBar, 0, desktop);
                }
            }
            if let Some(w) = &window {
                walk.run(w.clone(), RootKind::Window, 1, desktop);
            }
            walk
        };
        let walk_started = Instant::now();
        let mut walk = walk_all();
        let mut walk_cost = walk_started.elapsed();
        phase("tree walked");
        if stats.woke_app && !walk.api_disabled {
            // The application builds its web content's accessibility tree after being asked,
            // on its own time. Look again until the tree stops growing or the deadline passes,
            // so the first snapshot of such an application is not an empty window. A look is
            // only started when there is time to finish it, and a look that was cut short
            // never replaces a fuller one.
            let mut grew = false;
            let mut settled = false;
            while Instant::now() + WAKE_POLL + walk_cost < deadline {
                std::thread::sleep(WAKE_POLL);
                let look_started = Instant::now();
                let next = walk_all();
                walk_cost = look_started.elapsed();
                if next.truncated && next.visited < walk.visited {
                    stats.reads += next.reads;
                    break;
                }
                let bigger = next.visited > walk.visited;
                let same = next.visited == walk.visited;
                stats.reads += walk.reads;
                walk = next;
                if bigger {
                    grew = true;
                } else if same && grew {
                    settled = true;
                    break;
                }
            }
            if !settled {
                // Either nothing has appeared yet or it was still appearing: say it is partial.
                walk.truncated = true;
            }
            phase("waited for web content");
        }
        if walk.api_disabled {
            return Err(Error::Permission(PermissionKind::Accessibility));
        }
        stats.visited = walk.visited as u32;
        stats.reads += walk.reads;

        // Labels that come from a separate title element.
        let needs_title = walk
            .nodes
            .iter()
            .any(|x| x.emit && x.label.is_empty() && x.title_ui.is_some());
        if needs_title {
            let index: HashMap<&Cf, usize> = walk
                .nodes
                .iter()
                .enumerate()
                .map(|(i, x)| (&x.el, i))
                .collect();
            let mut found: Vec<(usize, String)> = Vec::new();
            for (i, node) in walk.nodes.iter().enumerate() {
                if !(node.emit && node.label.is_empty()) {
                    continue;
                }
                let Some(t) = &node.title_ui else { continue };
                if let Some(&j) = index.get(t) {
                    if !walk.nodes[j].label.is_empty() {
                        found.push((i, walk.nodes[j].label.clone()));
                        continue;
                    }
                }
                // The title element was not part of the walk: read it directly. Its value is
                // only requested once its role says it is plain text.
                stats.reads += 1;
                if let Ok(r) = read_attr(t.as_ptr(), &n.role) {
                    let (r, _) = get_string(n, r.as_ptr(), 64);
                    if r == "AXStaticText" {
                        stats.reads += 1;
                        if let Ok(v) = read_attr(t.as_ptr(), &n.value) {
                            let (s, cut) = get_string(n, v.as_ptr(), MAX_LABEL * 3);
                            found.push((i, clean_text(&s, MAX_LABEL, cut)));
                        }
                    }
                }
            }
            for (i, text) in found {
                walk.nodes[i].label = text;
            }
        }

        // Turn the kept nodes into elements with stable ids.
        self.ids.begin();
        self.latest.clear();
        let mut groups: [Vec<Element>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut seen: HashSet<ElementId> = HashSet::new();
        let mut focused: Option<ElementId> = None;
        for node in walk.nodes.iter_mut() {
            if !node.emit {
                continue;
            }
            let mut label = std::mem::take(&mut node.label);
            let gathered = std::mem::take(&mut node.gathered);
            if (label.is_empty() || gathered.contains(label.as_str())) && !gathered.is_empty() {
                label = clean_text(&gathered, MAX_GATHER, false);
            }
            if label.is_empty()
                && node.value.is_none()
                && matches!(
                    node.role,
                    Role::Row | Role::Cell | Role::MenuItem | Role::Heading
                )
            {
                // Separators and empty rows.
                continue;
            }
            let id = self.ids.id_for(&node.el);
            if !seen.insert(id) {
                continue;
            }
            let is_focused = focused_el.as_ref().map(|f| *f == node.el).unwrap_or(false);
            if is_focused {
                node.flags.set(Flags::FOCUSED, true);
                focused = Some(id);
            }
            self.latest.insert(id, node.el.clone());
            groups[(node.group as usize).min(2)].push(Element {
                id,
                role: node.role,
                label,
                value: node.value.take(),
                rect: node.rect,
                flags: node.flags,
                depth: node.depth,
            });
        }
        self.ids.finish();

        let mut elements = Vec::with_capacity(groups.iter().map(Vec::len).sum());
        for g in groups.iter_mut() {
            sort_reading_order(g);
            elements.append(g);
        }
        if focused.is_none() {
            focused = elements
                .iter()
                .find(|e| e.flags.has(Flags::FOCUSED) && e.role.editable())
                .or_else(|| elements.iter().find(|e| e.flags.has(Flags::FOCUSED)))
                .map(|e| e.id);
        }

        let window_rect = walk.root_rect;
        let screen = sys::display_for(&displays, &window_rect);
        self.seq += 1;
        stats.reads += 1; // the frontmost application query
        self.last_stats = stats;
        Ok(Snapshot {
            seq: self.seq,
            ts_ms: clock::now_ms(),
            app: if app_name.is_empty() {
                app_title
            } else {
                app_name
            },
            window: walk.root_title,
            window_rect,
            screen: screen.as_ref().map(|d| d.bounds).unwrap_or(desktop),
            scale: screen.as_ref().map(|d| d.scale).unwrap_or(1.0),
            cursor: sys::cursor(),
            focused,
            elements,
            truncated: walk.truncated,
            took_us: started.elapsed().as_micros().min(u32::MAX as u128) as u32,
        })
    }

    /// When keyboard focus is inside a menu, find the outermost menu that is not part of the
    /// menu bar (a context menu or a pop-up menu). Menu bar menus are found through the bar.
    fn open_menu_root(&self, focused: &Cf, stats: &mut SnapshotStats) -> Option<Cf> {
        let n = names();
        let role_of = |el: &Cf, stats: &mut SnapshotStats| -> String {
            stats.reads += 1;
            read_attr(el.as_ptr(), &n.role)
                .map(|r| get_string(n, r.as_ptr(), 64).0)
                .unwrap_or_default()
        };
        let first = role_of(focused, stats);
        if first != "AXMenu" && first != "AXMenuItem" {
            return None;
        }
        let mut top: Option<Cf> = (first == "AXMenu").then(|| focused.clone());
        let mut current = focused.clone();
        for _ in 0..8 {
            stats.reads += 1;
            let Ok(parent) = read_attr(current.as_ptr(), &n.parent) else {
                break;
            };
            if parent.type_id() != n.element_id {
                break;
            }
            match role_of(&parent, stats).as_str() {
                "AXMenu" => top = Some(parent.clone()),
                "AXMenuItem" => {}
                // The menu hangs off the menu bar: the menu bar walk covers it.
                "AXMenuBarItem" | "AXMenuBar" => return None,
                _ => break,
            }
            current = parent;
        }
        top
    }

    /// The frame of the frontmost application's focused window, read directly (three calls).
    pub fn front_window_rect(&mut self) -> Option<Rect> {
        let n = names();
        let (app, _) = self.front_app(&mut SnapshotStats::default()).ok()?;
        let batch = read_batch(app.as_ptr(), &n.app_attrs).ok()?;
        let window = get_element(n, batch.get(A_FOCUSED_WINDOW))
            .or_else(|| get_element(n, batch.get(A_MAIN_WINDOW)))?;
        let w = read_batch(window.as_ptr(), &n.core_attrs).ok()?;
        let origin = get_point(n, w.get(C_POS))?;
        let size = get_size(n, w.get(C_SIZE))?;
        Some(ffi::rect_from_cg(ffi::CGRect { origin, size }))
    }

    /// Perform an accessibility action on an element of the latest snapshot.
    pub fn element_action(&self, id: ElementId, action: ElementAction) -> Result<()> {
        let n = names();
        let el = self
            .latest
            .get(&id)
            .ok_or_else(|| Error::NotFound(format!("element {id}")))?;
        // A press that opens a menu or a modal sheet does not answer until it closes. Wait
        // only briefly: the action has been delivered by then.
        // SAFETY: sets a process-local timeout for this object; no IPC.
        unsafe { ffi::AXUIElementSetMessagingTimeout(el.as_ptr(), 0.35) };
        // SAFETY: `el` is a live AXUIElement, the names are CFStrings, the value a constant.
        let err = unsafe {
            match action {
                ElementAction::Press => {
                    ffi::AXUIElementPerformAction(el.as_ptr(), n.press.as_ptr())
                }
                ElementAction::ShowMenu => {
                    ffi::AXUIElementPerformAction(el.as_ptr(), n.show_menu.as_ptr())
                }
                ElementAction::Focus => ffi::AXUIElementSetAttributeValue(
                    el.as_ptr(),
                    n.focused.as_ptr(),
                    ffi::kCFBooleanTrue,
                ),
            }
        };
        action_result(err, action)
    }

    /// Undo the requests made by `wake` for applications that are still running.
    fn restore_apps(&mut self) {
        let n = names();
        for (_, entry) in self.apps.drain() {
            if !(entry.set_manual || entry.set_enhanced) {
                continue;
            }
            // SAFETY: `entry.element` is a live AXUIElement (the process may have quit, in which
            // case the calls fail quickly); the names are CFStrings and the value a constant.
            unsafe {
                ffi::AXUIElementSetMessagingTimeout(entry.element.as_ptr(), 0.2);
                if entry.set_manual {
                    ffi::AXUIElementSetAttributeValue(
                        entry.element.as_ptr(),
                        n.manual.as_ptr(),
                        ffi::kCFBooleanFalse,
                    );
                }
                if entry.set_enhanced {
                    ffi::AXUIElementSetAttributeValue(
                        entry.element.as_ptr(),
                        n.enhanced.as_ptr(),
                        ffi::kCFBooleanFalse,
                    );
                }
            }
        }
    }
}

/// Measure what the reads cost for the first `limit` elements of the process `pid`'s window:
/// the first read of every element, then each attribute of the second read on its own, in
/// microseconds per element. A tuning aid for the attribute lists; read-only.
#[doc(hidden)]
pub fn bench_attributes(pid: i32, limit: usize) -> Vec<(String, u64)> {
    let n = names();
    let mut out = Vec::new();
    // SAFETY: creates an accessibility object for a process id; no IPC happens here.
    let Some(app) = Cf::from_owned(unsafe { ffi::AXUIElementCreateApplication(pid) }) else {
        return out;
    };
    let Ok(batch) = read_batch(app.as_ptr(), &n.app_attrs) else {
        return out;
    };
    let window = get_element(n, batch.get(A_FOCUSED_WINDOW))
        .or_else(|| get_element(n, batch.get(A_MAIN_WINDOW)))
        .or_else(|| {
            let list = read_attr(app.as_ptr(), &n.windows).ok()?;
            get_elements(n, list.as_ptr(), 1).and_then(|(v, _)| v.into_iter().next())
        });
    let Some(window) = window else { return out };
    // Collect elements breadth first.
    let mut elements = vec![window];
    let mut i = 0;
    while i < elements.len() && elements.len() < limit {
        if let Ok(v) = read_attr(elements[i].as_ptr(), &n.children) {
            if let Some((kids, _)) = get_elements(n, v.as_ptr(), 64) {
                elements.extend(kids);
            }
        }
        i += 1;
    }
    elements.truncate(limit);
    let count = elements.len().max(1) as u64;
    let t = Instant::now();
    for el in &elements {
        let _ = read_batch(el.as_ptr(), &n.core_attrs);
    }
    out.push((
        format!(
            "first read, {} attributes ({} elements)",
            CORE_ATTRS.len(),
            elements.len()
        ),
        t.elapsed().as_micros() as u64 / count,
    ));
    let singles: [(&str, &Cf); 10] = [
        ("AXRole", &n.role),
        ("AXChildren", &n.children),
        ("AXVisibleChildren", &n.visible_children),
        ("AXVisibleRows", &n.visible_rows),
        ("AXHeader", &n.header),
        ("AXDescription", &n.description),
        ("AXTitleUIElement", &n.title_ui),
        ("AXPlaceholderValue", &n.placeholder),
        ("AXHelp", &n.help),
        ("AXMenuItemMarkChar", &n.mark),
    ];
    for (name, attr) in singles {
        let t = Instant::now();
        for el in &elements {
            let _ = read_attr(el.as_ptr(), attr);
        }
        out.push((name.to_string(), t.elapsed().as_micros() as u64 / count));
    }
    out
}

impl Default for AxState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AxState {
    fn drop(&mut self) {
        self.restore_apps();
    }
}

/// Map the result of an accessibility action to the core's error type.
pub fn action_result(err: AXError, action: ElementAction) -> Result<()> {
    match err {
        ffi::kAXErrorSuccess => Ok(()),
        // The application is busy handling the action (a menu or modal sheet is now open).
        ffi::kAXErrorCannotComplete if action != ElementAction::Focus => Ok(()),
        ffi::kAXErrorActionUnsupported
        | ffi::kAXErrorAttributeUnsupported
        | ffi::kAXErrorFailure
        | -25201 => Err(Error::Unsupported(match action {
            ElementAction::Press => "the element has no press action",
            ElementAction::Focus => "the element cannot take keyboard focus",
            ElementAction::ShowMenu => "the element has no menu action",
        })),
        ffi::kAXErrorInvalidUIElement => {
            Err(Error::NotFound("the element no longer exists".into()))
        }
        ffi::kAXErrorAPIDisabled => Err(Error::Permission(PermissionKind::Accessibility)),
        e => Err(Error::Os(format!(
            "accessibility action failed (AXError {e})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_results() {
        assert!(action_result(ffi::kAXErrorSuccess, ElementAction::Press).is_ok());
        assert!(action_result(ffi::kAXErrorCannotComplete, ElementAction::Press).is_ok());
        assert!(action_result(ffi::kAXErrorCannotComplete, ElementAction::ShowMenu).is_ok());
        assert!(matches!(
            action_result(ffi::kAXErrorCannotComplete, ElementAction::Focus),
            Err(Error::Os(_))
        ));
        assert!(matches!(
            action_result(ffi::kAXErrorActionUnsupported, ElementAction::Press),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            action_result(ffi::kAXErrorAttributeUnsupported, ElementAction::Focus),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            action_result(ffi::kAXErrorInvalidUIElement, ElementAction::Press),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            action_result(ffi::kAXErrorAPIDisabled, ElementAction::Press),
            Err(Error::Permission(PermissionKind::Accessibility))
        ));
    }

    #[test]
    fn unknown_element_is_not_found() {
        let state = AxState::new();
        assert!(matches!(
            state.element_action(12345, ElementAction::Press),
            Err(Error::NotFound(_))
        ));
    }

    #[test]
    fn rect_intersection() {
        let a = Rect::new(0, 0, 100, 100);
        assert_eq!(
            intersect(&a, &Rect::new(50, 50, 100, 100)),
            Rect::new(50, 50, 50, 50)
        );
        assert!(intersect(&a, &Rect::new(200, 200, 10, 10)).is_empty());
        assert_eq!(intersect(&a, &a), a);
    }

    #[test]
    fn attribute_lists_match_their_indices() {
        assert_eq!(CORE_ATTRS[C_ROLE], "AXRole");
        assert_eq!(CORE_ATTRS[C_SUBROLE], "AXSubrole");
        assert_eq!(CORE_ATTRS[C_TITLE], "AXTitle");
        assert_eq!(CORE_ATTRS[C_POS], "AXPosition");
        assert_eq!(CORE_ATTRS[C_SIZE], "AXSize");
        assert_eq!(CORE_ATTRS[C_ENABLED], "AXEnabled");
        assert_eq!(CORE_ATTRS[C_FOCUSED], "AXFocused");
        assert_eq!(CORE_ATTRS[C_SELECTED], "AXSelected");
        assert_eq!(CORE_ATTRS[C_EXPANDED], "AXExpanded");
        assert_eq!(APP_ATTRS[A_FOCUSED_WINDOW], "AXFocusedWindow");
        assert_eq!(APP_ATTRS[A_MAIN_WINDOW], "AXMainWindow");
        assert_eq!(APP_ATTRS[A_TITLE], "AXTitle");
        assert_eq!(APP_ATTRS[A_MENU_BAR], "AXMenuBar");
        assert_eq!(APP_ATTRS[A_FOCUSED_UI], "AXFocusedUIElement");
        // The value attribute is never part of the first read, which is made before the
        // element is known not to be a secure field.
        assert!(!CORE_ATTRS.contains(&"AXValue"));
    }

    #[test]
    fn a_request_reports_positions_and_stops_when_full() {
        let n = names();
        let mut r = Request::new();
        assert!(r.is_empty());
        assert_eq!(r.add_if(false, &n.value), None);
        assert_eq!(r.add(&n.description), Some(0));
        assert_eq!(r.add_if(true, &n.children), Some(1));
        for _ in 0..8 {
            assert!(r.add(&n.help).is_some());
        }
        assert_eq!(r.add(&n.help), None);
        assert!(!r.is_empty());
    }
}
