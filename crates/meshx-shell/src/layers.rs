//! What's open over the page, as the C++ shell's layers are: a tooltip, a
//! menu or select, the app picker, the account switcher, a dialog or sheet,
//! settings, a drag. Each says so when it opens ([`opened`]), with how to
//! tell it's still open and how to dismiss it. Escape dismisses the top one
//! ([`escape`]) before a field or anything under it hears the key
//! (`EventRouter::OnKey`, `EventRouter::CloseTopLayer`).
//!
//! A layer closed some other way (a click outside it, the app closing its
//! dialog, the element that held it gone) needn't say so: it answers
//! `open` false and is dropped the next time the stack is looked at.

use std::rc::Rc;

use gpui::{App, Global, Window};

/// Where a layer is drawn, the top last. Within a tier, the one opened last
/// is on top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Over the page: the app's dialogs, sheets and menus, a drag, the
    /// shell's own menus (the app picker, the account switcher).
    Page,
    /// Settings, drawn over everything the page has.
    Shell,
    /// A tooltip, over everything.
    Hint,
}

/// Which layer an entry is: opening one again moves it to the top.
pub type Key = (&'static str, u64);

/// The most kept: those that closed without being looked at go first.
const MOST: usize = 64;

/// Layers in the order they opened, each with what it carries.
struct Stack<T>(Vec<(Key, Tier, T)>);

impl<T> Default for Stack<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Stack<T> {
    /// `key` opened: on top of its tier, wherever it was before.
    fn push(&mut self, key: Key, tier: Tier, item: T) {
        self.0.retain(|(at, _, _)| *at != key);
        if self.0.len() >= MOST {
            self.0.remove(0);
        }
        self.0.push((key, tier, item));
    }

    /// The one on top: the highest tier, and in it the one opened last.
    fn top(&self) -> Option<&T> {
        self.0.iter().enumerate().max_by_key(|(at, (_, tier, _))| (*tier, *at)).map(|(_, (_, _, item))| item)
    }
}

/// A layer: whether it's still open, and how to dismiss it.
struct Layer {
    open: Box<dyn Fn(&App) -> bool>,
    dismiss: Rc<dyn Fn(&mut Window, &mut App)>,
}

#[derive(Default)]
struct Layers(Stack<Layer>);

impl Global for Layers {}

/// Layer `key` opened in `tier`. `open` tells whether it still is; `dismiss`
/// closes it, or asks its owner to (an app decides whether its dialog
/// closes). It may be called while its owner is being updated, so it reads
/// nothing.
pub fn opened(
    cx: &mut App,
    key: Key,
    tier: Tier,
    open: impl Fn(&App) -> bool + 'static,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
) {
    let layer = Layer { open: Box::new(open), dismiss: Rc::new(dismiss) };
    cx.default_global::<Layers>().0.push(key, tier, layer);
}

/// Escape: dismisses the top layer still open. Whether there was one. It's
/// called outside any entity's update, as a layer's `open` reads its owner.
pub fn escape(window: &mut Window, cx: &mut App) -> bool {
    let mut stack = std::mem::take(&mut cx.default_global::<Layers>().0);
    stack.0.retain(|(_, _, layer)| (layer.open)(cx));
    let top = stack.top().map(|layer| layer.dismiss.clone());
    // Any opened while they were read go above them.
    let added = std::mem::replace(&mut cx.default_global::<Layers>().0, stack);
    for (key, tier, layer) in added.0 {
        cx.default_global::<Layers>().0.push(key, tier, layer);
    }
    let Some(dismiss) = top else {
        return false;
    };
    // It stays until it says it's closed: an app may keep its dialog open.
    dismiss(window, cx);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_is_the_highest_tier_then_the_latest() {
        let mut stack = Stack::default();
        assert_eq!(stack.top(), None);
        stack.push(("dialog", 1), Tier::Page, "dialog");
        stack.push(("settings", 0), Tier::Shell, "settings");
        // Settings is over the page, though the menu opened after it.
        stack.push(("menu", 2), Tier::Page, "menu");
        assert_eq!(stack.top(), Some(&"settings"));
        stack.push(("tooltip", 3), Tier::Hint, "tooltip");
        assert_eq!(stack.top(), Some(&"tooltip"));
        stack.0.retain(|(_, tier, _)| *tier == Tier::Page);
        assert_eq!(stack.top(), Some(&"menu"));
    }

    #[test]
    fn opening_again_goes_to_the_top() {
        let mut stack = Stack::default();
        stack.push(("menu", 1), Tier::Page, 1);
        stack.push(("menu", 2), Tier::Page, 2);
        stack.push(("menu", 1), Tier::Page, 1);
        assert_eq!(stack.0.len(), 2);
        assert_eq!(stack.top(), Some(&1));
    }

    #[test]
    fn it_keeps_the_latest_few() {
        let mut stack = Stack::default();
        for at in 0..(MOST as u64 + 10) {
            stack.push(("dialog", at), Tier::Page, at);
        }
        assert_eq!(stack.0.len(), MOST);
        assert_eq!(stack.top(), Some(&(MOST as u64 + 9)));
        assert_eq!(stack.0[0].2, 10);
    }
}
