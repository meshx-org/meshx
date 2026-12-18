//! Phosphor icons, the set the C++ shell draws (`ui/icon.h`, `gfx/icons.cc`):
//! `third_party/icons/<variant>/<name>[-<variant>].svg`, or `MESHX_ICON_DIR`.
//! gpui draws an SVG as a mask filled with its text colour.

use std::borrow::Cow;
use std::path::PathBuf;

use gpui::{AssetSource, Rgba, SharedString, Styled, Svg, px, svg};

/// A round mark with `cuts` masked out of it (`MX_MARK`).
macro_rules! mark {
    ($cuts:expr) => {
        concat!(
            "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><mask id='m'><rect width='8' height='8' fill='#fff'/>",
            $cuts,
            "</mask><circle cx='4' cy='4' r='4' mask='url(#m)'/></svg>"
        )
    };
}

/// A cut's stroke (`MX_LINE`).
macro_rules! stroke {
    () => {
        "stroke='#000' stroke-width='1.4' stroke-linecap='round' stroke-linejoin='round' fill='none'"
    };
}

/// The shell's own marks (variant `mx`, `gfx/icons.cc`'s `kBuiltIn`): the
/// avatar's presence and status glyphs on an 8-unit grid, black where the
/// mark paints, its cuts masked away.
const MX: &[(&str, &str)] = &[
    ("presence-online", mark!("")),
    (
        "presence-busy",
        mark!(concat!(
            "<line x1='2.4' y1='2.4' x2='5.6' y2='5.6' ",
            stroke!(),
            "/>"
        )),
    ),
    (
        "presence-away",
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><path d='M4.465,0.027 A4,4 0 1 0 7.582,5.781 A3.3,3.3 0 0 1 4.465,0.027 Z'/></svg>",
    ),
    (
        "presence-focus",
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><mask id='m'><rect width='8' height='8' fill='#fff'/><circle cx='4' cy='4' r='2.67' fill='#000'/></mask><circle cx='4' cy='4' r='4' mask='url(#m)'/><circle cx='4' cy='4' r='1.33'/></svg>",
    ),
    (
        "presence-offline",
        mark!("<circle cx='4' cy='4' r='2' fill='#000'/>"),
    ),
    (
        "status-approved",
        mark!(concat!(
            "<polyline points='2.3,4.1 3.5,5.3 5.7,3' ",
            stroke!(),
            "/>"
        )),
    ),
    (
        "status-declined",
        mark!(concat!(
            "<path d='M2.7,2.7 L5.3,5.3 M5.3,2.7 L2.7,5.3' ",
            stroke!(),
            "/>"
        )),
    ),
    (
        "status-tentative",
        mark!(concat!(
            "<path d='M2.85,3.05 A1.2,1.2 0 1 1 4.55,4.1 Q4,4.4 4,4.85' ",
            stroke!(),
            "/><circle cx='4' cy='6.2' r='0.7' fill='#000'/>"
        )),
    ),
    (
        "status-warning",
        mark!(concat!(
            "<line x1='4' y1='2.2' x2='4' y2='4.1' ",
            stroke!(),
            "/><circle cx='4' cy='5.75' r='0.75' fill='#000'/>"
        )),
    ),
    (
        "status-locked",
        mark!(
            "<path d='M3,3.6 V3 a1,1 0 0 1 2,0 V3.6' stroke='#000' stroke-width='0.9' stroke-linecap='round' fill='none'/><rect x='2.3' y='3.5' width='3.4' height='2.6' rx='0.6' fill='#000'/>"
        ),
    ),
];

/// The icon files, as gpui's assets.
pub struct Icons {
    dir: PathBuf,
}

impl Icons {
    pub fn new() -> Self {
        let dir = std::env::var_os("MESHX_ICON_DIR").map_or_else(
            || {
                PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../third_party/icons"
                ))
            },
            PathBuf::from,
        );
        Self { dir }
    }
}

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        // Only the set's own files: no way out of the directory.
        if path.split('/').any(|part| part == ".." || part.is_empty()) {
            return Ok(None);
        }
        if let Some(file) = path.strip_prefix("mx/") {
            return Ok(MX
                .iter()
                .find(|(name, _)| file.strip_suffix("-mx.svg") == Some(*name))
                .map(|(_, svg)| Cow::Borrowed(svg.as_bytes())));
        }
        if let Ok(bytes) = std::fs::read(self.dir.join(path)) {
            return Ok(Some(Cow::Owned(bytes)));
        }
        // A variant this checkout lacks (only one bold file ships): its
        // regular drawing rather than nothing.
        let regular = path.split_once('/').and_then(|(variant, file)| {
            let name = file.strip_suffix(&format!("-{variant}.svg"))?;
            Some(self.dir.join("regular").join(format!("{name}.svg")))
        });
        Ok(regular
            .and_then(|path| std::fs::read(path).ok())
            .map(Cow::Owned))
    }

    /// Every file of the set: gpui's registry knows only the paths listed
    /// (each loaded when it's first drawn).
    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = MX
            .iter()
            .map(|(name, _)| format!("mx/{name}-mx.svg"))
            .filter(|file| file.starts_with(path))
            .map(Into::into)
            .collect();
        let Ok(variants) = std::fs::read_dir(&self.dir) else {
            return Ok(out);
        };
        let mut found = std::collections::BTreeMap::<String, Vec<String>>::new();
        for variant in variants.flatten() {
            let Ok(files) = std::fs::read_dir(variant.path()) else {
                continue;
            };
            let variant = variant.file_name().to_string_lossy().into_owned();
            let files = files
                .flatten()
                .map(|file| file.file_name().to_string_lossy().into_owned())
                .collect();
            found.insert(variant, files);
        }
        let regular = found.get("regular").cloned().unwrap_or_default();
        for (variant, files) in &found {
            let mut names: std::collections::BTreeSet<String> = files.iter().cloned().collect();
            // A drawing this variant lacks, by its name: `load` serves the
            // regular one.
            if variant != "regular" {
                names.extend(regular.iter().filter_map(|file| {
                    Some(format!("{}-{variant}.svg", file.strip_suffix(".svg")?))
                }));
            }
            for name in names {
                let file = format!("{variant}/{name}");
                if file.starts_with(path) {
                    out.push(file.into());
                }
            }
        }
        Ok(out)
    }
}

/// An icon's file: `regular/gear-six.svg`, `fill/gear-six-fill.svg`.
fn file(name: &str, variant: &str) -> String {
    match variant {
        "" | "regular" => format!("regular/{name}.svg"),
        variant => format!("{variant}/{name}-{variant}.svg"),
    }
}

/// The size ladder (`ui/icon.h`): inline 14, chrome 16, row 18 (the
/// default), display 24, or a number of pixels.
pub fn size(name: Option<&str>) -> f32 {
    match name {
        Some("inline") => 14.,
        Some("chrome") => 16.,
        Some("display") => 24.,
        Some(n) => n.parse().unwrap_or(18.),
        None => 18.,
    }
}

/// `name` in `variant`, `size` pixels square, in `color`.
pub fn icon(name: &str, variant: &str, size: f32, color: Rgba) -> Svg {
    svg()
        .path(file(name, variant))
        .size(px(size))
        .flex_none()
        .text_color(color)
}
