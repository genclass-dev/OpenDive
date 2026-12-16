// Maps UI Automation control types to the core's small role vocabulary, and decides which
// elements are worth a line in the snapshot.
// Invariants: pure (no OS calls) so it is unit-tested on any host; the numeric control type ids
// are the documented UIA constants and are compared against the `windows` crate's constants at
// compile time in `uia.rs`.

use opendive_core::types::Role;

pub const CT_BUTTON: i32 = 50000;
pub const CT_CALENDAR: i32 = 50001;
pub const CT_CHECKBOX: i32 = 50002;
pub const CT_COMBOBOX: i32 = 50003;
pub const CT_EDIT: i32 = 50004;
pub const CT_HYPERLINK: i32 = 50005;
pub const CT_IMAGE: i32 = 50006;
pub const CT_LISTITEM: i32 = 50007;
pub const CT_LIST: i32 = 50008;
pub const CT_MENU: i32 = 50009;
pub const CT_MENUBAR: i32 = 50010;
pub const CT_MENUITEM: i32 = 50011;
pub const CT_PROGRESSBAR: i32 = 50012;
pub const CT_RADIOBUTTON: i32 = 50013;
pub const CT_SCROLLBAR: i32 = 50014;
pub const CT_SLIDER: i32 = 50015;
pub const CT_SPINNER: i32 = 50016;
pub const CT_STATUSBAR: i32 = 50017;
pub const CT_TAB: i32 = 50018;
pub const CT_TABITEM: i32 = 50019;
pub const CT_TEXT: i32 = 50020;
pub const CT_TOOLBAR: i32 = 50021;
pub const CT_TOOLTIP: i32 = 50022;
pub const CT_TREE: i32 = 50023;
pub const CT_TREEITEM: i32 = 50024;
pub const CT_CUSTOM: i32 = 50025;
pub const CT_GROUP: i32 = 50026;
pub const CT_THUMB: i32 = 50027;
pub const CT_DATAGRID: i32 = 50028;
pub const CT_DATAITEM: i32 = 50029;
pub const CT_DOCUMENT: i32 = 50030;
pub const CT_SPLITBUTTON: i32 = 50031;
pub const CT_WINDOW: i32 = 50032;
pub const CT_PANE: i32 = 50033;
pub const CT_HEADER: i32 = 50034;
pub const CT_HEADERITEM: i32 = 50035;
pub const CT_TABLE: i32 = 50036;
pub const CT_TITLEBAR: i32 = 50037;
pub const CT_SEPARATOR: i32 = 50038;
pub const CT_SEMANTICZOOM: i32 = 50039;
pub const CT_APPBAR: i32 = 50040;

/// UIA `HeadingLevel_None`; `HeadingLevel1` to `HeadingLevel9` follow it.
pub const HEADING_LEVEL_NONE: i32 = 80050;

/// What the role decision needs to know about an element besides its control type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoleHints {
    /// Control type of the parent element, 0 when unknown.
    pub parent_type: i32,
    /// Nesting depth below the foreground window (the window itself is 0).
    pub depth: u8,
    /// The element offers the Value pattern.
    pub has_value: bool,
    /// The Value pattern says the value cannot be edited.
    pub value_read_only: bool,
    /// The element offers the Scroll pattern.
    pub scrollable: bool,
    /// UIA heading level property, `HEADING_LEVEL_NONE` or 0 when it is not a heading.
    pub heading_level: i32,
}

/// The core role for a UIA control type.
pub fn role_for(control_type: i32, h: &RoleHints) -> Role {
    match control_type {
        CT_BUTTON | CT_SPLITBUTTON => Role::Button,
        CT_HYPERLINK => Role::Link,
        CT_EDIT => Role::TextField,
        // A document whose value is a read-only string is a browser page (the value is its
        // address); any other document is an editing surface (Notepad, Word, a rich edit box).
        CT_DOCUMENT => {
            if h.has_value && h.value_read_only {
                Role::WebArea
            } else {
                Role::TextArea
            }
        }
        CT_CHECKBOX => Role::CheckBox,
        CT_RADIOBUTTON => Role::Radio,
        CT_MENU | CT_MENUBAR => Role::Menu,
        CT_MENUITEM => {
            if h.parent_type == CT_MENUBAR {
                Role::MenuBarItem
            } else {
                Role::MenuItem
            }
        }
        CT_TABITEM => Role::Tab,
        CT_COMBOBOX => Role::ComboBox,
        CT_SLIDER | CT_SPINNER => Role::Slider,
        CT_LIST | CT_TREE | CT_DATAGRID | CT_TABLE => Role::List,
        CT_LISTITEM | CT_TREEITEM | CT_DATAITEM => Role::Row,
        CT_HEADERITEM => Role::Cell,
        CT_IMAGE => Role::Image,
        CT_TEXT => {
            if is_heading(h.heading_level) {
                Role::Heading
            } else {
                Role::Text
            }
        }
        CT_WINDOW => {
            if h.depth == 0 {
                Role::Window
            } else {
                Role::Dialog
            }
        }
        CT_TOOLBAR | CT_APPBAR => Role::Toolbar,
        CT_PANE => {
            if h.scrollable {
                Role::ScrollArea
            } else {
                Role::Group
            }
        }
        CT_GROUP | CT_TAB | CT_HEADER | CT_TITLEBAR | CT_STATUSBAR | CT_CALENDAR
        | CT_SEMANTICZOOM => {
            if is_heading(h.heading_level) {
                Role::Heading
            } else {
                Role::Group
            }
        }
        _ => Role::Other,
    }
}

fn is_heading(level: i32) -> bool {
    level > HEADING_LEVEL_NONE && level <= HEADING_LEVEL_NONE + 9
}

/// Whether an element with this role earns a line in the snapshot. Containers and decorations
/// with no name tell the model nothing; their children are still walked.
pub fn keep(role: Role, control_type: i32, label_empty: bool, has_value: bool, depth: u8) -> bool {
    if depth == 0 {
        return true;
    }
    match control_type {
        // Pure decoration or scroll machinery: never worth a line.
        CT_SCROLLBAR | CT_THUMB | CT_SEPARATOR | CT_TOOLTIP | CT_TITLEBAR => return false,
        _ => {}
    }
    if role.interactive() {
        return true;
    }
    match role {
        Role::Text | Role::Heading | Role::Image => !label_empty,
        Role::Dialog | Role::WebArea | Role::Menu => true,
        Role::Window | Role::Toolbar | Role::Group | Role::ScrollArea | Role::List => !label_empty,
        Role::Other => !label_empty || has_value,
        _ => true,
    }
}

/// Whether the children of an element of this control type are skipped entirely.
pub fn skip_subtree(control_type: i32, include_menu_bar: bool) -> bool {
    match control_type {
        CT_SCROLLBAR | CT_TOOLTIP => true,
        CT_MENUBAR => !include_menu_bar,
        _ => false,
    }
}

/// Whether an element of this control type is treated as having no children worth walking:
/// its own name already says everything the model needs.
pub fn is_leaf(control_type: i32) -> bool {
    matches!(
        control_type,
        CT_TEXT
            | CT_IMAGE
            | CT_SEPARATOR
            | CT_THUMB
            | CT_SCROLLBAR
            | CT_TOOLTIP
            | CT_BUTTON
            | CT_CHECKBOX
            | CT_RADIOBUTTON
            | CT_HYPERLINK
            | CT_EDIT
            | CT_SLIDER
            | CT_SPINNER
            | CT_PROGRESSBAR
    )
}

/// UIA `ExpandCollapseState_Collapsed`.
pub const EXPAND_COLLAPSED: i32 = 0;
/// UIA `ExpandCollapseState_Expanded`.
pub const EXPAND_EXPANDED: i32 = 1;
/// UIA `ExpandCollapseState_PartiallyExpanded`.
pub const EXPAND_PARTIAL: i32 = 2;
/// UIA `ExpandCollapseState_LeafNode`.
pub const EXPAND_LEAF: i32 = 3;

/// Whether the children of an element are walked, given its control type and, when it offers
/// the ExpandCollapse pattern, its state. Collapsed menus, combo boxes and tree nodes hide
/// their children, so walking them would list things that are not on screen.
pub fn walk_children(control_type: i32, expand_state: Option<i32>, include_menu_bar: bool) -> bool {
    if is_leaf(control_type) || skip_subtree(control_type, include_menu_bar) {
        return false;
    }
    !matches!(expand_state, Some(EXPAND_COLLAPSED) | Some(EXPAND_LEAF))
}

/// A name or value made safe for one line of screen text: control characters and line breaks
/// become spaces, runs of white space collapse, and the result is cut to `max_chars`
/// characters (with a trailing ellipsis when something was cut).
pub fn clean_text(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    let mut cut = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            pending_space = !out.is_empty();
            continue;
        }
        let needed = 1 + pending_space as usize;
        if count + needed > max_chars {
            cut = true;
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
        count += needed;
    }
    if cut {
        out.push('\u{2026}');
    }
    out
}

/// A slider or progress value as short text: whole numbers without a fraction, others with at
/// most two decimals.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A cheap hash of a label, used to notice a text child that only repeats its parent's name.
pub fn label_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h() -> RoleHints {
        RoleHints {
            depth: 2,
            ..RoleHints::default()
        }
    }

    #[test]
    fn common_controls_map_to_their_roles() {
        assert_eq!(role_for(CT_BUTTON, &h()), Role::Button);
        assert_eq!(role_for(CT_SPLITBUTTON, &h()), Role::Button);
        assert_eq!(role_for(CT_HYPERLINK, &h()), Role::Link);
        assert_eq!(role_for(CT_EDIT, &h()), Role::TextField);
        assert_eq!(role_for(CT_CHECKBOX, &h()), Role::CheckBox);
        assert_eq!(role_for(CT_RADIOBUTTON, &h()), Role::Radio);
        assert_eq!(role_for(CT_TABITEM, &h()), Role::Tab);
        assert_eq!(role_for(CT_COMBOBOX, &h()), Role::ComboBox);
        assert_eq!(role_for(CT_SLIDER, &h()), Role::Slider);
        assert_eq!(role_for(CT_LIST, &h()), Role::List);
        assert_eq!(role_for(CT_TREEITEM, &h()), Role::Row);
        assert_eq!(role_for(CT_HEADERITEM, &h()), Role::Cell);
        assert_eq!(role_for(CT_IMAGE, &h()), Role::Image);
        assert_eq!(role_for(CT_TOOLBAR, &h()), Role::Toolbar);
        assert_eq!(role_for(CT_THUMB, &h()), Role::Other);
        assert_eq!(role_for(12345, &h()), Role::Other);
    }

    #[test]
    fn menu_items_under_a_menu_bar_are_menu_bar_items() {
        let bar = RoleHints {
            parent_type: CT_MENUBAR,
            ..h()
        };
        assert_eq!(role_for(CT_MENUITEM, &bar), Role::MenuBarItem);
        let menu = RoleHints {
            parent_type: CT_MENU,
            ..h()
        };
        assert_eq!(role_for(CT_MENUITEM, &menu), Role::MenuItem);
    }

    #[test]
    fn documents_split_into_web_pages_and_editors() {
        let page = RoleHints {
            has_value: true,
            value_read_only: true,
            ..h()
        };
        assert_eq!(role_for(CT_DOCUMENT, &page), Role::WebArea);
        let editor = RoleHints {
            has_value: true,
            value_read_only: false,
            ..h()
        };
        assert_eq!(role_for(CT_DOCUMENT, &editor), Role::TextArea);
        assert_eq!(role_for(CT_DOCUMENT, &h()), Role::TextArea);
    }

    #[test]
    fn top_window_is_a_window_and_nested_ones_are_dialogs() {
        let top = RoleHints {
            depth: 0,
            ..RoleHints::default()
        };
        assert_eq!(role_for(CT_WINDOW, &top), Role::Window);
        assert_eq!(role_for(CT_WINDOW, &h()), Role::Dialog);
    }

    #[test]
    fn heading_level_turns_text_into_a_heading() {
        let h2 = RoleHints {
            heading_level: HEADING_LEVEL_NONE + 2,
            ..h()
        };
        assert_eq!(role_for(CT_TEXT, &h2), Role::Heading);
        let none = RoleHints {
            heading_level: HEADING_LEVEL_NONE,
            ..h()
        };
        assert_eq!(role_for(CT_TEXT, &none), Role::Text);
        assert_eq!(role_for(CT_TEXT, &h()), Role::Text);
    }

    #[test]
    fn scrollable_panes_are_scroll_areas() {
        let s = RoleHints {
            scrollable: true,
            ..h()
        };
        assert_eq!(role_for(CT_PANE, &s), Role::ScrollArea);
        assert_eq!(role_for(CT_PANE, &h()), Role::Group);
    }

    #[test]
    fn unnamed_containers_are_dropped_but_controls_are_kept() {
        assert!(!keep(Role::Group, CT_PANE, true, false, 3));
        assert!(keep(Role::Group, CT_PANE, false, false, 3));
        assert!(keep(Role::Button, CT_BUTTON, true, false, 3));
        assert!(!keep(Role::Text, CT_TEXT, true, false, 3));
        assert!(!keep(Role::Other, CT_SCROLLBAR, false, false, 3));
        assert!(keep(Role::Other, CT_PROGRESSBAR, true, true, 3));
        assert!(keep(Role::Group, CT_PANE, true, false, 0));
    }

    #[test]
    fn menu_bar_subtree_follows_the_option() {
        assert!(skip_subtree(CT_MENUBAR, false));
        assert!(!skip_subtree(CT_MENUBAR, true));
        assert!(skip_subtree(CT_SCROLLBAR, true));
        assert!(!skip_subtree(CT_LIST, true));
    }

    #[test]
    fn collapsed_things_and_leaves_are_not_walked() {
        assert!(!walk_children(CT_BUTTON, None, true));
        assert!(!walk_children(CT_EDIT, None, true));
        assert!(walk_children(CT_PANE, None, true));
        assert!(walk_children(CT_COMBOBOX, None, true));
        assert!(!walk_children(CT_COMBOBOX, Some(EXPAND_COLLAPSED), true));
        assert!(walk_children(CT_COMBOBOX, Some(EXPAND_EXPANDED), true));
        assert!(walk_children(CT_TREEITEM, Some(EXPAND_PARTIAL), true));
        assert!(!walk_children(CT_TREEITEM, Some(EXPAND_LEAF), true));
        assert!(!walk_children(CT_MENUBAR, None, false));
        assert!(walk_children(CT_MENUBAR, None, true));
    }

    #[test]
    fn clean_text_flattens_white_space_and_cuts_long_text() {
        assert_eq!(clean_text("  Save\r\n  as\t file  ", 100), "Save as file");
        assert_eq!(clean_text("", 10), "");
        assert_eq!(clean_text("\n\n", 10), "");
        assert_eq!(clean_text("abcdefghij", 10), "abcdefghij");
        assert_eq!(clean_text("abcdefghijk", 10), "abcdefghij\u{2026}");
        assert_eq!(clean_text("ab cd ef", 5), "ab cd\u{2026}");
        // Counts characters, not bytes.
        assert_eq!(clean_text("日本語のテキスト", 3), "日本語\u{2026}");
        assert_eq!(clean_text("a\u{0}b", 10), "a b");
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!(format_number(50.0), "50");
        assert_eq!(format_number(-3.0), "-3");
        assert_eq!(format_number(0.5), "0.5");
        assert_eq!(format_number(33.333), "33.33");
        assert_eq!(format_number(f64::NAN), "");
    }

    #[test]
    fn label_hash_tells_labels_apart() {
        assert_eq!(label_hash("OK"), label_hash("OK"));
        assert_ne!(label_hash("OK"), label_hash("Cancel"));
        assert_ne!(label_hash(""), label_hash(" "));
    }
}
