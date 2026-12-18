//! The busy mark (`gfx/spinner_content.cc`).

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement as _, RenderOnce, Rgba, Stateful, Window,
    prelude::*, px,
};

use super::{Over, put_over, takes_over_and_children};
use crate::yel::faded;

/// When spinners started turning: all of them turn together.
static SPINNER_EPOCH: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

/// Eight blades round a centre, each fading from 0.85 to 0.25 a beat after
/// the one before, once a second, in `color`. xs, sm, md, lg: 14, 16, 18,
/// 22px.
#[derive(IntoElement)]
pub struct Spinner {
    base: Stateful<Div>,
    size: f32,
    color: Rgba,
    children: Vec<AnyElement>,
    over: Option<Over>,
}

impl Spinner {
    pub fn new(base: Stateful<Div>, size: &str, color: Rgba) -> Self {
        let size = match size {
            "xs" => 14.,
            "md" => 18.,
            "lg" => 22.,
            _ => 16.,
        };
        Self { base, size, color, children: Vec::new(), over: None }
    }
}

takes_over_and_children!(Spinner);

impl RenderOnce for Spinner {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (size, color) = (self.size, self.color);
        let start = *SPINNER_EPOCH;
        let art = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let em = f32::from(bounds.size.width.min(bounds.size.height));
                let seconds = start.elapsed().as_secs_f64();
                let (cx, cy) = (
                    f32::from(bounds.origin.x) + 0.4875 * em,
                    f32::from(bounds.origin.y) + 0.4875 * em,
                );
                for i in 1..=8 {
                    let phase = (seconds + (14 - i) as f64 / 8.).rem_euclid(1.);
                    let alpha = if phase < 0.5 {
                        0.85 - 1.2 * phase
                    } else {
                        0.25
                    } as f32;
                    let turn = std::f32::consts::FRAC_PI_4 * i as f32;
                    let (sin, cos) = turn.sin_cos();
                    // The blade, 0.125em by 0.325em rounded 0.0625em (half
                    // its width: round ends), 0.325em out from the centre.
                    let (r, h, out) = (0.0625 * em, 0.1625 * em, 0.325 * em);
                    let (top, bottom) = (-h - out + r, h - out - r);
                    const STEPS: usize = 8;
                    let arc = |from: f32, centre: f32| {
                        (0..=STEPS).map(move |k| {
                            let a = from + std::f32::consts::PI * k as f32 / STEPS as f32;
                            (r * a.cos(), centre + r * a.sin())
                        })
                    };
                    let outline: Vec<(f32, f32)> = arc(std::f32::consts::PI, top)
                        .chain(arc(0., bottom))
                        .collect();
                    let mut path = gpui::PathBuilder::fill();
                    for (k, (x, y)) in outline.iter().enumerate() {
                        let at =
                            gpui::point(px(cx + x * cos - y * sin), px(cy + x * sin + y * cos));
                        if k == 0 {
                            path.move_to(at);
                        } else {
                            path.line_to(at);
                        }
                    }
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, faded(color, alpha));
                    }
                }
                window.request_animation_frame();
            },
        )
        .size(px(size));
        put_over(self.base.flex_none().size(px(size)).child(art).children(self.children), self.over)
    }
}
