// UI Automation: builds the accessibility snapshot of the foreground window and performs
// element actions.
// Invariants: every UI Automation object lives on the one worker thread that created it (the
// multithreaded apartment); the value of an element with IsPassword is never requested, neither
// through the cache request (which carries no value property) nor live; the walk stops at the
// element budget and at the deadline and says so through `truncated`; ids come from the
// element's RuntimeId, so the same element keeps its id across snapshots.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use opendive_core::clock;
use opendive_core::platform::ElementAction;
use opendive_core::types::{Element, ElementId, Flags, Rect, Role, Snapshot, SnapshotOpts};
use opendive_core::{Error, Result};
use windows::core::Interface;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{
    VariantClear, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8,
};
use windows::Win32::UI::Accessibility::*;

use crate::geom::{intersect, reading_order, rect_ltrb};
use crate::ids::IdTable;
use crate::roles::{self, RoleHints};
use crate::sys;

// The pure role table uses plain numbers so it can be tested on any host; make sure they are
// the numbers the bindings use.
const _: () = {
    assert!(UIA_ButtonControlTypeId.0 == roles::CT_BUTTON);
    assert!(UIA_CalendarControlTypeId.0 == roles::CT_CALENDAR);
    assert!(UIA_CheckBoxControlTypeId.0 == roles::CT_CHECKBOX);
    assert!(UIA_ComboBoxControlTypeId.0 == roles::CT_COMBOBOX);
    assert!(UIA_EditControlTypeId.0 == roles::CT_EDIT);
    assert!(UIA_HyperlinkControlTypeId.0 == roles::CT_HYPERLINK);
    assert!(UIA_ImageControlTypeId.0 == roles::CT_IMAGE);
    assert!(UIA_ListItemControlTypeId.0 == roles::CT_LISTITEM);
    assert!(UIA_ListControlTypeId.0 == roles::CT_LIST);
    assert!(UIA_MenuControlTypeId.0 == roles::CT_MENU);
    assert!(UIA_MenuBarControlTypeId.0 == roles::CT_MENUBAR);
    assert!(UIA_MenuItemControlTypeId.0 == roles::CT_MENUITEM);
    assert!(UIA_ProgressBarControlTypeId.0 == roles::CT_PROGRESSBAR);
    assert!(UIA_RadioButtonControlTypeId.0 == roles::CT_RADIOBUTTON);
    assert!(UIA_ScrollBarControlTypeId.0 == roles::CT_SCROLLBAR);
    assert!(UIA_SliderControlTypeId.0 == roles::CT_SLIDER);
    assert!(UIA_SpinnerControlTypeId.0 == roles::CT_SPINNER);
    assert!(UIA_StatusBarControlTypeId.0 == roles::CT_STATUSBAR);
    assert!(UIA_TabControlTypeId.0 == roles::CT_TAB);
    assert!(UIA_TabItemControlTypeId.0 == roles::CT_TABITEM);
    assert!(UIA_TextControlTypeId.0 == roles::CT_TEXT);
    assert!(UIA_ToolBarControlTypeId.0 == roles::CT_TOOLBAR);
    assert!(UIA_ToolTipControlTypeId.0 == roles::CT_TOOLTIP);
    assert!(UIA_TreeControlTypeId.0 == roles::CT_TREE);
    assert!(UIA_TreeItemControlTypeId.0 == roles::CT_TREEITEM);
    assert!(UIA_CustomControlTypeId.0 == roles::CT_CUSTOM);
    assert!(UIA_GroupControlTypeId.0 == roles::CT_GROUP);
    assert!(UIA_ThumbControlTypeId.0 == roles::CT_THUMB);
    assert!(UIA_DataGridControlTypeId.0 == roles::CT_DATAGRID);
    assert!(UIA_DataItemControlTypeId.0 == roles::CT_DATAITEM);
    assert!(UIA_DocumentControlTypeId.0 == roles::CT_DOCUMENT);
    assert!(UIA_SplitButtonControlTypeId.0 == roles::CT_SPLITBUTTON);
    assert!(UIA_WindowControlTypeId.0 == roles::CT_WINDOW);
    assert!(UIA_PaneControlTypeId.0 == roles::CT_PANE);
    assert!(UIA_HeaderControlTypeId.0 == roles::CT_HEADER);
    assert!(UIA_HeaderItemControlTypeId.0 == roles::CT_HEADERITEM);
    assert!(UIA_TableControlTypeId.0 == roles::CT_TABLE);
    assert!(UIA_TitleBarControlTypeId.0 == roles::CT_TITLEBAR);
    assert!(UIA_SeparatorControlTypeId.0 == roles::CT_SEPARATOR);
    assert!(UIA_SemanticZoomControlTypeId.0 == roles::CT_SEMANTICZOOM);
    assert!(UIA_AppBarControlTypeId.0 == roles::CT_APPBAR);
    assert!(HeadingLevel_None.0 == roles::HEADING_LEVEL_NONE);
    assert!(ExpandCollapseState_Collapsed.0 == roles::EXPAND_COLLAPSED);
    assert!(ExpandCollapseState_Expanded.0 == roles::EXPAND_EXPANDED);
    assert!(ExpandCollapseState_PartiallyExpanded.0 == roles::EXPAND_PARTIAL);
    assert!(ExpandCollapseState_LeafNode.0 == roles::EXPAND_LEAF);
};

/// Longest label kept per element, in characters.
const MAX_LABEL: usize = 160;
/// Longest value kept per element, in characters.
const MAX_VALUE: usize = 200;
/// Deepest nesting walked.
const MAX_DEPTH: u8 = 60;
/// Most pop-up windows (menus, drop-downs, owned dialogs) read besides the foreground window.
const MAX_POPUPS: usize = 4;
/// How long UI Automation waits for a provider before giving up on one call, in milliseconds.
const TRANSACTION_TIMEOUT_MS: u32 = 2000;
/// How long UI Automation waits to connect to a provider, in milliseconds.
const CONNECTION_TIMEOUT_MS: u32 = 1000;

/// Counters of one snapshot, for measuring where its time went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotStats {
    /// Elements looked at, kept or not.
    pub visited: u32,
    /// Calls that crossed into the application: tree fetches plus value reads.
    pub calls: u32,
    /// Of those, live value reads (one per non-password field with a value).
    pub value_reads: u32,
    /// Pop-up windows (menus, drop-downs) read besides the foreground window.
    pub popups: u32,
    /// False when the window's tree could not be read at all (elevated or unresponsive
    /// application) and the snapshot holds only the window itself.
    pub tree_read: bool,
}

/// Everything UI Automation needs, owned by the worker thread.
pub(crate) struct UiaState {
    uia: IUIAutomation,
    /// Element plus its children, control view, with every property the snapshot reads.
    req: IUIAutomationCacheRequest,
    /// Only IsPassword of one element, for the secure-input check.
    focus_req: IUIAutomationCacheRequest,
    true_cond: IUIAutomationCondition,
    ids: IdTable,
    /// Elements of the most recent snapshot, for `element_action`.
    live: HashMap<ElementId, IUIAutomationElement>,
    seq: u64,
}

/// An element waiting for its children to be read.
struct Pending {
    el: IUIAutomationElement,
    depth: u8,
    control_type: i32,
    label_hash: u64,
    /// True when the element came with its children already in the cache.
    children_cached: bool,
}

/// What one visit of an element decided.
struct Visit {
    control_type: i32,
    label_hash: u64,
    walk: bool,
}

struct Walk<'a> {
    opts: &'a SnapshotOpts,
    deadline: Instant,
    clip: Rect,
    out: Vec<Element>,
    focused: Option<ElementId>,
    truncated: bool,
    stats: SnapshotStats,
}

impl UiaState {
    /// Create the UI Automation client. Must run on the worker thread, after COM is up.
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: COM is initialised on this thread by the worker; every call below is a plain
        // COM method call on objects created here.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .map_err(|e| sys::os_err("create UI Automation", e))?;
            if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
                // A hung application must not hold the snapshot thread for the default 20 s.
                let _ = uia2.SetConnectionTimeout(CONNECTION_TIMEOUT_MS);
                let _ = uia2.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS);
            }
            let req = uia
                .CreateCacheRequest()
                .map_err(|e| sys::os_err("cache request", e))?;
            for prop in [
                UIA_RuntimeIdPropertyId,
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsKeyboardFocusablePropertyId,
                UIA_IsInvokePatternAvailablePropertyId,
                UIA_IsValuePatternAvailablePropertyId,
                UIA_IsTogglePatternAvailablePropertyId,
                UIA_IsExpandCollapsePatternAvailablePropertyId,
                UIA_IsSelectionItemPatternAvailablePropertyId,
                UIA_IsScrollPatternAvailablePropertyId,
                UIA_IsRangeValuePatternAvailablePropertyId,
                UIA_ValueIsReadOnlyPropertyId,
                UIA_ToggleToggleStatePropertyId,
                UIA_ExpandCollapseExpandCollapseStatePropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
                UIA_RangeValueValuePropertyId,
            ] {
                req.AddProperty(prop)
                    .map_err(|e| sys::os_err("cache request property", e))?;
            }
            // Not known to every Windows 10 build; headings are then simply reported as text.
            let _ = req.AddProperty(UIA_HeadingLevelPropertyId);
            // The value property (UIA_ValueValuePropertyId) is deliberately absent: with it the
            // text of password fields would be copied into this process.
            let control_view = uia
                .ControlViewCondition()
                .map_err(|e| sys::os_err("control view", e))?;
            req.SetTreeFilter(&control_view)
                .map_err(|e| sys::os_err("tree filter", e))?;
            req.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
                .map_err(|e| sys::os_err("tree scope", e))?;
            req.SetAutomationElementMode(AutomationElementMode_Full)
                .map_err(|e| sys::os_err("element mode", e))?;

            let focus_req = uia
                .CreateCacheRequest()
                .map_err(|e| sys::os_err("cache request", e))?;
            focus_req
                .AddProperty(UIA_IsPasswordPropertyId)
                .map_err(|e| sys::os_err("cache request property", e))?;
            focus_req
                .SetTreeScope(TreeScope_Element)
                .map_err(|e| sys::os_err("tree scope", e))?;

            let true_cond = uia
                .CreateTrueCondition()
                .map_err(|e| sys::os_err("true condition", e))?;
            Ok(Self {
                uia,
                req,
                focus_req,
                true_cond,
                ids: IdTable::new(),
                live: HashMap::new(),
                seq: 0,
            })
        }
    }

    /// The element with this id in the most recent snapshot.
    pub(crate) fn element(&self, id: ElementId) -> Option<IUIAutomationElement> {
        self.live.get(&id).cloned()
    }

    /// Whether the element with keyboard focus is a password field. `None` when it cannot be
    /// told (no focus, or the owning process does not answer).
    pub(crate) fn focused_is_password(&self) -> Option<bool> {
        // SAFETY: COM calls on objects owned by this thread.
        unsafe {
            let el = self.uia.GetFocusedElementBuildCache(&self.focus_req).ok()?;
            el.CachedIsPassword().ok().map(|b| b.as_bool())
        }
    }

    /// Read the foreground window. `deadline` is when the walk stops and returns what it has.
    pub(crate) fn snapshot(
        &mut self,
        opts: &SnapshotOpts,
        deadline: Instant,
    ) -> Result<(Snapshot, SnapshotStats)> {
        let started_us = clock::now_us();
        let hwnd =
            sys::foreground().ok_or_else(|| Error::NotFound("no foreground window".to_string()))?;
        let (pid, _) = sys::window_pid_tid(hwnd);
        let window = sys::window_title(hwnd);
        let window_rect = sys::window_frame(hwnd);
        let monitor = sys::monitor_of_window(hwnd).or_else(sys::primary_monitor);
        let (screen, scale) = match &monitor {
            Some(m) => (m.bounds, m.scale),
            None => (sys::virtual_desktop(), 1.0),
        };
        let mut app = sys::process_name(pid);
        if app.is_empty() || app.eq_ignore_ascii_case("ApplicationFrameHost") {
            // Store apps are hosted by a frame process whose name says nothing.
            app = window.clone();
        }

        self.seq += 1;
        self.ids.begin_snapshot();
        self.live.clear();

        let mut walk = Walk {
            opts,
            deadline,
            clip: sys::virtual_desktop(),
            out: Vec::with_capacity(opts.max_elements.min(512)),
            focused: None,
            truncated: false,
            stats: SnapshotStats::default(),
        };
        let mut queue: VecDeque<Pending> = VecDeque::new();

        // SAFETY: COM calls on objects owned by this thread.
        let root = unsafe { self.uia.ElementFromHandleBuildCache(hwnd, &self.req) };
        walk.stats.calls += 1;
        match root {
            Ok(root) => {
                walk.stats.tree_read = true;
                let visit = self.visit(&mut walk, &root, 0, 0, 0);
                let mut root_pending = None;
                if let Some(v) = visit {
                    if v.walk {
                        root_pending = Some(Pending {
                            el: root,
                            depth: 0,
                            control_type: v.control_type,
                            label_hash: v.label_hash,
                            children_cached: true,
                        });
                    }
                }
                // Open menus and drop-downs are separate top-level windows. They are small and
                // are what the user is looking at, so they are read before the window's body.
                for popup in sys::popups_of(hwnd, MAX_POPUPS) {
                    if walk.done() {
                        break;
                    }
                    walk.stats.calls += 1;
                    // SAFETY: as above.
                    let Ok(el) =
                        (unsafe { self.uia.ElementFromHandleBuildCache(popup, &self.req) })
                    else {
                        continue;
                    };
                    walk.stats.popups += 1;
                    if let Some(v) = self.visit(&mut walk, &el, 1, 0, 0) {
                        if v.walk {
                            queue.push_back(Pending {
                                el,
                                depth: 1,
                                control_type: v.control_type,
                                label_hash: v.label_hash,
                                children_cached: true,
                            });
                        }
                    }
                }
                queue.extend(root_pending);
            }
            Err(_) => {
                // An elevated or unresponsive window gives no tree. Report the window itself
                // from what the window manager knows, so the caller still has something.
                let id = self.ids.id_for(&[42, hwnd.0 as usize as i32]);
                walk.out.push(Element {
                    id,
                    role: Role::Window,
                    label: roles::clean_text(&window, MAX_LABEL),
                    value: None,
                    rect: window_rect,
                    flags: Flags::default(),
                    depth: 0,
                });
            }
        }

        while let Some(parent) = queue.pop_front() {
            if walk.done() {
                walk.truncated = true;
                break;
            }
            if !parent.children_cached {
                walk.stats.calls += 1;
            }
            let children = self.children(&parent);
            let depth = parent.depth.saturating_add(1);
            for child in children {
                if walk.done() {
                    walk.truncated = true;
                    break;
                }
                let Some(v) = self.visit(
                    &mut walk,
                    &child,
                    depth,
                    parent.control_type,
                    parent.label_hash,
                ) else {
                    continue;
                };
                if v.walk && depth < MAX_DEPTH {
                    queue.push_back(Pending {
                        el: child,
                        depth,
                        control_type: v.control_type,
                        label_hash: v.label_hash,
                        // Children read from a parent's cache carry no children of their own.
                        children_cached: !parent.children_cached,
                    });
                }
            }
        }

        let Walk {
            mut out,
            focused,
            truncated,
            stats,
            ..
        } = walk;
        reading_order(&mut out);
        let snapshot = Snapshot {
            seq: self.seq,
            ts_ms: clock::now_ms(),
            app,
            window,
            window_rect,
            screen,
            scale,
            cursor: sys::cursor_pos(),
            focused,
            elements: out,
            truncated,
            took_us: clock::now_us()
                .saturating_sub(started_us)
                .min(u32::MAX as u64) as u32,
        };
        Ok((snapshot, stats))
    }

    /// The children of an element in the control view, each with its properties cached.
    fn children(&self, parent: &Pending) -> Vec<IUIAutomationElement> {
        // SAFETY: COM calls on objects owned by this thread. A null array (no children) and a
        // vanished element both come back as errors and mean "no children".
        unsafe {
            let array = if parent.children_cached {
                parent.el.GetCachedChildren()
            } else {
                parent
                    .el
                    .FindAllBuildCache(TreeScope_Children, &self.true_cond, &self.req)
            };
            let Ok(array) = array else {
                return Vec::new();
            };
            let n = array.Length().unwrap_or(0).max(0);
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                if let Ok(el) = array.GetElement(i) {
                    out.push(el);
                }
            }
            out
        }
    }

    /// Look at one element: maybe add it to the snapshot, and say whether to walk below it.
    /// `None` means the element and everything below it is skipped.
    fn visit(
        &mut self,
        walk: &mut Walk<'_>,
        el: &IUIAutomationElement,
        depth: u8,
        parent_type: i32,
        parent_label_hash: u64,
    ) -> Option<Visit> {
        // SAFETY: every call reads the element's local cache; none crosses to the provider
        // except the value read below, which is skipped for password elements.
        unsafe {
            walk.stats.visited += 1;
            let control_type = el.CachedControlType().ok()?.0;
            let offscreen = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
            if depth > 0 && offscreen {
                // Scrolled out of view or hidden: nothing below it is on screen either.
                return None;
            }
            let rect = el
                .CachedBoundingRectangle()
                .map(|r| rect_ltrb(r.left, r.top, r.right, r.bottom))
                .unwrap_or_default();
            let on_screen = !intersect(&rect, &walk.clip).is_empty();

            let password = el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let has_value = cached_bool(el, UIA_IsValuePatternAvailablePropertyId);
            let value_read_only = has_value && cached_bool(el, UIA_ValueIsReadOnlyPropertyId);
            let has_expand = cached_bool(el, UIA_IsExpandCollapsePatternAvailablePropertyId);
            let expand_state = if has_expand {
                cached_i32(el, UIA_ExpandCollapseExpandCollapseStatePropertyId)
            } else {
                None
            };
            let hints = RoleHints {
                parent_type,
                depth,
                has_value,
                value_read_only,
                scrollable: cached_bool(el, UIA_IsScrollPatternAvailablePropertyId),
                heading_level: cached_i32(el, UIA_HeadingLevelPropertyId).unwrap_or(0),
            };
            let role = roles::role_for(control_type, &hints);
            let label = el
                .CachedName()
                .map(|b| roles::clean_text(&String::from_utf16_lossy(&b), MAX_LABEL))
                .unwrap_or_default();
            let label_hash = roles::label_hash(&label);
            let walk_below =
                roles::walk_children(control_type, expand_state, walk.opts.include_menu_bar);
            let visit = Visit {
                control_type,
                label_hash,
                walk: walk_below,
            };

            let is_text = matches!(role, Role::Text | Role::Heading | Role::Image);
            let mut keep = on_screen
                && roles::keep(role, control_type, label.is_empty(), has_value, depth)
                && (walk.opts.include_text || !is_text);
            if is_text && parent_label_hash == label_hash && depth > 0 {
                // A text child that only repeats its parent's name.
                keep = false;
            }
            if depth == 0 {
                keep = true;
            }
            if !keep {
                return Some(visit);
            }

            let enabled = el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let focused = el
                .CachedHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let mut flags = Flags::default();
            flags.set(Flags::DISABLED, !enabled);
            flags.set(Flags::FOCUSED, focused);
            flags.set(Flags::SECURE, password);
            let selected = cached_bool(el, UIA_IsSelectionItemPatternAvailablePropertyId)
                && cached_bool(el, UIA_SelectionItemIsSelectedPropertyId);
            let toggled_on = cached_bool(el, UIA_IsTogglePatternAvailablePropertyId)
                && cached_i32(el, UIA_ToggleToggleStatePropertyId) == Some(ToggleState_On.0);
            if role == Role::Radio {
                flags.set(Flags::CHECKED, selected || toggled_on);
            } else {
                flags.set(Flags::SELECTED, selected);
                flags.set(Flags::CHECKED, toggled_on);
            }
            flags.set(
                Flags::EXPANDED,
                matches!(
                    expand_state,
                    Some(roles::EXPAND_EXPANDED) | Some(roles::EXPAND_PARTIAL)
                ),
            );
            let editable = match role {
                Role::TextField | Role::TextArea => enabled && !(has_value && value_read_only),
                Role::ComboBox => enabled && has_value && !value_read_only,
                _ => false,
            };
            flags.set(Flags::EDITABLE, editable);

            let mut value = None;
            if !password {
                if cached_bool(el, UIA_IsRangeValuePatternAvailablePropertyId) {
                    value = cached_f64(el, UIA_RangeValueValuePropertyId)
                        .map(roles::format_number)
                        .filter(|s| !s.is_empty());
                }
                let wants_text = matches!(
                    role,
                    Role::TextField | Role::TextArea | Role::ComboBox | Role::WebArea | Role::Other
                );
                if value.is_none() && has_value && wants_text && Instant::now() < walk.deadline {
                    // The one live read: asked only of elements that are not password fields.
                    walk.stats.calls += 1;
                    walk.stats.value_reads += 1;
                    value = live_string(el, UIA_ValueValuePropertyId)
                        .map(|s| roles::clean_text(&s, MAX_VALUE))
                        .filter(|s| !s.is_empty());
                }
            }

            let id = self.ids.id_for(&runtime_id(el));
            if focused {
                walk.focused = Some(id);
            }
            walk.out.push(Element {
                id,
                role,
                label,
                value,
                rect,
                flags,
                depth,
            });
            self.live.insert(id, el.clone());
            Some(visit)
        }
    }
}

impl Walk<'_> {
    /// True when the element budget or the deadline is used up.
    fn done(&self) -> bool {
        self.out.len() >= self.opts.max_elements.max(1) || Instant::now() >= self.deadline
    }
}

/// A cached boolean property; false when it is missing or of another type.
unsafe fn cached_bool(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> bool {
    // SAFETY: reads the union member that `vt` names; a VT_BOOL variant owns nothing to free.
    unsafe {
        let Ok(v) = el.GetCachedPropertyValue(prop) else {
            return false;
        };
        let inner = &v.Anonymous.Anonymous;
        let out = inner.vt == VT_BOOL && inner.Anonymous.boolVal.0 != 0;
        clear(v);
        out
    }
}

/// A cached 32-bit integer property.
unsafe fn cached_i32(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<i32> {
    // SAFETY: reads the union member that `vt` names.
    unsafe {
        let v = el.GetCachedPropertyValue(prop).ok()?;
        let inner = &v.Anonymous.Anonymous;
        let out = if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal)
        } else {
            None
        };
        clear(v);
        out
    }
}

/// A cached floating-point property.
unsafe fn cached_f64(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<f64> {
    // SAFETY: reads the union member that `vt` names.
    unsafe {
        let v = el.GetCachedPropertyValue(prop).ok()?;
        let inner = &v.Anonymous.Anonymous;
        let out = if inner.vt == VT_R8 {
            Some(inner.Anonymous.dblVal)
        } else if inner.vt == VT_I4 {
            Some(inner.Anonymous.lVal as f64)
        } else {
            None
        };
        clear(v);
        out
    }
}

/// A string property asked of the provider now. Never call this for a password element.
unsafe fn live_string(el: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<String> {
    // SAFETY: reads the union member that `vt` names; the string is copied before the variant
    // is cleared.
    unsafe {
        let v = el.GetCurrentPropertyValueEx(prop, true).ok()?;
        let inner = &v.Anonymous.Anonymous;
        let out = if inner.vt == VT_BSTR {
            Some(String::from_utf16_lossy(&inner.Anonymous.bstrVal))
        } else {
            None
        };
        clear(v);
        out
    }
}

/// Free whatever a variant owns.
unsafe fn clear(mut v: VARIANT) {
    // SAFETY: `v` is a valid variant returned by UI Automation and is not used afterwards.
    unsafe {
        let _ = VariantClear(&mut v);
    }
}

/// The element's RuntimeId, empty when the provider gives none.
unsafe fn runtime_id(el: &IUIAutomationElement) -> Vec<i32> {
    // SAFETY: the SAFEARRAY is checked to be a one-dimensional array of 4-byte elements before
    // its data is read, and is freed exactly once (by VariantClear or SafeArrayDestroy).
    unsafe {
        if let Ok(v) = el.GetCachedPropertyValue(UIA_RuntimeIdPropertyId) {
            let inner = &v.Anonymous.Anonymous;
            let out = if inner.vt.0 == (VT_ARRAY.0 | VT_I4.0) {
                read_i32_array(inner.Anonymous.parray)
            } else {
                Vec::new()
            };
            clear(v);
            if !out.is_empty() {
                return out;
            }
        }
        let Ok(psa) = el.GetRuntimeId() else {
            return Vec::new();
        };
        let out = read_i32_array(psa);
        if !psa.is_null() {
            let _ = SafeArrayDestroy(psa);
        }
        out
    }
}

unsafe fn read_i32_array(psa: *const windows::Win32::System::Com::SAFEARRAY) -> Vec<i32> {
    // SAFETY: see `runtime_id`; the data pointer is only used between Access and Unaccess.
    unsafe {
        if psa.is_null() || SafeArrayGetDim(psa) != 1 || (*psa).cbElements != 4 {
            return Vec::new();
        }
        let (Ok(lo), Ok(hi)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) else {
            return Vec::new();
        };
        let n = (hi as i64 - lo as i64 + 1).clamp(0, 64) as usize;
        let mut out = Vec::new();
        let mut data = std::ptr::null_mut();
        if n > 0 && SafeArrayAccessData(psa, &mut data).is_ok() {
            if !data.is_null() {
                out.extend_from_slice(std::slice::from_raw_parts(data as *const i32, n));
            }
            let _ = SafeArrayUnaccessData(psa);
        }
        out
    }
}

/// Perform an accessibility action on an element. Runs on a short-lived thread of its own,
/// because Invoke on a button that opens a modal dialog does not return until the dialog
/// closes.
pub(crate) fn perform(el: &IUIAutomationElement, action: ElementAction) -> Result<()> {
    // SAFETY: COM calls on a free-threaded UI Automation object from a thread in the
    // multithreaded apartment. A pattern the element does not offer comes back as an error.
    unsafe {
        match action {
            ElementAction::Press => {
                if let Ok(p) =
                    el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                {
                    return p.Invoke().map_err(action_err);
                }
                if let Ok(p) =
                    el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                {
                    return p.Toggle().map_err(action_err);
                }
                if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                ) {
                    return p.Select().map_err(action_err);
                }
                if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                ) {
                    let state = p.CurrentExpandCollapseState().map_err(action_err)?;
                    return if state == ExpandCollapseState_Expanded {
                        p.Collapse().map_err(action_err)
                    } else {
                        p.Expand().map_err(action_err)
                    };
                }
                Err(Error::Unsupported("the element has no press action"))
            }
            ElementAction::Focus => el.SetFocus().map_err(action_err),
            ElementAction::ShowMenu => {
                if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                ) {
                    let state = p.CurrentExpandCollapseState().map_err(action_err)?;
                    if state == ExpandCollapseState_Expanded {
                        return Ok(());
                    }
                    if state != ExpandCollapseState_LeafNode {
                        return p.Expand().map_err(action_err);
                    }
                }
                match el.cast::<IUIAutomationElement3>() {
                    Ok(el3) => el3.ShowContextMenu().map_err(action_err),
                    Err(_) => Err(Error::Unsupported("the element has no menu")),
                }
            }
        }
    }
}

/// Map a UI Automation failure of an action to the shared error type. Failures that mean "this
/// element cannot do that" become `Unsupported`, so the caller falls back to synthetic input.
fn action_err(e: windows::core::Error) -> Error {
    const ELEMENT_NOT_ENABLED: u32 = 0x8004_0200;
    const ELEMENT_NOT_AVAILABLE: u32 = 0x8004_0201;
    const NO_CLICKABLE_POINT: u32 = 0x8004_0202;
    const INVALID_OPERATION: u32 = 0x8013_1509;
    const NOT_SUPPORTED: u32 = 0x8013_1515;
    const E_NOTIMPL: u32 = 0x8000_4001;
    const E_NOINTERFACE: u32 = 0x8000_4002;
    match e.code().0 as u32 {
        ELEMENT_NOT_AVAILABLE => Error::NotFound("the element is gone".to_string()),
        ELEMENT_NOT_ENABLED => Error::Unsupported("the element is disabled"),
        NO_CLICKABLE_POINT | INVALID_OPERATION | NOT_SUPPORTED | E_NOTIMPL | E_NOINTERFACE => {
            Error::Unsupported("the element does not offer this action")
        }
        _ => sys::os_err("element action", e),
    }
}
