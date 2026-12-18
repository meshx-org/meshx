//! A text field the user edits (`yel_renderer.cc`'s Input and Textarea).

use gpui::{
    App, Div, ElementId, Entity, FontWeight, IntoElement, KeyUpEvent, ParentElement as _,
    RenderOnce, SharedString, Stateful, Window, prelude::*, px,
};
use gpui_elements::editable_text::{EditableTextState, text_area, text_input};
use tokens::Traits;

use super::{Over, put_over, takes_over};
use crate::yel::{Commit, Ink, faded};

/// gpui's editable text on the field tokens: the input surface at 30% (a
/// textarea's the layer in light), a textarea at least 64px tall. A `title`
/// is a document's title typed where it's shown: no border or fill, 30px
/// semibold. Its text is `state`'s, which its owner keeps; a press anywhere
/// in the box focuses it, Enter in one line does `on_commit`. Disabled, it's
/// at 60% and takes nothing.
#[derive(IntoElement)]
pub struct TextField {
    key: ElementId,
    base: Stateful<Div>,
    traits: Traits,
    multiline: bool,
    title: bool,
    disabled: bool,
    readonly: bool,
    state: Option<Entity<EditableTextState>>,
    label: SharedString,
    placeholder: SharedString,
    on_key_up: Option<Box<dyn Fn(&KeyUpEvent, &mut App)>>,
    on_commit: Option<Box<dyn Fn(&mut App)>>,
    over: Option<Over>,
}

impl TextField {
    /// `key` is its editable text's id.
    pub fn new(key: impl Into<ElementId>, base: Stateful<Div>, traits: Traits, multiline: bool) -> Self {
        Self {
            key: key.into(),
            base,
            traits,
            multiline,
            title: false,
            disabled: false,
            readonly: false,
            state: None,
            label: SharedString::default(),
            placeholder: SharedString::default(),
            on_key_up: None,
            on_commit: None,
            over: None,
        }
    }

    /// A one-line document title.
    pub fn title(mut self, title: bool) -> Self {
        self.title = title && !self.multiline;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    /// Its text, caret and selection. Without it, the box alone.
    pub fn state(mut self, state: Option<Entity<EditableTextState>>) -> Self {
        self.state = state;
        self
    }

    /// Its name for a screen reader.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// A key let go in it, ahead of the field's own bindings.
    pub fn on_key_up(mut self, on_key_up: impl Fn(&KeyUpEvent, &mut App) + 'static) -> Self {
        self.on_key_up = Some(Box::new(on_key_up));
        self
    }

    /// Enter, in one line.
    pub fn on_commit(mut self, on_commit: impl Fn(&mut App) + 'static) -> Self {
        self.on_commit = Some(Box::new(on_commit));
        self
    }
}

takes_over!(TextField);

impl RenderOnce for TextField {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let ink = Ink(&self.traits);
        let (multiline, title, disabled) = (self.multiline, self.title, self.disabled);
        let pad = tokens::find_adaptive("field.padding")
            .map(|t| t.resolve(ink.0).items(ink.0))
            .unwrap_or_default();
        let (pad_y, pad_x) = if multiline {
            (8., 12.)
        } else if title {
            (0., 0.)
        } else {
            (
                pad.first().and_then(|v| v.px(ink.0)).unwrap_or(4.),
                pad.get(1).and_then(|v| v.px(ink.0)).unwrap_or(8.),
            )
        };
        let surface = if multiline && !ink.0.is_dark() {
            ink.color("bg.layer")
        } else {
            faded(ink.color("bg.input"), 0.3)
        };
        let (size, leading) = if title {
            (30., 36.)
        } else {
            (ink.px("field.text-size", 14.), ink.px("field.line-height", 21.))
        };
        let fg = ink.color("fg.default");
        let placeholder = ink.color(if title { "fg.faint" } else { "fg.muted" });
        let el = self
            .base
            .w_full()
            .flex_none()
            .px(px(pad_x))
            .py(px(pad_y))
            // One line, centred: its leading is taller than the box inside.
            .when(!multiline, |e| {
                e.h(px(if title { 40. } else { ink.px("field.height", 28.) })).flex().items_center()
            })
            .when(multiline, |e| e.min_h(px(64.)))
            .rounded(px(if title { 6. } else { ink.px("field.radius", 8.) }))
            .when(!title, |e| e.bg(surface).border_1().border_color(ink.color("border.input")))
            .overflow_hidden();
        let Some(state) = self.state else {
            return put_over(el, self.over);
        };
        let focus = gpui::Focusable::focus_handle(state.read(cx), cx);
        let edit = if multiline { text_area(self.key) } else { text_input(self.key) };
        let edit = edit
            .state(state.downgrade())
            .track_focus(&focus.clone().tab_stop(!disabled))
            .aria_label(self.label)
            .placeholder(self.placeholder)
            .placeholder_color(placeholder)
            .caret_color(gpui::rgb_to_hsla(fg))
            .selection_color(gpui::rgb_to_hsla(faded(ink.color("color.accent"), 0.3)))
            .accepts_input(!disabled && !self.readonly)
            .caret_blink_interval_500ms()
            .w_full()
            .text_color(fg)
            .text_size(px(size))
            .line_height(px(leading))
            .when(title, |e| e.font_weight(FontWeight::SEMIBOLD))
            .when(multiline, |e| e.whitespace_normal())
            .when(!multiline, |e| e.whitespace_nowrap().overflow_x_scroll());
        let el = el
            .when_some(self.on_key_up, |e, on_key_up| {
                e.capture_key_up(move |event: &KeyUpEvent, _, cx| on_key_up(event, cx))
            })
            .cursor_text()
            .when(!disabled, |e| {
                e.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| focus.focus(window, cx))
            })
            .when(!multiline, |e| {
                let on_commit = self.on_commit;
                e.key_context("YelField").on_action(move |_: &Commit, _, cx| {
                    if let Some(on_commit) = &on_commit {
                        on_commit(cx);
                    }
                })
            })
            .child(edit);
        let el = put_over(el, self.over);
        if disabled { el.opacity(0.6) } else { el }
    }
}
