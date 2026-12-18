//! Settings, as the C++ shell has it (`app/window/settings_dialog.cc`,
//! `app/window/settings_appearance.cc`, `components/dialog.cc`'s ROW
//! layout): a dialog over a scrim, 920 by 608 at most, with a rail of the
//! shell's sections (then "Apps", and About at its foot with the version),
//! and a pane: a bar with back and forward and the section's title, over
//! the section. Appearance picks light, dark or the system's, and which
//! scheme each of light and dark is; the shell takes it at once.

use crate::a11y::Reachable;
use gpui::{
    AnimationExt, AnyElement, BoxShadow, ClickEvent, Context, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Rgba, SharedString, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder, px, relative,
};
use tokens::{Color, Theme, Traits, adaptive, colors};

use crate::Shell;
use crate::ui::dialog::{edge, raised};
use crate::icons;
use crate::yel::paint;

/// The shell's sections, in the rail's order (`DefaultSettingsSections`).
const SECTIONS: &[(&str, &str, &str)] = &[
    ("general", "General", "sliders-horizontal"),
    ("appearance", "Appearance", "circle-half"),
    ("language", "Language & Region", "translate"),
    ("shortcuts", "Shortcuts", "keyboard"),
    ("notifications", "Notifications", "notification"),
];
const ABOUT: (&str, &str, &str) = ("about", "About", "info");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Light, dark, or whichever the system is in (`ThemeMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
    System,
}

/// What Appearance holds (`AppearancePreferences`): the mode, and the
/// scheme each of light and dark uses.
#[derive(Clone, Copy, Debug)]
pub struct Prefs {
    pub mode: Mode,
    pub light: Theme,
    pub dark: Theme,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { mode: Mode::System, light: Theme::Light, dark: Theme::Dark }
    }
}

impl Prefs {
    /// Where a theme was asked for (`MESHX_THEME`): its mode, it as that
    /// mode's scheme.
    pub fn from_theme(theme: Theme) -> Self {
        let mut prefs = Self::default();
        if tokens::THEME_IS_DARK[theme as usize] {
            prefs.mode = Mode::Dark;
            prefs.dark = theme;
        } else {
            prefs.mode = Mode::Light;
            prefs.light = theme;
        }
        prefs
    }

    /// As the shell's settings keep it (`appearance.mode`, `.light`,
    /// `.dark`); what's missing or unknown is the default's.
    pub fn load(store: &runtime::settings::Scope) -> Self {
        let mut prefs = Self::default();
        let text = |key: &str| store.get(key).and_then(|v| v.as_text().map(str::to_string));
        prefs.mode = match text("appearance.mode").as_deref() {
            Some("light") => Mode::Light,
            Some("dark") => Mode::Dark,
            _ => Mode::System,
        };
        let theme = |key: &str, dark: bool| {
            text(key)
                .and_then(|name| tokens::find_theme(&name))
                .filter(|theme| tokens::THEME_IS_DARK[*theme as usize] == dark)
        };
        prefs.light = theme("appearance.light", false).unwrap_or(prefs.light);
        prefs.dark = theme("appearance.dark", true).unwrap_or(prefs.dark);
        prefs
    }

    fn save(&self, store: &runtime::settings::Scope) {
        use runtime::settings::Value::Text;
        let mode = match self.mode {
            Mode::Light => "light",
            Mode::Dark => "dark",
            Mode::System => "system",
        };
        store.set("appearance.mode", Text(mode.into()));
        store.set("appearance.light", Text(tokens::THEME_NAMES[self.light as usize].into()));
        store.set("appearance.dark", Text(tokens::THEME_NAMES[self.dark as usize].into()));
    }

    pub fn effective(&self, system_dark: bool) -> Theme {
        match self.mode {
            Mode::Light => self.light,
            Mode::Dark => self.dark,
            Mode::System if system_dark => self.dark,
            Mode::System => self.light,
        }
    }
}

/// Whether the system's in dark mode. The C++ shell's `SystemPrefersDark`
/// says yes on Linux, which has no one answer to ask.
pub fn system_dark() -> bool {
    true
}

const LIGHT_SCHEMES: &[(Theme, &str, &str)] = &[
    (Theme::Light, "Light", "The default"),
    (Theme::LightMoss, "Moss", "Warm stone paper, green accent"),
    (Theme::LightSolarized, "Solarized", "Schoonover's low-glare palette"),
    (Theme::LightHighContrast, "Light high contrast", "Stronger text and hairlines"),
];
const DARK_SCHEMES: &[(Theme, &str, &str)] = &[
    (Theme::Dark, "Dark", "The default"),
    (Theme::DarkDimmed, "Dark dimmed", "Softer, never pure black"),
    (Theme::DarkMoss, "Moss", "Green-tinted surfaces, green accent"),
    (Theme::DarkSolarized, "Solarized", "Schoonover's low-glare palette"),
    (Theme::DarkDjango, "Django", "Deep green ground, dark only"),
    (Theme::DarkHighContrast, "Dark high contrast", "Stronger text and hairlines"),
];

/// The dialog's state.
pub struct Settings {
    pub open: bool,
    /// The sections shown, for back and forward, and where in them it is.
    visited: Vec<&'static str>,
    cursor: usize,
    advanced: bool,
    pub prefs: Prefs,
    /// Where they're kept: the shell's scope of the device's settings, the
    /// store apps' `meshx:settings` is in.
    store: runtime::settings::Scope,
    pub(crate) focus: FocusHandle,
}

impl Settings {
    pub fn new(prefs: Prefs, store: runtime::settings::Scope, cx: &mut Context<Shell>) -> Self {
        Self {
            open: false,
            visited: vec![SECTIONS[0].0],
            cursor: 0,
            advanced: false,
            prefs,
            store,
            focus: cx.focus_handle(),
        }
    }

    fn current(&self) -> &'static str {
        self.visited[self.cursor]
    }

    fn section(&self) -> (&'static str, &'static str, &'static str) {
        let id = self.current();
        SECTIONS.iter().copied().find(|s| s.0 == id).unwrap_or(ABOUT)
    }
}

impl Shell {
    /// Opens it on General, its history fresh (`SettingsDialog::Open`).
    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher_open = false;
        self.picker_closed();
        let s = &mut self.settings;
        s.open = true;
        s.visited = vec![SECTIONS[0].0];
        s.cursor = 0;
        s.advanced = false;
        window.focus(&s.focus, cx);
        // Over everything the page has: Escape closes it first.
        let (still, shut) = (cx.weak_entity(), cx.weak_entity());
        crate::layers::opened(
            cx,
            ("settings", 0),
            crate::layers::Tier::Shell,
            move |cx| still.upgrade().is_some_and(|shell| shell.read(cx).settings.open),
            move |_, cx| {
                let _ = shut.update(cx, |shell, cx| shell.close_settings(cx));
            },
        );
        cx.notify();
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings.open = false;
        cx.notify();
    }

    fn show_section(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let s = &mut self.settings;
        if s.current() == id {
            return;
        }
        s.visited.truncate(s.cursor + 1);
        s.visited.push(id);
        s.cursor = s.visited.len() - 1;
        s.advanced = false;
        cx.notify();
    }

    fn history(&mut self, by: isize, cx: &mut Context<Self>) {
        let s = &mut self.settings;
        let to = s.cursor as isize + by;
        if to < 0 || to as usize >= s.visited.len() {
            return;
        }
        s.cursor = to as usize;
        s.advanced = false;
        cx.notify();
    }

    /// The shell in the theme Appearance makes (`ShellUi::ApplyTheme`).
    fn set_prefs(&mut self, prefs: Prefs, cx: &mut Context<Self>) {
        self.settings.prefs = prefs;
        prefs.save(&self.settings.store);
        self.traits.theme = prefs.effective(system_dark());
        cx.set_global(crate::region::Look(self.traits));
        log::info!("theme: {:?} ({:?})", self.traits.theme, prefs.mode);
        cx.notify();
    }

    /// The dialog's layer, over everything, while it's open.
    pub(crate) fn settings_layer(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.settings.open {
            return None;
        }
        // The dialog is the shell's, in the shell's accent, whatever app is
        // open.
        let t = Traits { accent: 0, ..self.traits };
        let inactive = if window.is_window_active() { 0. } else { 1. };
        let look = Look { t: &t, inactive };
        let d = |token: &tokens::LengthToken, fallback: f32| look.len(token, fallback);
        let inset = d(&adaptive::dialog::INSET, 10.);
        let radius = adaptive::dialog::RADIUS
            .items(&t)
            .first()
            .and_then(|v| v.px(&t))
            .unwrap_or(16.);
        let hairline = look.faded(&colors::fg::DEFAULT, 0.16);

        let panel = div()
            .id("settings")
            .role(gpui::Role::Dialog)
            .aria_modal(true)
            .aria_label("Settings")
            .relative()
            .w(px(920.))
            .h(px(608.))
            .max_w_full()
            .flex_shrink(1.)
            .min_h_0()
            .flex()
            .flex_row()
            .rounded(px(radius))
            .bg(paint(adaptive::dialog::FILL.color(&t)))
            .text_color(look.color(&colors::fg::DEFAULT))
            .overflow_hidden()
            .shadow(raised(&t))
            .occlude()
            .child(self.settings_rail(&look, inset, radius, hairline, cx))
            .child(self.settings_pane(&look, inset, radius, hairline, cx))
            .child(close_button(&look, cx))
            .child(edge(&t, radius));

        let margin = d(&adaptive::dialog::MARGIN, 16.);
        let row_margin = d(&adaptive::dialog::ROW_MARGIN, 40.);
        Some(
            div()
                .id("settings-layer")
                .absolute()
                .inset_0()
                .track_focus(&self.settings.focus)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .py(px(row_margin))
                .px(px(margin))
                .child(
                    div()
                        .id("settings-scrim")
                        .absolute()
                        .inset_0()
                        .bg(paint(adaptive::dialog::DIM.color(&t)))
                        .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.close_settings(cx))),
                )
                .child(panel)
                .with_animation(
                    "settings-in",
                    gpui::Animation::new(std::time::Duration::from_millis(150)).with_easing(gpui::ease_out_quint()),
                    |layer, delta| layer.opacity(delta),
                )
                .into_any_element(),
        )
    }

    /// The rail (`AddDialogRail`): the sections, a rule, "Apps", and About
    /// at its foot.
    fn settings_rail(&self, look: &Look, inset: f32, radius: f32, hairline: Rgba, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.current();
        let rows = SECTIONS.iter().map(|&(id, label, icon)| {
            look.rail_row(id, label, icon, current == id)
                .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| shell.show_section(id, cx)))
                .into_any_element()
        });
        let list = div()
            .id("settings-sections")
            .role(gpui::Role::List)
            .aria_label("Settings")
            .flex_none()
            .flex()
            .flex_col()
            .pt_0()
            .px(px(inset))
            .pb(px(8.))
            .children(rows);
        let apps = div().flex_none().flex().flex_col().px(px(inset)).pb(px(8.)).child(
            div().px(px(4.)).py(px(12.)).mb(px(-4.)).child(
                div()
                    .id("settings-apps")
                    .role(gpui::Role::Heading)
                    .aria_level(2)
                    .aria_label("Apps")
                    .text_size(px(12.))
                    .line_height(px(16.2))
                    .text_color(look.color(&colors::fg::MUTED))
                    .child("APPS"),
            ),
        );

        // About: a small ghost button (secondary while its pane shows), the
        // full width, its name in regular weight, the version as a badge.
        let about = current == ABOUT.0;
        let t = look.t;
        let pad = look.sides(&adaptive::button::PADDING_SM)[1];
        let secondary = look.color(&colors::button::SECONDARY_BG);
        let hover = look.color(&colors::bg::MUTED_ON_LAYER);
        let badge = div()
            .ml_auto()
            .h(px(14.))
            .px(px(6.))
            .rounded_full()
            .flex()
            .items_center()
            .bg(look.palette("gray-500", 0.26))
            .text_color(look.palette(if t.is_dark() { "gray-100" } else { "gray-900" }, 1.))
            .text_size(px(10.))
            .font_weight(gpui::FontWeight(500.))
            .line_height(px(14.))
            .child(VERSION);
        let about = div()
            .id("settings-about")
            .role(gpui::Role::Button)
            .reachable(crate::a11y::ring(look.t))
            .aria_label(format!("About, version {VERSION}"))
            .aria_selected(about)
            .w_full()
            .h(px(look.len(&adaptive::nav_item::HEIGHT, 28.)))
            .px(px(pad))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(look.len(&adaptive::nav_item::RADIUS, 6.)))
            .text_size(px(look.len(&adaptive::button::SIZE_SM, 14.)))
            .line_height(px(14.))
            .when(about, |b| b.bg(secondary))
            .hover_style(move |b| b.bg(if about { secondary } else { hover }))
            .child(icons::icon(ABOUT.2, "", 16., look.color(&colors::fg::DEFAULT)))
            .child(
                div()
                    .text_color(look.color(if about { &colors::fg::DEFAULT } else { &colors::fg::MUTED }))
                    .child(ABOUT.1),
            )
            .child(badge)
            .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.show_section(ABOUT.0, cx)));

        div()
            .w(px(216.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .py(px(inset))
            // Round as the panel: gpui's overflow doesn't clip a child's
            // fill to its parent's corners.
            .rounded_tl(px(radius))
            .rounded_bl(px(radius))
            .bg(look.color(&colors::bg::DEFAULT))
            .border_r_1()
            .border_color(hairline)
            .child(
                div()
                    .id("settings-rail")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(list)
                    .child(div().h(px(1.)).flex_none().bg(look.color(&colors::border::DEFAULT)))
                    .child(apps),
            )
            .child(div().h(px(29.)).flex_none().px(px(inset)).flex().items_center().child(about))
            .into_any_element()
    }

    /// The pane (`AddDialogPane`): its bar, back and forward at its start,
    /// the title centred, the rule under it; then the section, scrolling.
    fn settings_pane(&self, look: &Look, inset: f32, corner: f32, hairline: Rgba, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.settings;
        let (id, label, icon) = s.section();
        let back = s.cursor > 0;
        let forward = s.cursor + 1 < s.visited.len();
        let t = look.t;
        let radius = look.len(&adaptive::button::RADIUS_SM, 6.);
        let join = look.len(&adaptive::dialog::NAV_JOIN_RADIUS, 0.);
        // On a Mac it's the window's toolbar (`app_area.h`): its height,
        // over the body, which scrolls under it; back and forward a group
        // on a platter, the title after it (`AddDialogPane`).
        let over = adaptive::toolbar::OVER.get(t) == Some(adaptive::PositionType::Absolute);
        let in_bar = adaptive::dialog::BAR_PLACE.get(t) == Some(adaptive::PositionType::Relative);
        let gap = look.len(&adaptive::dialog::NAV_GAP, 0.);
        let divider = paint(adaptive::toolbar::DIVIDER.color(t));
        let history = div()
            .flex()
            .flex_row()
            .items_center()
            .child(
                look.history_button("settings-back", "caret-left", back)
                    .rounded_l(px(radius))
                    .rounded_r(px(join))
                    .when(back, |b| b.on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.history(-1, cx)))),
            )
            // AppKit's divider (`-mx-dividers`): 1 by 20, round ends, in the
            // middle of the gap; not beside a hovered button.
            .child(
                div().w(px(gap)).h_full().flex_none().flex().items_center().justify_center().when(
                    divider.alpha > 0.,
                    |slot| {
                        slot.child(
                            div()
                                .w(px(1.))
                                .h(px(20.))
                                .flex_none()
                                .rounded_full()
                                .bg(divider)
                                .group_hover_style("settings-back", |d| d.opacity(0.))
                                .group_hover_style("settings-forward", |d| d.opacity(0.)),
                        )
                    },
                ),
            )
            .child(
                look.history_button("settings-forward", "caret-right", forward)
                    .rounded_r(px(radius))
                    .rounded_l(px(join))
                    .when(forward, |b| b.on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.history(1, cx)))),
            );
        let history = if in_bar {
            let pad = look.len(&adaptive::toolbar::PLATTER_PADDING, 0.);
            crate::look::on_platter(div(), t, look.inactive)
                .h(px(look.len(&adaptive::toolbar::PLATTER_HEIGHT, 28.)))
                .px(px(pad))
                .flex()
                .items_center()
                .flex_none()
                .opacity(1. - look.inactive * (1. - adaptive::toolbar::INACTIVE_INK.get(t)))
                .child(history)
        } else {
            div().absolute().left(px(inset)).top_0().bottom_0().flex().items_center().child(history)
        };
        let [_, bar_right, _, bar_left] = look.sides(&adaptive::dialog::BAR_PADDING);
        let rule = look.len(&adaptive::dialog::BAR_RULE_WIDTH, 1.);
        let title_icon = adaptive::dialog::BAR_TITLE_ICON.get(t) != Some(adaptive::Display::None);
        let start = adaptive::dialog::BAR_TITLE_PLACE.get(t) == Some(adaptive::Justify::FlexStart);
        let title_margin = look.sides(&adaptive::dialog::BAR_TITLE_MARGIN)[3];
        let bar = div()
            .h(px(look.len(&adaptive::dialog::BAR_HEIGHT, 48.)))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .when(start, |bar| bar.justify_start())
            .when(!start, |bar| bar.justify_center())
            .pl(px(bar_left))
            .pr(px(bar_right))
            .when(rule > 0., |bar| bar.border_b(px(rule)).border_color(hairline))
            .child(history)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .ml(px(title_margin))
                    .opacity(1. - look.inactive * (1. - adaptive::toolbar::INACTIVE_INK.get(t)))
                    .when(title_icon, |title| title.child(icons::icon(icon, "", 16., look.color(&colors::fg::MUTED))))
                    .child(
                        div()
                            .id("settings-title")
                            .role(gpui::Role::Heading)
                            .aria_level(2)
                            .aria_label(label)
                            .text_size(px(look.len(&adaptive::dialog::BAR_TITLE_SIZE, 16.)))
                            .font_weight(gpui::FontWeight(adaptive::dialog::BAR_TITLE_WEIGHT.get(look.t)))
                            .line_height(px(16.))
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        // Over its body (`BarOver`, `PaneUnder`): what scrolls under it
        // blurred under the dialog's tint, with the bar's hairline.
        let bar = if over {
            let blur = 2. * look.len(&adaptive::toolbar::EDGE_BLUR, 0.);
            bar.absolute()
                .top_0()
                .left_0()
                .right_0()
                // The panel's corner (`corner`, not the buttons' `radius`).
                .rounded_tr(px(corner))
                .backdrop_blur(px(blur))
                .bg(paint(adaptive::dialog::BAR_EDGE_TINT.color(t)))
                .border_b_1()
                .border_color(paint(adaptive::toolbar::EDGE_LINE.color(t)))
        } else {
            bar
        };
        let under = if over { look.len(&adaptive::toolbar::PANE_INSET, 0.) } else { 0. };
        // Over its body, the bar goes after it.
        let mut bar_above = Some(bar);
        let body: AnyElement = if id == "appearance" {
            self.appearance(look, cx)
        } else {
            // The toolkit's placeholder: a 40px gear and "<Section>
            // settings", muted and centred.
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .text_color(look.color(&colors::fg::MUTED))
                .child(icons::icon("gear-six", "", 40., look.color(&colors::fg::MUTED)))
                .child(
                    div()
                        .line_height(px(21.))
                        .child(gpui::Text::new("settings-placeholder".into(), format!("{label} settings").into())),
                )
                .into_any_element()
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .text_size(px(14.))
            .relative()
            .children((!over).then(|| bar_above.take()).flatten())
            .child(
                div()
                    .id(SharedString::from(format!("settings-body-{id}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pt(px(under))
                    .flex()
                    .flex_col()
                    .child(body),
            )
            .children(bar_above)
            .into_any_element()
    }

    /// Appearance (`AppearancePane`): the theme's three cards over their
    /// radios, and Advanced, which opens on the schemes of light and dark.
    fn appearance(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let prefs = self.settings.prefs;
        let accent = look.color(&colors::color::ACCENT);
        let modes = [(Mode::Light, "Light Mode"), (Mode::Dark, "Dark Mode"), (Mode::System, "System Preference")];
        let options = modes.into_iter().map(|(mode, label)| {
            let checked = prefs.mode == mode;
            let group: SharedString = format!("mode-{label}").into();
            let input = look.color(&colors::border::INPUT);
            let card = div()
                .w_full()
                .p(px(3.))
                .rounded(px(10.))
                .bg(look.color(&colors::bg::DEFAULT))
                .border_1()
                .border_color(if checked { accent } else { look.color(&colors::border::DEFAULT) })
                .when(checked, |c| c.shadow(vec![ring(faded(accent, 0.2), 3.)]))
                .when(!checked, |c| c.group_hover_style(group.clone(), move |c| c.border_color(input)))
                .child(preview_frame(look, mode));
            let line = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(look.radio(checked, group.clone()))
                .child(
                    div()
                        .line_height(px(21.))
                        .text_color(look.color(if checked { &colors::fg::DEFAULT } else { &colors::fg::MUTED }))
                        .child(label),
                );
            div()
                .id(SharedString::from(format!("mode-{label}")))
                .role(gpui::Role::RadioButton)
                .reachable(crate::a11y::ring(look.t))
                .aria_label(label)
                .aria_toggled(if checked { gpui::Toggled::True } else { gpui::Toggled::False })
                .group(group)
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(card)
                .child(line)
                .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                    shell.set_prefs(Prefs { mode, ..shell.settings.prefs }, cx)
                }))
        });
        let open = self.settings.advanced;
        let muted = look.color(&colors::fg::MUTED);
        let strong = look.color(&colors::fg::DEFAULT);
        let toggle = div()
            .id("settings-advanced")
            .role(gpui::Role::Button)
            .reachable(crate::a11y::ring(look.t))
            .aria_label("Advanced")
            .aria_expanded(open)
            .mt(px(4.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .rounded(px(4.))
            .text_color(muted)
            .group("advanced")
            .child(
                icons::icon(if open { "caret-down" } else { "caret-right" }, "", 14., muted)
                    .group_hover_style("advanced", move |i| i.text_color(strong)),
            )
            .child(label14("Advanced"))
            .hover_style(move |t| t.text_color(strong))
            .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                shell.settings.advanced = !shell.settings.advanced;
                cx.notify();
            }));
        let section = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(label14("Theme").id("theme-heading").role(gpui::Role::Heading).aria_level(4).aria_label("Theme"))
                    .child(div().line_height(px(21.)).text_color(muted).child(gpui::Text::new(
                        "theme-description".into(),
                        "Color scheme used across the workspace".into(),
                    ))),
            )
            .child(
                div()
                    .id("theme-modes")
                    .role(gpui::Role::RadioGroup)
                    .aria_label("Theme")
                    .flex()
                    .flex_row()
                    .gap(px(12.))
                    .children(options),
            )
            .child(div().flex().child(toggle))
            .when(open, |s| s.child(self.schemes(look, cx)));
        div()
            .w_full()
            .max_w(px(672.))
            .mx_auto()
            .flex_none()
            .flex()
            .flex_col()
            .p(px(24.))
            .gap(px(32.))
            .child(section)
            .into_any_element()
    }

    /// Advanced: two columns, each scheme a list row with its swatch, name
    /// and what it is, the chosen one checked.
    fn schemes(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let prefs = self.settings.prefs;
        let groups = [
            ("Light theme", "Used in light mode, and in auto when your system is light", LIGHT_SCHEMES, true),
            ("Dark theme", "Used in dark mode, and in auto when your system is dark", DARK_SCHEMES, false),
        ];
        let [py_, px_, ..] = look.sides(&adaptive::list_view::ROW_PADDING);
        let row_radius = look.len(&adaptive::list_view::ROW_RADIUS, 6.);
        let divider_inset = look.len(&adaptive::list_view::DIVIDER_INSET, 16.);
        let band = look.color(&colors::bg::SECONDARY);
        let columns = groups.into_iter().map(|(title, hint, schemes, light)| {
            let chosen = if light { prefs.light } else { prefs.dark };
            let mut previous = false;
            let rows: Vec<AnyElement> = schemes
                .iter()
                .enumerate()
                .map(|(i, &(theme, name, what))| {
                    let selected = theme == chosen;
                    let divider = i > 0 && !selected && !previous;
                    previous = selected;
                    div()
                        .id(SharedString::from(format!("scheme-{theme:?}")))
                        .role(gpui::Role::ListBoxOption)
                        .reachable(crate::a11y::ring(look.t))
                        .aria_label(name)
                        .aria_description(what)
                        .aria_selected(selected)
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .py(px(py_))
                        .px(px(px_))
                        .rounded(px(row_radius))
                        .when(selected, |r| r.bg(band))
                        .hover_style(move |r| r.bg(band))
                        .when(divider, |r| {
                            r.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left(px(divider_inset))
                                    .right(px(divider_inset))
                                    .h(px(1.))
                                    .bg(look.color(&colors::border::DEFAULT)),
                            )
                        })
                        .child(
                            div()
                                .size(px(20.))
                                .flex_none()
                                .rounded(px(4.))
                                .bg(paint(colors::bg::DEFAULT.get(theme)))
                                .border_2()
                                .border_color(paint(colors::border::DEFAULT.get(theme))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .child(label14(name).whitespace_nowrap().text_color(look.color(&colors::fg::DEFAULT)))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(16.2))
                                        .whitespace_nowrap()
                                        .text_color(look.color(&colors::fg::MUTED))
                                        .child(what),
                                ),
                        )
                        .children(
                            selected.then(|| icons::icon("check", "", 14., look.color(&colors::color::ACCENT))),
                        )
                        .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                            let mut prefs = shell.settings.prefs;
                            if light {
                                prefs.light = theme;
                            } else {
                                prefs.dark = theme;
                            }
                            shell.set_prefs(prefs, cx)
                        }))
                        .into_any_element()
                })
                .collect();
            div()
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            label14(title)
                                .id(SharedString::from(format!("{title}-heading")))
                                .role(gpui::Role::Heading)
                                .aria_level(5)
                                .aria_label(title),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.2))
                                .text_color(look.color(&colors::fg::MUTED))
                                .child(gpui::Text::new(SharedString::from(format!("{title}-hint")).into(), hint.into())),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{title}-schemes")))
                        .role(gpui::Role::ListBox)
                        .aria_label(title)
                        .flex()
                        .flex_col()
                        .children(rows),
                )
        });
        div().flex().flex_row().gap(px(16.)).children(columns).into_any_element()
    }
}

/// The close button beside a rail (`AddDialogClose`, ROW): a secondary
/// 28px capsule at the pane's top end, its filled x-circle muted until
/// hovered.
/// The close button beside a rail (`AddDialogClose`, `DialogLayout::ROW`):
/// at the pane's end, the dialog's secondary capsule with the filled
/// x-circle; on a Mac the toolbar's button alone, a plain x on its glass.
fn close_button(look: &Look, cx: &mut Context<Shell>) -> impl IntoElement {
    let t = look.t;
    let size = look.len(&adaptive::dialog::BAR_CLOSE_SIZE, 28.);
    let ink = paint(adaptive::dialog::BAR_CLOSE_INK.color(t));
    let strong = look.color(&colors::fg::DEFAULT);
    let hover = paint(adaptive::dialog::BAR_CLOSE_HOVER.color(t));
    let plain = adaptive::dialog::BAR_CLOSE_X.get(t) == Some(adaptive::Display::Flex);
    let button = div()
        .id("settings-close")
        .role(gpui::Role::Button)
        .reachable(crate::a11y::ring(t))
        .aria_label("Close")
        .absolute()
        .top(px(look.len(&adaptive::dialog::BAR_CLOSE_TOP, 10.)))
        .right(px(look.len(&adaptive::dialog::BAR_CLOSE_RIGHT, 10.)));
    crate::look::on_platter(button, t, look.inactive)
        .size(px(size))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(paint(adaptive::dialog::BAR_CLOSE_FILL.color(t)))
        .text_color(ink)
        .group("settings-close")
        .hover_style(move |b| b.bg(hover))
        .when(plain, |b| b.child(icons::icon("x", "", 16., ink)))
        .when(!plain, |b| {
            b.child(
                icons::icon("x-circle", "fill", 18., ink)
                    .group_hover_style("settings-close", move |i| i.text_color(strong)),
            )
        })
        .active_style(|s| s.opacity(0.5))
        .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.close_settings(cx)))
}

/// The preview's frame (`PreviewFrame`): 16:10, 6px corners, a hairline
/// ring and a small shadow, the top edge's highlight inside.
fn preview_frame(look: &Look, mode: Mode) -> impl IntoElement {
    let highlight = match mode {
        Mode::Light => 0.9,
        Mode::Dark => 0.3,
        Mode::System => 0.5,
    };
    let black = |a: f32| Rgba::new(0., 0., 0., a);
    let frame = div()
        .relative()
        .w_full()
        .aspect_ratio(1.6)
        .rounded(px(6.))
        .overflow_hidden()
        .shadow(vec![
            ring(look.color(&colors::border::DEFAULT), 1.),
            shadow(black(0.1), 1., 3., 0.),
            shadow(black(0.1), 1., 2., -1.),
        ]);
    let frame = match mode {
        Mode::System => frame
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(relative(0.5))
                    .overflow_hidden()
                    .child(div().absolute().left_0().top_0().bottom_0().w(relative(2.)).child(preview(false))),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(0.5))
                    .top_0()
                    .bottom_0()
                    .w(relative(0.5))
                    .overflow_hidden()
                    .child(div().absolute().right_0().top_0().bottom_0().w(relative(2.)).child(preview(true))),
            ),
        _ => frame.child(preview(mode == Mode::Dark)),
    };
    frame.child(
        div()
            .absolute()
            .inset_0()
            .rounded(px(6.))
            .border_t_1()
            .border_color(Rgba::new(1., 1., 1., highlight)),
    )
}

/// The shell in miniature (`ThemePreview`), in literal palette colours: a
/// preview draws a mode the page may not be in.
fn preview(dark: bool) -> impl IntoElement {
    let stop = |name: &str, alpha: f32| {
        let color = tokens::find_palette_stop(name).map_or_else(Color::default, |s| s.color);
        paint(color.fade(alpha))
    };
    let (background, surface, muted, subtle, divider) = if dark {
        (
            Rgba::new(0., 0., 0., 1.),
            stop("zinc-900", 1.),
            stop("zinc-700", 1.),
            stop("zinc-700", 0.6),
            stop("zinc-700", 0.5),
        )
    } else {
        (
            stop("gray-100", 1.),
            Rgba::new(1., 1., 1., 1.),
            stop("zinc-300", 1.),
            stop("zinc-200", 1.),
            stop("zinc-300", 0.6),
        )
    };
    let bar = |percent: f32, height: f32, color: Rgba| {
        div().flex_none().w(relative(percent / 100.)).h(px(height)).rounded(px(2.)).bg(color)
    };
    let boxed = |color: Rgba| div().flex_1().rounded(px(2.)).bg(color);
    let sidebar = div()
        .w(relative(0.3))
        .flex_none()
        .flex()
        .flex_col()
        .child(div().h(relative(0.16)).flex_none().flex().items_center().px(px(6.)).child(bar(60., 6., muted)))
        .child(div().h(px(1.)).flex_none().bg(divider))
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .children([80., 60., 66.667, 50.].map(|w| bar(w, 6., muted))),
        )
        .child(div().h(px(1.)).flex_none().bg(divider))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .py(px(4.))
                .px(px(6.))
                .child(div().size(px(8.)).flex_none().rounded_full().bg(muted))
                .child(bar(40., 4., muted)),
        );
    let content = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(div().h(relative(0.16)).flex_none().flex().items_center().px(px(8.)).child(bar(40., 6., muted)))
        .child(
            div()
                .flex_1()
                .mx(px(4.))
                .mb(px(4.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .rounded(px(4.))
                .bg(surface)
                .overflow_hidden()
                .child(bar(50., 6., subtle))
                .child(div().flex_1().flex().flex_row().gap(px(4.)).child(boxed(subtle)).child(boxed(subtle)))
                .child(
                    div()
                        .h(px(8.))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .gap(px(4.))
                        .children([0; 3].map(|_| boxed(subtle))),
                ),
        );
    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_row()
        .bg(background)
        .child(sidebar)
        .child(div().w(px(1.)).flex_none().bg(divider))
        .child(content)
}

/// text-label-14: 14/500 on 19.6.
fn label14(text: &'static str) -> gpui::Div {
    div()
        .text_size(px(14.))
        .font_weight(gpui::FontWeight(500.))
        .line_height(px(19.6))
        .child(text)
}

fn faded(color: Rgba, alpha: f32) -> Rgba {
    Rgba::new(color.red, color.green, color.blue, color.alpha * alpha)
}

/// `0 0 0 <width> <color>`: a ring outside the edge.
fn ring(color: Rgba, width: f32) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: false,
    }
}

/// A CSS shadow: `blur` is CSS's, twice the deviation gpui takes.
fn shadow(color: Rgba, y: f32, blur: f32, spread: f32) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur / 2.),
        spread_radius: px(spread),
        inset: false,
    }
}

/// Tokens as the dialog paints them.
struct Look<'a> {
    t: &'a Traits,
    /// 1 in a window that isn't the active one: its glass goes flat.
    inactive: f32,
}

impl Look<'_> {
    fn color(&self, token: &tokens::ColorToken) -> Rgba {
        paint(token.resolve(self.t))
    }

    fn faded(&self, token: &tokens::ColorToken, alpha: f32) -> Rgba {
        paint(token.resolve(self.t).fade(alpha))
    }

    fn len(&self, token: &tokens::LengthToken, fallback: f32) -> f32 {
        token.px(self.t).unwrap_or(fallback)
    }

    fn palette(&self, name: &str, alpha: f32) -> Rgba {
        let color = tokens::find_palette_stop(name).map_or_else(Color::default, |s| tokens::palette_color(s, self.t));
        paint(color.fade(alpha))
    }

    fn sides(&self, token: &tokens::LengthsToken) -> [f32; 4] {
        let v: Vec<f32> = token.items(self.t).iter().map(|v| v.px(self.t).unwrap_or(0.)).collect();
        match v.as_slice() {
            [all] => [*all; 4],
            [y, x] => [*y, *x, *y, *x],
            [t, x, b] => [*t, *x, *b, *x],
            [t, r, b, l, ..] => [*t, *r, *b, *l],
            [] => [0.; 4],
        }
    }

    /// A rail row (`StyleRow`): a NavSection's TreeView row, muted until
    /// it's hovered or current; its icon full strength.
    fn rail_row(&self, id: &'static str, label: &'static str, icon: &str, current: bool) -> gpui::Stateful<gpui::Div> {
        let [pt, pr, pb, pl] = self.sides(&adaptive::nav_item::PADDING);
        let (band, strong) = (self.color(&colors::bg::SECONDARY), self.color(&colors::fg::DEFAULT));
        div()
            .id(SharedString::from(format!("settings-{id}")))
            .role(gpui::Role::ListItem)
            .reachable(crate::a11y::ring(self.t))
            .aria_label(label)
            .aria_selected(current)
            .h(px(self.len(&adaptive::nav_item::HEIGHT, 28.)))
            .flex_none()
            .pt(px(pt))
            .pr(px(pr))
            .pb(px(pb))
            .pl(px(pl))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(self.len(&adaptive::nav_item::GAP, 8.)))
            .rounded(px(self.len(&adaptive::nav_item::RADIUS, 6.)))
            .text_size(px(self.len(&adaptive::nav_item::TEXT_SIZE, 14.)))
            .line_height(px(21.))
            .text_color(if current { strong } else { self.color(&colors::fg::MUTED) })
            .when(current, |r| r.bg(band))
            .hover_style(move |r| r.bg(band).text_color(strong))
            .child(icons::icon(icon, "", self.len(&adaptive::nav_item::ICON_SIZE, 18.), strong))
            .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().child(label))
    }

    /// Back or forward: a secondary icon-sm button, its disabled fill and
    /// ink the dialog's; on a Mac a bar's item in a group (`StyleBarItem`,
    /// `BarItem::GROUPED`): the bar's item height and width, its fills.
    fn history_button(&self, id: &'static str, icon: &str, enabled: bool) -> gpui::Stateful<gpui::Div> {
        let t = self.t;
        let in_bar = adaptive::dialog::BAR_PLACE.get(t) == Some(adaptive::PositionType::Relative);
        let size = self.len(&adaptive::button::HEIGHT_SM, 28.);
        let (fill, hover, ink) = if !enabled {
            let fill = paint(adaptive::dialog::NAV_DISABLED_FILL.color(t));
            (fill, fill, paint(adaptive::dialog::NAV_DISABLED_INK.color(t)))
        } else if in_bar {
            (
                paint(adaptive::toolbar::BUTTON_FILL.color(t)),
                paint(adaptive::toolbar::BUTTON_HOVER.color(t)),
                self.color(&colors::fg::DEFAULT),
            )
        } else {
            let fill = self.color(&colors::button::SECONDARY_BG);
            (fill, fill, self.color(&colors::fg::DEFAULT))
        };
        let el = div()
            .id(id)
            .group(id)
            .role(gpui::Role::Button)
            .when(enabled, |el| el.reachable(crate::a11y::ring(t)))
            .aria_label(if id.ends_with("back") { "Back" } else { "Forward" })
            .aria_disabled(!enabled)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .bg(fill)
            .hover_style(move |b| b.bg(hover))
            .child(icons::icon(icon, "", 16., ink))
            .when(enabled, |b| b.active_style(|s| s.opacity(0.5)));
        if in_bar {
            el.h(px(self.len(&adaptive::toolbar::ITEM_HEIGHT, 28.)))
                .min_w(px(self.len(&adaptive::toolbar::ITEM_WIDTH, 28.)))
                .px(px(self.len(&adaptive::toolbar::ITEM_PADDING, 0.)))
        } else {
            el.size(px(size))
        }
    }

    /// The RadioGroup's radio in its default blue: filled and dotted white
    /// when checked, with the shine along its top.
    fn radio(&self, checked: bool, group: SharedString) -> gpui::Div {
        let dark = self.t.is_dark();
        let white = |a: f32| Rgba::new(1., 1., 1., a);
        let black = |a: f32| Rgba::new(0., 0., 0., a);
        let blue = if dark {
            Rgba::new(47. / 255., 120. / 255., 1., 0.5)
        } else {
            Rgba::new(21. / 255., 93. / 255., 252. / 255., 1.)
        };
        let dot_hover = if dark { white(0.2) } else { black(0.15) };
        let radio = div()
            .relative()
            .size(px(16.))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .border_1();
        let radio = if checked {
            radio
                .bg(blue)
                .border_color(if dark { white(0.15) } else { black(0.15) })
                .shadow(vec![shadow(black(0.1), 1., 3., 0.), shadow(black(0.1), 1., 2., -1.)])
                .child(div().size(px(6.)).rounded_full().bg(white(1.)))
                .child(
                    div()
                        .absolute()
                        .top(px(-1.))
                        .left(px(-1.))
                        .right(px(-1.))
                        .bottom(px(-1.))
                        .rounded_full()
                        .border_t_1()
                        .border_color(if dark { white(0.35) } else { white(0.3) }),
                )
        } else {
            radio
                .when(dark, |r| r.bg(white(0.05)))
                .border_color(self.color(&colors::border::INPUT))
                .child(div().size(px(6.)).rounded_full().group_hover_style(group, move |d| d.bg(dot_hover)))
        };
        radio
    }
}
