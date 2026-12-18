//! A surface an app places its Marks on in its own units
//! (`components/plot.cc`): it says the domains (`x`, `y`, JSON), the shell
//! has the pixels.
//!
//! Rules every `gridY` units, dashed ones every `gridYMinor`, and between the
//! bands: never along its outer edge, which is its container's. `yTicks` name
//! rules in a `gutter`. It fits where it's put; with `stepHeight` it's that
//! many px per `gridY`, and scrolls, opening at `scrollTo`. `nowLine` draws
//! the time (`minutes-of-day`: the y axis is a day's minutes).
//!
//! A drag on empty space shows what it would choose, and says it once it's
//! let go (`select`): the band it began in, and from where to where.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, Div, ElementId, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Point, Rgba, RenderOnce, SharedString, Stateful, Styled as _, Task,
    Window, canvas, div, point, prelude::*, px, relative, size,
};

use super::{Over, put_over, takes_over_and_children};
use crate::scrollbar::Scroll;

/// From an app's own units to a share of a Plot: a band's names, side by
/// side, or a line from its domain's first number to its second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scale {
    band: bool,
    domain: Vec<String>,
}

impl Scale {
    /// A line from `from` to `to`.
    pub fn linear(from: f64, to: f64) -> Self {
        Self { band: false, domain: vec![from.to_string(), to.to_string()] }
    }

    /// `{"kind": "band" | "linear", "domain": [...]}`; the domain's numbers
    /// may be numbers or text.
    pub fn parse(json: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let band = value.get("kind").and_then(|k| k.as_str()) != Some("linear");
        let domain = value
            .get("domain")
            .and_then(|d| d.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self { band, domain })
    }

    pub fn is_band(&self) -> bool {
        self.band
    }

    /// How much of it one band is; a line is all one.
    pub fn band(&self) -> f32 {
        if self.band { 1. / self.domain.len().max(1) as f32 } else { 1. }
    }

    /// A line's ends.
    pub fn range(&self) -> (f64, f64) {
        match &self.domain[..] {
            [from, to, ..] => (number(from), number(to)),
            _ => (0., 1.),
        }
    }

    /// Where `value` (a band's name, or a number as text) is, 0 to 1.
    pub fn fraction_of(&self, value: &str) -> f32 {
        if !self.band {
            return self.fraction(number(value));
        }
        self.domain.iter().position(|one| one == value).map_or(0., |at| at as f32 * self.band())
    }

    /// Where a number is, 0 to 1.
    pub fn fraction(&self, value: f64) -> f32 {
        let (from, to) = self.range();
        let span = to - from;
        ((value - from) / if span != 0. { span } else { 1. }) as f32
    }

    /// The band at `fraction`.
    pub fn name_at(&self, fraction: f32) -> String {
        if !self.band || self.domain.is_empty() {
            return String::new();
        }
        let at = (fraction.max(0.) / self.band()) as usize;
        self.domain[at.min(self.domain.len() - 1)].clone()
    }

    /// The number at `fraction`.
    pub fn number_at(&self, fraction: f32) -> f64 {
        let (from, to) = self.range();
        from + fraction as f64 * (to - from)
    }

    /// Every `step` strictly inside it, but those `unless` is on.
    fn steps(&self, step: f32, unless: f32) -> Vec<f32> {
        let mut out = Vec::new();
        if step <= 0. || self.band {
            return out;
        }
        let (from, to) = self.range();
        // (An app's own numbers: no more rules than could be seen.)
        const MOST: usize = 2000;
        let mut value = from + step as f64;
        while value < to && out.len() < MOST {
            let on_major = unless > 0. && ieee_remainder(value - from, unless as f64).abs() < 1e-6;
            if !on_major {
                out.push(self.fraction(value));
            }
            value += step as f64;
        }
        out
    }

    /// Between each two bands.
    fn edges(&self) -> Vec<f32> {
        if !self.band {
            return Vec::new();
        }
        (1..self.domain.len()).map(|i| i as f32 * self.band()).collect()
    }
}

/// `color`, `share` as opaque.
fn fade(mut color: Rgba, share: f32) -> Rgba {
    color.alpha *= share;
    color
}

fn number(text: &str) -> f64 {
    text.trim().parse().unwrap_or(0.)
}

/// C's `remainder`: to the nearest multiple, not towards zero.
fn ieee_remainder(x: f64, y: f64) -> f64 {
    x - (x / y).round() * y
}

/// A named rule in the gutter.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub value: f64,
    pub label: String,
}

impl Tick {
    /// `[{"value": n, "label": "…"}, …]`.
    pub fn parse_all(json: &str) -> Vec<Self> {
        let Ok(serde_json::Value::Array(items)) = serde_json::from_str(json) else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                let value = match item.get("value")? {
                    serde_json::Value::String(s) => number(s),
                    other => other.as_f64()?,
                };
                let label = item.get("label").and_then(|l| l.as_str()).unwrap_or_default().to_string();
                Some(Self { value, label })
            })
            .collect()
    }
}

/// One thing on a Plot: in its band, `x`, from `y0` to `y1` in the Plot's
/// own units, drawn as `element`.
pub struct Mark {
    pub x: Option<String>,
    pub y0: Option<String>,
    pub y1: Option<String>,
    pub element: Stateful<Div>,
}

impl Mark {
    /// Where it goes on the surface: left, top, width, height, as shares.
    fn place(&self, x: &Scale, y: &Scale) -> (f32, f32, f32, f32) {
        let in_band = self.x.is_some() && x.is_band();
        let (mut top, mut height) = (0., 1.);
        if let Some(y0) = &self.y0 {
            top = y.fraction_of(y0);
            // A band is a row all its own; on a line it's as long as it says.
            height = if y.is_band() {
                y.band()
            } else {
                (self.y1.as_deref().map_or(top, |y1| y.fraction_of(y1)) - top).max(0.)
            };
        }
        let left = match (&self.x, in_band) {
            (Some(name), true) => x.fraction_of(name),
            _ => 0.,
        };
        (left, top, if in_band { x.band() } else { 1. }, height)
    }
}

/// Its colours: the rules', the gutter's text, and the accent (the now line,
/// the marquee).
#[derive(Clone, Copy)]
pub struct PlotInk {
    pub rule: Rgba,
    pub minor: Rgba,
    pub label: Rgba,
    pub accent: Rgba,
}

/// What's chosen by a drag: the band, from, to.
pub type OnSelect = Rc<dyn Fn(String, i32, i32, &mut App)>;

#[derive(IntoElement)]
pub struct Plot {
    key: ElementId,
    base: Stateful<Div>,
    ink: PlotInk,
    x: Scale,
    y: Scale,
    grid_y: f32,
    grid_y_minor: f32,
    step_height: f32,
    scroll_to: Option<f32>,
    now_line: bool,
    ticks: Vec<Tick>,
    gutter: f32,
    label: SharedString,
    marks: Vec<Mark>,
    scroll: Option<Rc<Scroll>>,
    bars: Vec<AnyElement>,
    on_select: Option<OnSelect>,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Plot {
    pub fn new(key: impl Into<ElementId>, base: Stateful<Div>, ink: PlotInk) -> Self {
        Self {
            key: key.into(),
            base,
            ink,
            x: Scale::default(),
            y: Scale::linear(0., 1.),
            grid_y: 0.,
            grid_y_minor: 0.,
            step_height: 0.,
            scroll_to: None,
            now_line: false,
            ticks: Vec::new(),
            gutter: 56.,
            label: "Plot".into(),
            marks: Vec::new(),
            scroll: None,
            bars: Vec::new(),
            on_select: None,
            children: Vec::new(),
            over: None,
        }
    }

    pub fn scales(mut self, x: Scale, y: Scale) -> Self {
        self.x = x;
        self.y = y;
        self
    }

    /// Rules every `major` units, dashed ones every `minor`.
    pub fn grid(mut self, major: f32, minor: f32) -> Self {
        self.grid_y = major;
        self.grid_y_minor = minor;
        self
    }

    /// `height` px per `gridY`, opening at `scroll_to`.
    pub fn steps(mut self, height: f32, scroll_to: Option<f32>) -> Self {
        self.step_height = height;
        self.scroll_to = scroll_to;
        self
    }

    pub fn now_line(mut self, on: bool) -> Self {
        self.now_line = on;
        self
    }

    pub fn ticks(mut self, ticks: Vec<Tick>, gutter: f32) -> Self {
        self.ticks = ticks;
        self.gutter = gutter;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    pub fn marks(mut self, marks: Vec<Mark>) -> Self {
        self.marks = marks;
        self
    }

    /// Its scroll and the bars that read it.
    pub fn scroll(mut self, scroll: Rc<Scroll>, bars: Vec<AnyElement>) -> Self {
        self.scroll = Some(scroll);
        self.bars = bars;
        self
    }

    pub fn on_select(mut self, on_select: impl Fn(String, i32, i32, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }

    /// As tall as its units make it; 0: as it's put.
    fn content_height(&self) -> f32 {
        if self.step_height <= 0. || self.grid_y <= 0. || self.y.is_band() {
            return 0.;
        }
        let (from, to) = self.y.range();
        (((to - from) / self.grid_y as f64) as f32 * self.step_height).clamp(0., 100_000.)
    }
}

takes_over_and_children!(Plot);

/// What it keeps from frame to frame.
#[derive(Default)]
struct PlotState {
    /// Where the surface was last laid out, in the window.
    surface: Bounds<Pixels>,
    /// A drag on empty space: where it began and where it is, as shares.
    from: Option<Point<f32>>,
    to: Point<f32>,
    /// Opened at `scrollTo` (from then on it's the user's).
    scrolled: bool,
    /// The redraw at the next minute, for the now line.
    tick: Option<Task<()>>,
}

impl PlotState {
    fn share_at(&self, at: Point<Pixels>) -> Point<f32> {
        let b = self.surface;
        let share = |at: Pixels, from: Pixels, of: Pixels| {
            if of > px(0.) { ((at - from) / of).clamp(0., 1.) } else { 0. }
        };
        point(share(at.x, b.origin.x, b.size.width), share(at.y, b.origin.y, b.size.height))
    }
}

/// The time now, in minutes since midnight, as the clock has it.
fn minutes_now() -> f64 {
    use chrono::Timelike as _;
    let now = chrono::Local::now();
    (now.hour() * 60 + now.minute()) as f64
}

/// How long until the next minute begins, and a little.
fn until_next_minute() -> Duration {
    use chrono::Timelike as _;
    let now = chrono::Local::now();
    let into = Duration::from_secs(now.second() as u64) + Duration::from_nanos(now.nanosecond() as u64 % 1_000_000_000);
    Duration::from_secs(60).saturating_sub(into) + Duration::from_millis(20)
}

/// Rules a pixel thick at shares of `bounds`: rows across, columns down.
/// `dashed` as a browser's 1px dashed border is (3 on, 3 off).
fn paint_rules(window: &mut Window, bounds: Bounds<Pixels>, rows: &[f32], columns: &[f32], color: Rgba, dashed: bool) {
    let thick = px(1.);
    for &row in rows {
        let y = (bounds.origin.y + bounds.size.height * row).round();
        if dashed {
            let mut x = bounds.origin.x;
            while x < bounds.right() {
                let w = (bounds.right() - x).min(px(3.));
                window.paint_quad(gpui::PaintQuad::new(Bounds::new(point(x, y), size(w, thick))).background(color));
                x += px(6.);
            }
        } else {
            window.paint_quad(gpui::PaintQuad::new(Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, thick))).background(color));
        }
    }
    for &column in columns {
        let x = (bounds.origin.x + bounds.size.width * column).round();
        window.paint_quad(gpui::PaintQuad::new(Bounds::new(point(x, bounds.origin.y), size(thick, bounds.size.height))).background(color));
    }
}

impl RenderOnce for Plot {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state: Entity<PlotState> = window.use_keyed_state(self.key.clone(), cx, |_, _| PlotState::default());
        let height = self.content_height();
        let gutter = if self.ticks.is_empty() { 0. } else { self.gutter };
        let ink = self.ink;

        // The rules: rows every gridY and between bands, columns between
        // bands; the dashed ones under them.
        let mut rows = self.y.steps(self.grid_y, 0.);
        rows.extend(self.y.edges());
        let columns = self.x.edges();
        let minor = self.y.steps(self.grid_y_minor, self.grid_y);

        // The gutter's labels, each with its middle on the rule it names.
        const LEADING: f32 = 16.5;
        const MOST: usize = 200;
        let labels = self
            .ticks
            .iter()
            .filter_map(|tick| {
                let at = self.y.fraction(tick.value);
                // Nothing's drawn on its own edge.
                (at > 0. && at < 1.).then(|| {
                    div()
                        .absolute()
                        .top(relative(at))
                        .left_0()
                        .right_0()
                        .mt(px(-LEADING / 2.))
                        .pr(px(8.))
                        .text_right()
                        .text_size(px(11.))
                        .line_height(px(LEADING))
                        .text_color(ink.label)
                        .whitespace_nowrap()
                        .child(tick.label.clone())
                })
            })
            .take(MOST);
        let gutter_el = div().absolute().top_0().bottom_0().left_0().w(px(gutter)).children(labels);

        // The Marks, placed; a press on one is its own, not the surface's.
        let (x, y) = (self.x.clone(), self.y.clone());
        let marks = self.marks.into_iter().map(|mark| {
            let (left, top, width, height) = mark.place(&x, &y);
            mark.element
                .absolute()
                .left(relative(left))
                .top(relative(top))
                .w(relative(width))
                .h(relative(height))
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        });

        // What a drag would choose: the band it began in, from where to where.
        let shown = state.read(cx);
        let marquee = shown.from.map(|from| {
            let to = shown.to;
            let left = if x.is_band() { x.fraction_of(&x.name_at(from.x)) } else { 0. };
            div()
                .absolute()
                .left(relative(left))
                .w(relative(x.band()))
                .top(relative(from.y.min(to.y)))
                .h(relative((to.y - from.y).abs()))
                .border_1()
                .border_color(fade(ink.accent, 0.4))
                .bg(fade(ink.accent, 0.15))
                .rounded(px(6.))
        });

        // The time, over the Marks: it has to be seen over a busy hour.
        let now_at = y.fraction(minutes_now());
        let now = (self.now_line && !y.is_band() && (0. ..=1.).contains(&now_at))
            .then(|| div().absolute().left_0().right_0().top(relative(now_at)).h(px(2.)).bg(ink.accent));

        // The rules, and what has to know where the surface is: a drag's
        // pointer, opening at `scrollTo`, the next minute.
        let scroll_handle = self.scroll.as_ref().map(|s| s.handle.clone());
        let scroll_to = self.scroll_to.map(|at| y.fraction(at as f64));
        let now_line = self.now_line;
        let on_select = self.on_select.clone();
        let (drag_x, drag_y) = (x.clone(), y.clone());
        let rules = {
            let (laid, state) = (state.clone(), state.clone());
            canvas(
                move |bounds, _, cx| {
                    laid.update(cx, |state, _| state.surface = bounds);
                },
                move |bounds, _, window, cx| {
                    paint_rules(window, bounds, &minor, &[], ink.minor, true);
                    paint_rules(window, bounds, &rows, &columns, ink.rule, false);
                    // Once it's laid out with something to scroll: from then
                    // on it's the user's.
                    if let (Some(handle), Some(at), false) = (&scroll_handle, scroll_to, state.read(cx).scrolled) {
                        let view = handle.bounds().size.height;
                        // Until it holds: its first frames may lay it out
                        // taller than it ends up, and gpui clamps the offset
                        // to what they could scroll.
                        if view > px(0.) && height > 0. && f32::from(view) < height {
                            let most = height - f32::from(view);
                            let target = (at * height).clamp(0., most);
                            let holds = (f32::from(-handle.offset().y) - target).abs() < 0.5;
                            if !holds {
                                handle.set_offset(point(px(0.), px(-target)));
                            }
                            let state = state.clone();
                            cx.defer(move |cx| {
                                state.update(cx, |state, cx| {
                                    state.scrolled = holds;
                                    cx.notify();
                                })
                            });
                        }
                    }
                    if now_line && state.read(cx).tick.is_none() {
                        state.update(cx, |state, cx| {
                            state.tick = Some(cx.spawn(async move |state, cx| {
                                cx.background_executor().timer(until_next_minute()).await;
                                let _ = state.update(cx, |state, cx| {
                                    state.tick = None;
                                    cx.notify();
                                });
                            }));
                        });
                    }
                    // A drag goes on wherever the pointer goes.
                    if state.read(cx).from.is_some() {
                        let moving = state.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if !phase.bubble() {
                                return;
                            }
                            moving.update(cx, |state, cx| {
                                if state.from.is_some() {
                                    state.to = state.share_at(event.position);
                                    cx.notify();
                                }
                            });
                        });
                        let ending = state.clone();
                        let on_select = on_select.clone();
                        let (x, y) = (drag_x.clone(), drag_y.clone());
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if !phase.bubble() || event.button != MouseButton::Left {
                                return;
                            }
                            let chosen = ending.update(cx, |state, cx| {
                                let from = state.from.take()?;
                                let to = state.share_at(event.position);
                                cx.notify();
                                Some((from, to))
                            });
                            if let (Some((from, to)), Some(on_select)) = (chosen, &on_select) {
                                let number = |at: f32| y.number_at(at).round() as i32;
                                on_select(x.name_at(from.x), number(from.y.min(to.y)), number(from.y.max(to.y)), cx);
                            }
                        });
                    }
                },
            )
            .absolute()
            .size_full()
        };

        // A drag on empty space (what's on a Mark is the Mark's).
        let pressable = !y.is_band();
        let pressing = state.clone();
        let surface = div()
            .id("plot-surface")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .left(px(gutter))
            .overflow_hidden()
            .role(gpui::Role::Grid)
            .aria_label(self.label)
            .child(rules)
            .children(marks)
            .children(self.children)
            .children(marquee)
            .children(now)
            .when(pressable, |surface| {
                surface.on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                    pressing.update(cx, |state, cx| {
                        let at = state.share_at(event.position);
                        state.from = Some(at);
                        state.to = at;
                        cx.notify();
                    });
                })
            });

        // As tall as its units, it's out of the flow: the Plot fits where
        // it's put and scrolls, rather than growing what it's in (a page
        // that grows with what it holds, as the shell's do). gpui's scroll
        // still reaches all of it.
        let content = div().w_full().child(gutter_el).child(surface);
        let content = if height > 0. {
            content.absolute().top_0().left_0().right_0().h(px(height))
        } else {
            content.relative().flex_none().h_full()
        };
        let mut el = self.base.relative().flex().flex_col().h_full().min_h_0().child(content);
        el.style().flex_shrink = Some(1.);
        let el = if height > 0. { el.overflow_y_scroll() } else { el.overflow_hidden() };
        let el = match &self.scroll {
            Some(scroll) if height > 0. => el.track_scroll(&scroll.handle),
            _ => el,
        };
        let bars = if height > 0. { self.bars } else { Vec::new() };
        put_over(el, self.over).children(bars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(names: &[&str]) -> Scale {
        Scale { band: true, domain: names.iter().map(|n| n.to_string()).collect() }
    }

    #[test]
    fn scales_read_their_json() {
        let x = Scale::parse(r#"{"kind":"band","domain":["Mon","Tue"]}"#).unwrap();
        assert_eq!(x, band(&["Mon", "Tue"]));
        let y = Scale::parse(r#"{"kind":"linear","domain":[0,1440]}"#).unwrap();
        assert!(!y.is_band());
        assert_eq!(y.range(), (0., 1440.));
    }

    #[test]
    fn a_band_places_by_name_and_a_line_by_number() {
        let x = band(&["Mon", "Tue", "Wed", "Thu"]);
        assert_eq!(x.band(), 0.25);
        assert_eq!(x.fraction_of("Wed"), 0.5);
        assert_eq!(x.fraction_of("Sun"), 0.);
        assert_eq!(x.name_at(0.6), "Wed");
        assert_eq!(x.name_at(1.), "Thu");
        let y = Scale::linear(0., 1440.);
        assert_eq!(y.fraction_of("720"), 0.5);
        assert_eq!(y.number_at(0.25), 360.);
    }

    #[test]
    fn minor_rules_skip_the_major_ones_and_the_edges() {
        let y = Scale::linear(0., 180.);
        assert_eq!(y.steps(60., 0.).len(), 2);
        let minor = y.steps(30., 60.);
        assert_eq!(minor, vec![30. / 180., 90. / 180., 150. / 180.]);
        assert_eq!(band(&["a", "b", "c"]).edges().len(), 2);
    }

    #[test]
    fn a_mark_fills_its_band_from_y0_to_y1() {
        let x = band(&["Mon", "Tue"]);
        let y = Scale::linear(0., 100.);
        let mark = |x: Option<&str>, y0: Option<&str>, y1: Option<&str>| Mark {
            x: x.map(str::to_string),
            y0: y0.map(str::to_string),
            y1: y1.map(str::to_string),
            element: div().id("m"),
        };
        assert_eq!(mark(Some("Tue"), Some("25"), Some("75")).place(&x, &y), (0.5, 0.25, 0.5, 0.5));
        // No x: across it all; no y0: down it all.
        assert_eq!(mark(None, None, None).place(&x, &y), (0., 0., 1., 1.));
        // On a band, a row all its own.
        let rows = band(&["R0", "R1", "R2", "R3"]);
        assert_eq!(mark(Some("Mon"), Some("R2"), None).place(&x, &rows), (0., 0.5, 0.5, 0.25));
    }

    #[test]
    fn ticks_read_their_json() {
        let ticks = Tick::parse_all(r#"[{"value":60,"label":"01:00"},{"value":"120","label":"02:00"}]"#);
        assert_eq!(ticks, vec![
            Tick { value: 60., label: "01:00".into() },
            Tick { value: 120., label: "02:00".into() },
        ]);
    }
}
