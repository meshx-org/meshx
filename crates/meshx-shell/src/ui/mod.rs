//! The shell's widgets as gpui components (`RenderOnce`), as Zed's `ui`
//! crate and nsh's are. They know nothing of yel: `yel.rs` reads a node and
//! hands a component what it says.
//!
//! - A widget draws its look, then a yel node's own style goes over it, so
//!   the app's word wins: the C++ shell's `YelRenderer::DrawUnder`. The style
//!   comes as an [`Over`], built from `yel::Restyle`, which owns what it
//!   needs.
//! - A widget with state of its own (an open list, a showing hint) keeps it
//!   in its element state (`Window::use_keyed_state`), not in the app's
//!   view. Changing it draws again only the view it's in (a region).
//! - State that must outlive the element (a tree's open rows, a field's
//!   text) is its owner's, handed in with a callback that changes it.
//! - A popup is built by a function the component calls while it's open.
//! - Each takes children (`ParentElement`), after its own.

mod avatar;
mod badge;
mod breadcrumb;
mod button;
mod button_group;
mod chip;
mod description_list;
pub(crate) mod dialog;
mod empty_state;
mod form_field;
mod icon;
mod list;
pub(crate) mod mac_menu;
mod menu;
mod nav;
mod notice;
mod placeholder;
mod plot;
pub(crate) mod popover;
mod radio_group;
mod scroll_lane;
pub(crate) mod select;
mod separator;
mod settings_list;
mod spinner;
mod table;
mod tabs;
mod text_field;
mod toggle;
mod tooltip;
mod tree;

pub use avatar::Avatar;
pub use badge::{Badge, Kbd, StatusBadge, badge_colors};
pub use breadcrumb::Breadcrumb;
pub use button::{Button, Square, variant_ink};
pub use button_group::ButtonGroup;
pub use chip::Chip;
pub use description_list::{Description, DescriptionList};
pub use dialog::{Dialog, Sheet};
pub use empty_state::EmptyState;
pub use form_field::FormField;
pub use icon::Icon;
pub use list::{List, ListRow};
pub use menu::{ActionMenu, Menu, MenuItem};
pub use nav::{NavItem, NavLink, NavSection, NavSwitcher, NavTree};
pub use notice::{Alert, InlineMessage};
pub use placeholder::Placeholder;
pub use plot::{Mark, Plot, PlotInk, Scale, Tick};
pub use popover::{Align, Dismiss, PanelContent, Popover, PopupAt, Trigger, open_panel, panel};
pub use radio_group::{Radio, RadioGroup};
pub use scroll_lane::ScrollLane;
pub use select::{Choice, Select};
pub use separator::{Separator, Swatch};
pub use settings_list::{SettingsGroup, SettingsRow};
pub use spinner::Spinner;
pub use table::{Column, Table, TableRow};
pub use tabs::{Tab, Tabs};
pub use text_field::TextField;
pub use toggle::Toggle;
pub use tooltip::{Tooltip, tooltip_bubble};
pub use tree::{Tree, TreeEntry, TreeRow};

use gpui::{Div, Stateful};

/// What goes over a component's look, last: a yel node's own style.
pub type Over = Box<dyn FnOnce(Stateful<Div>) -> Stateful<Div>>;

/// `el` with `over` on it, if there is one.
fn put_over(el: Stateful<Div>, over: Option<Over>) -> Stateful<Div> {
    match over {
        Some(over) => over(el),
        None => el,
    }
}

/// A component's `over`: what every one takes.
macro_rules! takes_over {
    ($component:ty) => {
        impl $component {
            /// What goes over its look, last.
            pub fn over(
                mut self,
                over: impl FnOnce(gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> + 'static,
            ) -> Self {
                self.over = Some(Box::new(over));
                self
            }
        }
    };
}
use takes_over;

/// A component's `over` and children.
macro_rules! takes_over_and_children {
    ($component:ty) => {
        $crate::ui::takes_over!($component);

        impl gpui::ParentElement for $component {
            fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
                self.children.extend(elements);
            }
        }
    };
}
use takes_over_and_children;

/// What a press does.
pub type OnClick = Box<dyn Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App)>;
