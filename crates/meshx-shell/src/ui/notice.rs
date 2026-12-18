//! Notices: an Alert's block, an InlineMessage's status line.

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement as _, RenderOnce, SharedString,
    Stateful, Window, div, prelude::*, px, rgba,
};
use tokens::Traits;

use super::{Over, badge_colors, put_over, takes_over_and_children};
use crate::yel::Ink;

/// A block notice (`components/alert.cc`): `rounded-lg px-4 py-3
/// text-copy-14`, a bold 16px icon 12px before its copy, a medium title over
/// its children at 80%. default on `bg-secondary`; info, success, warning and
/// error in Badge's soft blue, green, orange and rose.
#[derive(IntoElement)]
pub struct Alert {
    base: Stateful<Div>,
    traits: Traits,
    variant: SharedString,
    icon: Option<SharedString>,
    title: SharedString,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Alert {
    pub fn new(
        base: Stateful<Div>,
        traits: Traits,
        variant: impl Into<SharedString>,
        icon: Option<impl Into<SharedString>>,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            base,
            traits,
            variant: variant.into(),
            icon: icon.map(Into::into).filter(|i: &SharedString| !i.is_empty()),
            title: title.into(),
            children: Vec::new(),
            over: None,
        }
    }
}

takes_over_and_children!(Alert);

impl RenderOnce for Alert {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (bg, color, _) = match self.variant.as_ref() {
            "info" => badge_colors(&ink, "blue"),
            "success" => badge_colors(&ink, "green"),
            "warning" => badge_colors(&ink, "orange"),
            "error" => badge_colors(&ink, "rose"),
            _ => (ink.color("bg.secondary"), ink.color("fg.default"), rgba(0)),
        };
        let mut el = ink
            .type_role(self.base, "copy-14")
            .flex()
            .flex_row()
            .items_start()
            .flex_none()
            .px(px(16.))
            .py(px(12.))
            .rounded(px(8.))
            .bg(bg)
            .text_color(color)
            .when(self.icon.is_some(), |e| e.gap(px(12.)));
        el.style().align_self = Some(gpui::AlignSelf::Stretch);
        let title = self.title;
        let el = el
            .when_some(self.icon, |e, icon| {
                e.child(div().mt(px(2.)).flex_none().child(crate::icons::icon(&icon, "bold", 16., color)))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_grow(1.)
                    .flex_shrink(1.)
                    .min_w_0()
                    .gap(px(2.))
                    .when(!title.is_empty(), |e| {
                        e.child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .letter_spacing(px(-0.025 * ink.px("type.copy-14", 14.)))
                                .min_h(px(16.))
                                .whitespace_nowrap()
                                .child(title),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(px(4.))
                            .opacity(0.8)
                            .children(self.children),
                    ),
            );
        put_over(el, self.over)
    }
}

/// A status line (`components/inline_message.cc`): an icon and its text in
/// the status's text tone. `small`: 12px copy and a 14px filled icon.
#[derive(IntoElement)]
pub struct InlineMessage {
    base: Stateful<Div>,
    traits: Traits,
    variant: SharedString,
    icon: Option<SharedString>,
    small: bool,
    text: SharedString,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl InlineMessage {
    pub fn new(
        base: Stateful<Div>,
        traits: Traits,
        variant: impl Into<SharedString>,
        icon: Option<impl Into<SharedString>>,
        small: bool,
        text: impl Into<SharedString>,
    ) -> Self {
        Self {
            base,
            traits,
            variant: variant.into(),
            icon: icon.map(Into::into).filter(|i: &SharedString| !i.is_empty()),
            small,
            text: text.into(),
            children: Vec::new(),
            over: None,
        }
    }
}

takes_over_and_children!(InlineMessage);

impl RenderOnce for InlineMessage {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (glyph, tone) = match self.variant.as_ref() {
            "critical" => ("x-circle", "fg.danger"),
            "success" => ("check-circle", "fg.success"),
            "unavailable" => ("warning-circle", "fg.muted"),
            _ => ("warning", "fg.warning"),
        };
        let small = self.small;
        let tone = ink.color(tone);
        let text = ink.type_role(
            div().id("text").child(self.text),
            if small { "copy-12" } else { "label-14" },
        );
        let el = self
            .base
            .flex()
            .flex_row()
            .items_center()
            .gap(px(if small { 4. } else { 6. }))
            .text_color(tone)
            .child(crate::icons::icon(
                self.icon.as_deref().unwrap_or(glyph),
                if small { "fill" } else { "bold" },
                if small { 14. } else { 16. },
                tone,
            ))
            .child(text)
            .children(self.children);
        put_over(el, self.over)
    }
}
