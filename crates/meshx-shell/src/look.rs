//! Which of the design system's looks the window takes, and which glass the
//! system asks for, as the C++ shell decides them (`app/shell/shell_traits.cc`'s
//! `PlatformLook` and `GlassIsTinted`).
//!
//! On a desktop it's MeshX's own look, as the C++ shell's; `MX_LOOK` names
//! layers instead (`MX_LOOK="apple macos"`: a Mac's, its Liquid Glass
//! included). `MX_GLASS=tinted` asks for the less see-through glass, else on
//! macOS the system's Appearance > Liquid Glass setting does.

use tokens::{LookLayer, Traits};

/// The look's layers: `MX_LOOK`'s names (`apple macos`, `material android`),
/// else MeshX's own (none).
pub fn platform_look() -> Vec<LookLayer> {
    let Some(names) = identity::dev_setting("MX_LOOK") else {
        return Vec::new();
    };
    names
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|name| !name.is_empty())
        .filter_map(|name| {
            let layer = LookLayer::ALL.into_iter().find(|layer| layer.name() == name);
            if layer.is_none() {
                log::warn!("MX_LOOK: no look layer {name:?}");
            }
            layer
        })
        .collect()
}

/// Whether the glass is the tinted one: `MX_GLASS`, else the system's
/// setting (macOS: `NSGlassDiffusionSetting`, clear when 0 or never set).
pub fn glass_is_tinted() -> bool {
    if let Some(glass) = identity::dev_setting("MX_GLASS") {
        return glass == "tinted";
    }
    system_glass_tinted()
}

#[cfg(target_os = "macos")]
fn system_glass_tinted() -> bool {
    use core_foundation_sys::base::Boolean;
    use core_foundation_sys::preferences::{
        CFPreferencesAppSynchronize, CFPreferencesGetAppIntegerValue, kCFPreferencesAnyApplication,
    };
    use core_foundation_sys::string::{CFStringCreateWithBytes, kCFStringEncodingUTF8};
    use core_foundation_sys::base::{CFRelease, kCFAllocatorDefault};
    let key = b"NSGlassDiffusionSetting";
    // SAFETY: CoreFoundation's C API, with a string made here and released
    // here; `set` outlives the call that writes it.
    unsafe {
        let name = CFStringCreateWithBytes(kCFAllocatorDefault, key.as_ptr(), key.len() as _, kCFStringEncodingUTF8, 0);
        if name.is_null() {
            return false;
        }
        CFPreferencesAppSynchronize(kCFPreferencesAnyApplication);
        let mut set: Boolean = 0;
        let value = CFPreferencesGetAppIntegerValue(name, kCFPreferencesAnyApplication, &mut set);
        CFRelease(name.cast());
        set != 0 && value != 0
    }
}

#[cfg(not(target_os = "macos"))]
fn system_glass_tinted() -> bool {
    false
}

/// `traits` with the look and the glass the platform asks for.
pub fn apply(traits: Traits) -> Traits {
    let mut traits = traits.with_look(&platform_look());
    traits.tinted = traits.look != 0 && glass_is_tinted();
    traits
}

/// The glass a `Glass` token names, as gpui draws it (`gfx::PaintGlass`'s
/// tones), flat to `inactive` (1 in a window that isn't the active one);
/// none for none. iOS 27's isn't ported: it's UIKit's.
pub fn glass(
    traits: &Traits,
    inactive: f32,
    token: &tokens::WordToken<tokens::adaptive::Glass>,
) -> Option<gpui::GlassFilter> {
    use gpui::GlassTone;
    use tokens::adaptive::Glass;
    let tone = match token.get(traits)? {
        Glass::None => return None,
        Glass::Regular | Glass::Regular27 => GlassTone::UIKit,
        Glass::RegularMac => GlassTone::Mac,
        Glass::TintedMac => GlassTone::MacTinted,
        Glass::PanelMac => GlassTone::MacPanel,
        Glass::SidebarMac => GlassTone::MacSidebar,
    };
    Some(gpui::GlassFilter::regular(traits.is_dark()).tone(tone).inactive(inactive))
}

/// A bar's button or group on its glass (`components/bar.cc`'s
/// `AddPlatter`): the toolbar's glass, its corners the items', and its
/// shadow, 8 down; none where the look's bar has no glass, nor a shadow in
/// an inactive window.
pub fn on_platter<E: gpui::Styled>(element: E, traits: &Traits, inactive: f32) -> E {
    use gpui::{point, px};
    use tokens::adaptive::{glass as g, toolbar};
    let Some(glass) = glass(traits, inactive, &toolbar::PLATTER_GLASS) else {
        return element;
    };
    let shadow = crate::yel::paint(toolbar::PLATTER_SHADOW.color(traits).fade(1. - inactive));
    element
        .rounded(px(toolbar::ITEM_RADIUS.px(traits).unwrap_or(6.)))
        .glass(glass)
        .shadow(vec![gpui::BoxShadow {
            color: shadow.into(),
            offset: point(px(0.), px(8.)),
            // The token's is CSS's blur, twice gpui's deviation.
            blur_radius: px(g::SHADOW_BLUR.px(traits).unwrap_or(36.) / 2.),
            spread_radius: px(0.),
            inset: false,
        }])
}
