//! A Phosphor glyph (`icons.rs`), as the C++ shell's `icon` element draws it.

use gpui::{
    App, Div, IntoElement, ParentElement as _, RenderOnce, Rgba, SharedString, Stateful, Window,
    prelude::*, px,
};

/// `name` at `size` in `color`, in a box its size. With no name, the box
/// alone holds its place.
#[derive(IntoElement)]
pub struct Icon {
    base: Stateful<Div>,
    name: Option<SharedString>,
    variant: SharedString,
    size: f32,
    color: Rgba,
}

impl Icon {
    pub fn new(base: Stateful<Div>, name: Option<impl Into<SharedString>>, size: f32, color: Rgba) -> Self {
        Self { base, name: name.map(Into::into), variant: SharedString::default(), size, color }
    }

    /// Its weight (`fill`, `bold`); regular unless said.
    pub fn variant(mut self, variant: impl Into<SharedString>) -> Self {
        self.variant = variant.into();
        self
    }
}

impl RenderOnce for Icon {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (size, color, variant) = (self.size, self.color, self.variant);
        self.base
            .size(px(size))
            .flex_none()
            .when_some(self.name, |e, name| e.child(crate::icons::icon(&name, &variant, size, color)))
    }
}
