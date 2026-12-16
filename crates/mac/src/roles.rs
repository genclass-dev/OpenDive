// Maps accessibility roles and subroles to the core's small `Role` vocabulary, and says how the
// tree walk treats each raw role (whether to descend, whether it clips its children).
// Invariants: pure functions over strings, no OS calls; an unknown role maps to `Role::Other`
// and is walked like a plain container.

use opendive_core::types::Role;

/// Map an AX role, its subrole and its parent's AX role to a core role.
pub fn map_role(role: &str, subrole: &str, parent_role: &str) -> Role {
    match role {
        "AXButton" | "AXMenuButton" | "AXDisclosureTriangle" | "AXColorWell" | "AXDockItem" => {
            match subrole {
                "AXTabButton" => Role::Tab,
                "AXToggle" | "AXSwitch" => Role::CheckBox,
                _ => Role::Button,
            }
        }
        "AXPopUpButton" | "AXComboBox" => Role::ComboBox,
        "AXLink" => Role::Link,
        "AXTextField" | "AXDateField" | "AXTimeField" | "AXSearchField" => Role::TextField,
        "AXTextArea" => Role::TextArea,
        "AXCheckBox" | "AXSwitch" | "AXToggle" => Role::CheckBox,
        "AXRadioButton" => {
            if subrole == "AXTabButton" || parent_role == "AXTabGroup" {
                Role::Tab
            } else {
                Role::Radio
            }
        }
        "AXTab" => Role::Tab,
        "AXMenu" => Role::Menu,
        "AXMenuItem" => Role::MenuItem,
        "AXMenuBarItem" => Role::MenuBarItem,
        "AXSlider" | "AXIncrementor" => Role::Slider,
        "AXList" | "AXTable" | "AXOutline" | "AXBrowser" | "AXGrid" | "AXContentList" => Role::List,
        "AXRow" => Role::Row,
        "AXCell" => Role::Cell,
        "AXImage" => Role::Image,
        "AXStaticText" => Role::Text,
        "AXHeading" => Role::Heading,
        "AXWindow" => match subrole {
            "AXDialog" | "AXSystemDialog" | "AXFloatingWindow" | "AXSystemFloatingWindow" => {
                Role::Dialog
            }
            _ => Role::Window,
        },
        "AXSheet" | "AXPopover" | "AXDrawer" => Role::Dialog,
        "AXToolbar" => Role::Toolbar,
        "AXGroup" | "AXSplitGroup" | "AXRadioGroup" | "AXTabGroup" | "AXLayoutArea"
        | "AXMenuBar" => {
            match subrole {
                // Web dialogs (role=dialog, role=alertdialog) arrive as groups with these subroles.
                "AXApplicationDialog" | "AXApplicationAlertDialog" => Role::Dialog,
                _ => Role::Group,
            }
        }
        "AXScrollArea" => Role::ScrollArea,
        "AXWebArea" => Role::WebArea,
        _ => Role::Other,
    }
}

/// True for secure (password) fields, whose value must never be read.
pub fn is_secure(role: &str, subrole: &str) -> bool {
    subrole == "AXSecureTextField" || role == "AXSecureTextField"
}

/// Raw roles whose children are never walked: they are leaves for our purposes, or their
/// children repeat content reachable another way (a table's columns repeat its rows' cells).
pub fn never_descend(role: &str) -> bool {
    matches!(
        role,
        "AXStaticText"
            | "AXImage"
            | "AXTextField"
            | "AXSearchField"
            | "AXDateField"
            | "AXTimeField"
            | "AXSlider"
            | "AXIncrementor"
            | "AXScrollBar"
            | "AXColumn"
            | "AXPopUpButton"
            | "AXComboBox"
            | "AXMenuButton"
            | "AXValueIndicator"
            | "AXProgressIndicator"
            | "AXBusyIndicator"
            | "AXLevelIndicator"
            | "AXRelevanceIndicator"
            | "AXColorWell"
            | "AXRuler"
            | "AXSplitter"
            | "AXGrowArea"
            | "AXHandle"
            | "AXMenuBar"
    )
}

/// Elements that are one target: when they already have a label their children are not
/// walked, and when they do not, the text of their children becomes the label.
pub fn absorbs_text(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::Tab
            | Role::MenuItem
            | Role::MenuBarItem
            | Role::CheckBox
            | Role::Radio
            | Role::Row
            | Role::Cell
            | Role::Heading
    )
}

/// Absorbing controls that are still walked when they have a label, because they commonly hold
/// other controls (a table row holds fields, buttons and disclosure triangles).
pub fn descend_when_labelled(role: Role) -> bool {
    matches!(role, Role::Row | Role::Cell | Role::Heading)
}

/// Raw roles whose own frame clips what is visible of their children. A window is not one of
/// them: a full-screen window's toolbar and a sheet's edges lie outside the frame it reports.
pub fn clips_children(role: &str) -> bool {
    matches!(
        role,
        "AXScrollArea" | "AXTable" | "AXOutline" | "AXList" | "AXBrowser" | "AXWebArea"
    )
}

/// Roles whose value attribute is worth one more read (never asked for secure fields).
pub fn wants_value(role: Role, ax_role: &str) -> bool {
    matches!(
        role,
        Role::Text
            | Role::TextField
            | Role::TextArea
            | Role::ComboBox
            | Role::Slider
            | Role::CheckBox
            | Role::Radio
            | Role::Tab
    ) || ax_role == "AXDisclosureTriangle"
        || matches!(ax_role, "AXProgressIndicator" | "AXLevelIndicator")
}

/// A fallback name for the unlabelled window buttons, which only carry a subrole.
pub fn subrole_label(subrole: &str) -> Option<&'static str> {
    Some(match subrole {
        "AXCloseButton" => "close",
        "AXMinimizeButton" => "minimize",
        "AXZoomButton" => "zoom",
        "AXFullScreenButton" => "full screen",
        "AXToolbarButton" => "toolbar",
        "AXSearchField" => "search",
        "AXIncrementArrow" => "increment",
        "AXDecrementArrow" => "decrement",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_and_variants() {
        assert_eq!(map_role("AXButton", "", ""), Role::Button);
        assert_eq!(
            map_role("AXButton", "AXCloseButton", "AXWindow"),
            Role::Button
        );
        assert_eq!(map_role("AXMenuButton", "", ""), Role::Button);
        assert_eq!(map_role("AXDisclosureTriangle", "", "AXRow"), Role::Button);
        assert_eq!(map_role("AXButton", "AXTabButton", ""), Role::Tab);
        assert_eq!(map_role("AXButton", "AXToggle", ""), Role::CheckBox);
        assert_eq!(map_role("AXPopUpButton", "", ""), Role::ComboBox);
        assert_eq!(map_role("AXComboBox", "", ""), Role::ComboBox);
    }

    #[test]
    fn text_inputs() {
        assert_eq!(map_role("AXTextField", "", ""), Role::TextField);
        assert_eq!(
            map_role("AXTextField", "AXSecureTextField", ""),
            Role::TextField
        );
        assert_eq!(
            map_role("AXTextField", "AXSearchField", ""),
            Role::TextField
        );
        assert_eq!(map_role("AXTextArea", "", ""), Role::TextArea);
        assert!(is_secure("AXTextField", "AXSecureTextField"));
        assert!(!is_secure("AXTextField", "AXSearchField"));
        assert!(!is_secure("AXTextField", ""));
    }

    #[test]
    fn radio_becomes_tab_inside_a_tab_group() {
        assert_eq!(map_role("AXRadioButton", "", "AXRadioGroup"), Role::Radio);
        assert_eq!(map_role("AXRadioButton", "", "AXTabGroup"), Role::Tab);
        assert_eq!(
            map_role("AXRadioButton", "AXTabButton", "AXGroup"),
            Role::Tab
        );
    }

    #[test]
    fn menus() {
        assert_eq!(map_role("AXMenu", "", ""), Role::Menu);
        assert_eq!(map_role("AXMenuItem", "", "AXMenu"), Role::MenuItem);
        assert_eq!(
            map_role("AXMenuBarItem", "", "AXMenuBar"),
            Role::MenuBarItem
        );
        assert_eq!(map_role("AXMenuBar", "", ""), Role::Group);
    }

    #[test]
    fn containers_and_windows() {
        assert_eq!(map_role("AXWindow", "AXStandardWindow", ""), Role::Window);
        assert_eq!(map_role("AXWindow", "AXDialog", ""), Role::Dialog);
        assert_eq!(map_role("AXSheet", "", "AXWindow"), Role::Dialog);
        assert_eq!(map_role("AXPopover", "", ""), Role::Dialog);
        assert_eq!(map_role("AXGroup", "AXApplicationDialog", ""), Role::Dialog);
        assert_eq!(map_role("AXGroup", "", ""), Role::Group);
        assert_eq!(map_role("AXToolbar", "", ""), Role::Toolbar);
        assert_eq!(map_role("AXScrollArea", "", ""), Role::ScrollArea);
        assert_eq!(map_role("AXWebArea", "", ""), Role::WebArea);
        for r in ["AXList", "AXTable", "AXOutline", "AXBrowser", "AXGrid"] {
            assert_eq!(map_role(r, "", ""), Role::List, "{r}");
        }
        assert_eq!(map_role("AXRow", "AXOutlineRow", "AXOutline"), Role::Row);
        assert_eq!(map_role("AXCell", "", "AXRow"), Role::Cell);
    }

    #[test]
    fn text_images_and_unknowns() {
        assert_eq!(map_role("AXStaticText", "", ""), Role::Text);
        assert_eq!(map_role("AXHeading", "", ""), Role::Heading);
        assert_eq!(map_role("AXImage", "", ""), Role::Image);
        assert_eq!(map_role("AXLink", "", ""), Role::Link);
        assert_eq!(map_role("AXSlider", "", ""), Role::Slider);
        assert_eq!(map_role("AXCheckBox", "", ""), Role::CheckBox);
        assert_eq!(map_role("AXScrollBar", "", ""), Role::Other);
        assert_eq!(map_role("AXSomethingNew", "", ""), Role::Other);
        assert_eq!(map_role("", "", ""), Role::Other);
    }

    #[test]
    fn walk_rules() {
        assert!(never_descend("AXStaticText"));
        assert!(never_descend("AXColumn"));
        assert!(never_descend("AXScrollBar"));
        assert!(!never_descend("AXGroup"));
        assert!(!never_descend("AXTextArea"));
        assert!(absorbs_text(Role::Button));
        assert!(absorbs_text(Role::Row));
        assert!(!absorbs_text(Role::Group));
        assert!(descend_when_labelled(Role::Row));
        assert!(!descend_when_labelled(Role::Button));
        assert!(clips_children("AXScrollArea"));
        assert!(!clips_children("AXGroup"));
        assert!(!clips_children("AXWindow"));
        assert!(wants_value(Role::Text, "AXStaticText"));
        assert!(wants_value(Role::Button, "AXDisclosureTriangle"));
        assert!(!wants_value(Role::Button, "AXButton"));
        assert_eq!(subrole_label("AXCloseButton"), Some("close"));
        assert_eq!(subrole_label("AXStandardWindow"), None);
    }
}
