//! MeshX: a scroller's edges, a content filter that fades its content where
//! it runs past an edge, or blurs it there more the nearer the edge with a
//! wash of the page's colour over the same ramp, as MeshX's painter draws
//! `-mx-edge` (meshx-shell-native `gfx/tree_painter.cc`: `FadeEdges` and
//! `kEdgeBlurSkSL`), or goes as AppKit 26's soft scroll edge does. The
//! renderers draw it in their content-filter composite
//! (`gpui_render::shaders::blur`), so wgpu, Metal and Direct3D share it.

use crate::{Hsla, Pixels, Size, Point, hsla_to_rgba, px, transparent_black};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How an edge goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum EdgeKind {
    /// The content fades out toward the edge.
    #[default]
    Fade,
    /// The content blurs toward the edge, washed with a tint (iOS's).
    Blur,
    /// AppKit 26's soft scroll edge (`NSScrollEdgeEffectStyle.softStyle`,
    /// as Mail's list has under its toolbar; meshx-shell-native
    /// docs/rust.md): under a box whose side is a Gaussian, 0.514 of the reach
    /// in and 0.18 of it wide, the content blurred by up to 1.7 points and
    /// the page's colour at up to 0.82 over it.
    Soft,
}

/// A scroller's edges along one axis. Set on a scrolling element, the
/// element cuts them itself where its content runs past an edge (each
/// frame, from its scroll); elsewhere `start` and `end` say how far in each
/// reaches.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EdgeFilter {
    /// Faded or blurred.
    pub kind: EdgeKind,
    /// Along x, or along y.
    pub horizontal: bool,
    /// How far in an edge reaches at most; at most half the box.
    pub reach: Pixels,
    /// How far in the start's edge reaches; 0 where nothing's cut off there.
    pub start: Pixels,
    /// How far in the end's edge reaches; 0 where nothing's cut off there.
    pub end: Pixels,
    /// The blur at the very edge, a deviation.
    pub max_blur: Pixels,
    /// How much of the tint is washed over the content at the very edge.
    pub wash: f32,
    /// The wash's colour.
    #[schemars(schema_with = "crate::hsla_schemar")]
    pub tint: Hsla,
}

/// How far content must have run past an edge for it to be cut (`EdgeEffect::after`).
const AFTER: f32 = 1.;

impl EdgeFilter {
    /// Edges that fade out over `reach`.
    pub fn fade(horizontal: bool, reach: Pixels) -> Self {
        Self {
            kind: EdgeKind::Fade,
            horizontal,
            reach,
            start: reach,
            end: reach,
            max_blur: px(12.),
            wash: 0.55,
            tint: transparent_black(),
        }
    }

    /// AppKit 26's soft edges over `reach`, washed with `tint` (the page's
    /// colour).
    pub fn soft(horizontal: bool, reach: Pixels, tint: impl Into<Hsla>) -> Self {
        Self {
            kind: EdgeKind::Soft,
            max_blur: px(1.7),
            wash: 0.82,
            tint: tint.into(),
            ..Self::fade(horizontal, reach)
        }
    }

    /// Edges that blur over `reach`, washed with `tint` (the page's colour).
    pub fn blur(horizontal: bool, reach: Pixels, tint: impl Into<Hsla>) -> Self {
        Self {
            kind: EdgeKind::Blur,
            tint: tint.into(),
            ..Self::fade(horizontal, reach)
        }
    }

    /// Whether neither edge is cut.
    pub fn is_identity(&self) -> bool {
        self.start <= Pixels::ZERO && self.end <= Pixels::ZERO
    }

    /// The same, cut where a scroller's `content` runs past its `view`,
    /// `scrolled` along it (`CutEdges`): each edge reaches at most half the view.
    pub fn cut(mut self, view: Size<Pixels>, content: Size<Pixels>, scrolled: Point<Pixels>) -> Self {
        let (view, content, pos) = if self.horizontal {
            (view.width, content.width, scrolled.x)
        } else {
            (view.height, content.height, scrolled.y)
        };
        let (view, content, pos) = (f32::from(view), f32::from(content).max(f32::from(view)), f32::from(pos));
        let reach = px(f32::from(self.reach).min(view / 2.).max(0.));
        self.start = if pos > AFTER { reach } else { Pixels::ZERO };
        self.end = if pos + view < content - AFTER { reach } else { Pixels::ZERO };
        self
    }
}

/// An edge in device pixels, as the renderer takes it; its box is its element's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaledEdge {
    /// 1 faded, 2 blurred, 3 AppKit's soft.
    pub kind: f32,
    /// Along x, or along y.
    pub horizontal: bool,
    /// How far in the start's edge reaches; 0: not cut.
    pub start: f32,
    /// How far in the end's edge reaches; 0: not cut.
    pub end: f32,
    /// The blur at the very edge, a deviation, in device pixels (as gpui's
    /// blur radii go).
    pub max_blur: f32,
    /// How much of the tint at the very edge.
    pub wash: f32,
    /// Straight sRGB.
    pub tint: [f32; 4],
}

impl ScaledEdge {
    /// `edge` at `scale_factor`.
    pub fn new(edge: &EdgeFilter, scale_factor: f32) -> Self {
        let tint = hsla_to_rgba(edge.tint);
        Self {
            kind: match edge.kind {
                EdgeKind::Fade => 1.,
                EdgeKind::Blur => 2.,
                EdgeKind::Soft => 3.,
            },
            horizontal: edge.horizontal,
            start: f32::from(edge.start) * scale_factor,
            end: f32::from(edge.end) * scale_factor,
            max_blur: f32::from(edge.max_blur) * scale_factor,
            wash: edge.wash,
            tint: [tint.red, tint.green, tint.blue, tint.alpha],
        }
    }

    /// The blur it needs, as gpui's blur radii go: none for a fade.
    pub fn blur_radius(&self) -> f32 {
        if self.kind > 1.5 { self.max_blur } else { 0. }
    }
}
