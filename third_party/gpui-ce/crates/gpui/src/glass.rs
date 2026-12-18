//! MeshX: glass, a backdrop filter that blurs what's behind an element, then
//! lenses it at the rim, tones it and lights its edge, as MeshX's
//! `gfx::PaintGlass` draws UIKit's regular glass (meshx-shell-native
//! `gfx/glass.cc`). The renderers draw it in their backdrop-blur composite
//! (`gpui_render::shaders::blur`), so wgpu, Metal and Direct3D share it.

use crate::{Bounds, Hsla, Pixels, ScaledPixels, hsla_to_rgba, transparent_black};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whose glass it is (`gfx::GlassTone`): UIKit's, or AppKit's toolbar's,
/// clear or tinted (the system's Liquid Glass setting), or its panels'
/// (`NSGlassEffectView`'s), the same over anything. Measured in
/// meshx-shell-native's docs/mac-toolbar.md.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum GlassTone {
    /// UIKit's regular glass.
    #[default]
    UIKit,
    /// AppKit's toolbar glass, clear.
    Mac,
    /// AppKit's toolbar glass, tinted.
    MacTinted,
    /// AppKit's panel glass; past a bar's height, UIKit's panel.
    MacPanel,
    /// AppKit's sidebar's (`NSSplitViewItem`'s on macOS 26): nearly opaque,
    /// a half-point rim all round. Measured in meshx-shell-native's
    /// docs/mac-sidebar.md.
    MacSidebar,
    /// AppKit's popover's (NSPopover on macOS 26): what's behind it toned
    /// and its colour kept, deeper. Measured in meshx-shell-native's
    /// tools/mac_reference/PopoverReference.swift.
    MacPopover,
}

/// What an element's glass looks like; its size comes from the element's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GlassFilter {
    /// The prominent style's colour. Transparent for plain glass.
    #[schemars(schema_with = "crate::hsla_schemar")]
    pub tint: Hsla,
    /// Toned for a dark appearance.
    pub dark: bool,
    /// Whose glass.
    pub tone: GlassTone,
    /// How far it's gone from an active window's (0 to 1): no lens, no rim,
    /// no shadow, a flatter tone.
    pub inactive: f32,
}

impl GlassFilter {
    /// Plain glass, light or dark.
    pub fn regular(dark: bool) -> Self {
        Self {
            tint: transparent_black(),
            dark,
            tone: GlassTone::UIKit,
            inactive: 0.,
        }
    }

    /// Prominent glass in `tint`.
    pub fn tinted(tint: impl Into<Hsla>, dark: bool) -> Self {
        Self {
            tint: tint.into(),
            dark,
            tone: GlassTone::UIKit,
            inactive: 0.,
        }
    }

    /// The same, `tone`'s.
    pub fn tone(mut self, tone: GlassTone) -> Self {
        self.tone = tone;
        self
    }

    /// The same, `inactive` of the way to an inactive window's.
    pub fn inactive(mut self, inactive: f32) -> Self {
        self.inactive = inactive.clamp(0., 1.);
        self
    }
}

/// A glass sized for its element, in device pixels, as the renderer takes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaledGlass {
    /// The blur, as gpui's blur radii go (twice the deviation).
    pub blur_radius: ScaledPixels,
    /// How far in from the rim the lens looks at most.
    pub lens_amount: f32,
    /// How deep from the rim the lens reaches.
    pub lens_depth: f32,
    /// A point, in device pixels.
    pub unit: f32,
    /// Straight sRGB; transparent for plain glass.
    pub tint: [f32; 4],
    /// Toned for a dark appearance.
    pub dark: bool,
    /// How it's toned (`gfx/glass.cc`'s `small`): 0 a panel's, 1 a control's
    /// (it follows what's behind), 2 a Mac's bar, 3 its tinted, 4 a Mac's
    /// panel, 5 a Mac's sidebar.
    pub kind: f32,
    /// How far it's gone from an active window's.
    pub inactive: f32,
}

/// The size `GlassFilter` is drawn at where its element's isn't known: a
/// control's, 44 points (a content filter has no glass of its own).
const DEFAULT_POINTS: f32 = 44.;

impl ScaledGlass {
    /// `glass` on an element of `bounds` (logical pixels), at `scale_factor`.
    /// The sizes follow its shorter side, as `PaintGlass` measures them.
    pub fn new(glass: &GlassFilter, bounds: Option<Bounds<Pixels>>, scale_factor: f32) -> Self {
        let points = bounds.map_or(DEFAULT_POINTS, |b| {
            f32::from(b.size.width.min(b.size.height))
        });
        let unit = scale_factor;
        let deviation = (2.5 + (points - 44.) * 0.0434).max(1.) * unit;
        let tint = hsla_to_rgba(glass.tint);
        Self {
            blur_radius: ScaledPixels(2. * deviation),
            lens_amount: (0.8 * points).min(60.) * unit,
            lens_depth: (points / 4.).min(20.) * unit,
            unit,
            tint: [tint.red, tint.green, tint.blue, tint.alpha],
            dark: glass.dark,
            // (A Mac's panel past a bar's height is UIKit's.)
            kind: match glass.tone {
                GlassTone::MacPopover => 6.,
                GlassTone::MacSidebar => 5.,
                GlassTone::MacPanel if points <= 72. => 4.,
                GlassTone::MacTinted => 3.,
                GlassTone::Mac => 2.,
                _ if points <= 72. => 1.,
                _ => 0.,
            },
            inactive: glass.inactive,
        }
    }

    /// How far past its bounds the glass reads what's behind it: the blur's
    /// reach, and the lens's.
    pub fn reach(&self, blur_cutoff: f32) -> f32 {
        blur_cutoff * self.blur_radius.0 + self.lens_amount
    }
}
