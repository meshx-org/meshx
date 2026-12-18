//! An app's region as a gpui view: its pane, what the app draws in it, and
//! the pane's scrollbar.
//!
//! The shell places a region cached (`Entity::cached`), so a frame that
//! doesn't touch it replays its last one instead of building it again.
//! gpui draws it again when:
//! - the app notifies (a field's text changing is the app's too), or the
//!   region does itself (hover, a scroll in it, a widget's state in it);
//! - its bounds change (the window is resized);
//! - the shell's look changes ([`Look`] is a global it observes);
//! - the window is refreshed (assistive technology comes or goes).

use std::rc::Rc;

use gpui::{
    Axis, Context, Entity, Global, IntoElement, ParentElement as _, Render, Role, Styled as _,
    Window, div, prelude::*, px, relative,
};
use tokens::Traits;

use crate::scrollbar::{Scroll, Scrollbar};
use crate::yel::{AppView, Draw, Ink};

/// The shell's look, as regions read it.
#[derive(Clone, Copy)]
pub struct Look(pub Traits);

impl Global for Look {}

pub struct Region {
    app: Entity<AppView>,
    /// The app's region it draws (`main`, `app-detail`).
    name: &'static str,
    /// Its pane's id.
    id: &'static str,
    role: Option<Role>,
    scroll: Rc<Scroll>,
    /// How tall the bar's second row over it is (`app-toolbar` on the Mac):
    /// its page starts below that too.
    subbar: Rc<std::cell::Cell<f32>>,
}

impl Region {
    pub fn new(
        app: Entity<AppView>,
        name: &'static str,
        id: &'static str,
        role: Option<Role>,
        scroll: Rc<Scroll>,
        subbar: Rc<std::cell::Cell<f32>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // What it draws is the app's: drawn again when the app changes. (gpui
        // draws a cached view again for its own notifications, not for those
        // of what it reads.)
        cx.observe(&app, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Look>(|_, cx| cx.notify()).detach();
        Self { app, name, id, role, scroll, subbar }
    }
}

impl Render for Region {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let traits = cx.global::<Look>().0;
        let draw = Draw::new(&self.app, &traits, cx)
            .culling((!window.is_a11y_active()).then(|| window.viewport_size()));
        let ink = Ink(&traits).color("fg.default");
        let text = tokens::adaptive::r#type::COPY_16.px(&traits).unwrap_or(16.);
        // The pane scrolls, as the C++ shell's does. The app's page is at
        // least as tall as the pane and grows with what it holds: gpui sizes
        // a scroll box by its children, not by what overflows them, so a page
        // that's `h: full` grows here rather than overflowing. It grows in a
        // column rather than by `min-height`, so its height is one a `h: full`
        // in it resolves against (a board's lane, as `app_area.cc`'s
        // `app-main` gives it). Its base is `yel_renderer.cc`'s: 16px text on
        // 1.5, the browser's default.
        // Under a bar that's over it, the page starts below the bar and
        // scrolls up under it (`PaneUnder`'s `toolbar.pane-inset`), and so
        // does the scrollbar; under its second row too.
        let under = tokens::adaptive::toolbar::PANE_INSET.px(&traits).unwrap_or(0.);
        let under = if under > 0. { under + self.subbar.get() } else { under };
        let pane = div()
            .id(self.id)
            .size_full()
            .flex()
            .flex_col()
            .pt(px(under))
            .overflow_y_scroll()
            .track_scroll(&self.scroll.handle);
        let pane = match self.role {
            Some(role) => pane.role(role),
            None => pane,
        };
        pane.child(
            div()
                .flex()
                .flex_col()
                .flex_grow(1.)
                .flex_shrink_0()
                .text_size(px(text))
                .line_height(relative(1.5))
                .children(draw.region(self.name)),
        )
        .child(Scrollbar::new(self.scroll.clone(), Axis::Vertical, ink).start_at(under))
    }
}
