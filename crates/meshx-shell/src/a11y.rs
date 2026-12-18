//! What assistive technology is told (AccessKit, through gpui-ce: AT-SPI on
//! Linux, AX on a Mac, UIA on Windows). gpui reports an element only when
//! it has both an id and a role, and AccessKit names a control only from its
//! own label, never from the text inside it: so each control here gets a
//! role and a name, and the text inside a named control stays out of the
//! tree, as a browser's does.
//!
//! A yel app's nodes say what they are as the web's do: a `role` and
//! `aria-*` attributes, else what their component is (`Button`,
//! `NavLink`, …). [`role_for`] maps both.
//!
//! Keyboard focus moves as a browser's does: Tab and Shift+Tab step through
//! the controls in the order they're drawn ([`Reachable::reachable`] makes
//! one a stop, with a ring while the keyboard put focus there), and Enter or
//! Space presses the focused one (gpui clicks a focused element on either).
//!
//! `MESHX_A11Y_DUMP=<file>` builds the tree with no screen reader connected
//! and writes it there as JSON after each frame that changes it, for tests.

use gpui::{App, KeyBinding, Role, Rgba, StatefulInteractiveElement, Styled, px};

gpui::actions!(shell, [FocusNext, FocusPrev]);

/// Tab and Shift+Tab, everywhere, text fields too (whose own Tab would type
/// a tab, as no field in a form should).
pub fn bind_keys(cx: &mut App) {
    let field = Some(gpui_elements::editable_text::actions::DEFAULT_INPUT_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("tab", FocusNext, field),
        KeyBinding::new("shift-tab", FocusPrev, field),
    ]);
}

/// A control the keyboard reaches.
pub trait Reachable: StatefulInteractiveElement + Sized {
    /// A Tab stop, ringed in `ring` (`border.focus-ring`) while the keyboard
    /// has focus on it, as the web's `:focus-visible` outline.
    fn reachable(self, ring: Rgba) -> Self {
        self.focusable()
            .tab_stop(true)
            .focus_visible_style(move |style| style.ring(px(2.)).ring_color(ring))
    }
}

impl<E: StatefulInteractiveElement> Reachable for E {}

/// The focus ring's colour (`border.focus-ring`).
pub fn ring(t: &tokens::Traits) -> Rgba {
    crate::yel::paint(tokens::colors::border::FOCUS_RING.resolve(t))
}

/// Whether a control of `role` takes keyboard focus, as the web's buttons,
/// links and form controls do.
pub fn takes_focus(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::TreeItem
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::ComboBox
    )
}

/// An ARIA role's AccessKit one.
pub fn aria_role(role: &str) -> Option<Role> {
    Some(match role {
        "alert" => Role::Alert,
        "alertdialog" => Role::AlertDialog,
        "article" => Role::Article,
        "banner" => Role::Banner,
        "button" => Role::Button,
        "cell" => Role::Cell,
        "checkbox" => Role::CheckBox,
        "columnheader" => Role::ColumnHeader,
        "combobox" => Role::ComboBox,
        "complementary" => Role::Complementary,
        "contentinfo" => Role::ContentInfo,
        "dialog" => Role::Dialog,
        "document" => Role::Document,
        "feed" => Role::Feed,
        "figure" => Role::Figure,
        "form" => Role::Form,
        "grid" => Role::Grid,
        "gridcell" => Role::GridCell,
        "group" => Role::Group,
        "heading" => Role::Heading,
        "img" | "image" => Role::Image,
        "link" => Role::Link,
        "list" => Role::List,
        "listbox" => Role::ListBox,
        "listitem" => Role::ListItem,
        "log" => Role::Log,
        "main" => Role::Main,
        "menu" => Role::Menu,
        "menubar" => Role::MenuBar,
        "menuitem" => Role::MenuItem,
        "menuitemcheckbox" => Role::MenuItemCheckBox,
        "menuitemradio" => Role::MenuItemRadio,
        "meter" => Role::Meter,
        "navigation" => Role::Navigation,
        "note" => Role::Note,
        "option" => Role::ListBoxOption,
        "paragraph" => Role::Paragraph,
        "progressbar" => Role::ProgressIndicator,
        "radio" => Role::RadioButton,
        "radiogroup" => Role::RadioGroup,
        "region" => Role::Region,
        "row" => Role::Row,
        "rowgroup" => Role::RowGroup,
        "rowheader" => Role::RowHeader,
        "scrollbar" => Role::ScrollBar,
        "search" => Role::Search,
        "searchbox" => Role::SearchInput,
        "separator" => Role::Splitter,
        "slider" => Role::Slider,
        "spinbutton" => Role::SpinButton,
        "status" => Role::Status,
        "switch" => Role::Switch,
        "tab" => Role::Tab,
        "table" => Role::Table,
        "tablist" => Role::TabList,
        "tabpanel" => Role::TabPanel,
        "textbox" => Role::TextInput,
        "timer" => Role::Timer,
        "toolbar" => Role::Toolbar,
        "tooltip" => Role::Tooltip,
        "tree" => Role::Tree,
        "treegrid" => Role::TreeGrid,
        "treeitem" => Role::TreeItem,
        _ => return None,
    })
}

/// A node's role: its `role`, else its component's; none for a box that's
/// only layout (`presentation` and `none` say so too).
pub fn role_for(tag: &str, role: Option<&str>) -> Option<Role> {
    if let Some(role) = role {
        if matches!(role, "presentation" | "none") {
            return None;
        }
        if let Some(role) = aria_role(role) {
            return Some(role);
        }
    }
    Some(match tag {
        "Button" => Role::Button,
        // A menu's button: what it says names it; its menu is drawn apart.
        "Menu" => Role::Button,
        "Tab" => Role::Tab,
        "NavLink" => Role::Link,
        "NavSection" | "Breadcrumb" => Role::Navigation,
        "NavTree" | "Tree" => Role::Tree,
        "List" => Role::List,
        "Item" => Role::ListItem,
        "Tabs" => Role::TabList,
        "Select" => Role::ComboBox,
        "Input" => Role::TextInput,
        "Textarea" => Role::MultilineTextInput,
        "Switch" => Role::Switch,
        "Checkbox" => Role::CheckBox,
        "RadioGroup" => Role::RadioGroup,
        "Table" => Role::Table,
        "Spinner" => Role::ProgressIndicator,
        "Avatar" => Role::Image,
        "Alert" => Role::Alert,
        "InlineMessage" => Role::Status,
        "Separator" => Role::Splitter,
        "p" => Role::Paragraph,
        "section" => Role::Section,
        _ => return None,
    })
}

/// Whether a control of `role` is named by the text inside it (the web's
/// "name from content"): that text is its label, not nodes of its own.
pub fn named_by_content(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::TreeItem
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::Heading
            | Role::Cell
            | Role::GridCell
            | Role::ColumnHeader
            | Role::RowHeader
            | Role::Tooltip
            | Role::ComboBox
    )
}

/// Where `MESHX_A11Y_DUMP` asks for the tree, if it does.
pub fn dump_path() -> Option<std::path::PathBuf> {
    std::env::var_os("MESHX_A11Y_DUMP").map(std::path::PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_wins_over_the_component_and_none_hides_it() {
        assert_eq!(role_for("Box", Some("navigation")), Some(Role::Navigation));
        assert_eq!(role_for("Button", Some("tab")), Some(Role::Tab));
        assert_eq!(role_for("Button", None), Some(Role::Button));
        assert_eq!(role_for("Button", Some("presentation")), None);
        assert_eq!(role_for("Box", None), None);
        assert_eq!(role_for("Box", Some("made-up")), None);
        assert!(named_by_content(Role::Button));
        assert!(!named_by_content(Role::List));
    }
}
