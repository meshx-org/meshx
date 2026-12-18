//! The MeshX shell in Rust, on gpui-ce. For now one window: a toolbar of
//! MeshX glass over content, in MeshX's tokens, to show the stack builds and
//! draws.
//!
//! The theme is Settings' Appearance (`settings.rs`), kept in the device's
//! settings; `MESHX_THEME` picks one by name (`light`, `dark-dimmed`, …)
//! for this run. MeshX's default is dark. On Linux the toolbar takes the titlebar's place and the
//! window draws its own frame (`frame.rs`); `MESHX_TITLEBAR=1` brings the
//! system's back.
//!
//! The open workspace (`workspace.rs`: this device's, a cloud one, or
//! query-demo's in development) lists its apps; the sidebar's selector opens
//! them (`apps.rs`, `app_picker.rs`), each a yel app in the window
//! (`yel.rs`): its nav in a sidebar, its title and actions in the toolbar.
//! `meshx-shell <id | app.wasm> [uri]` (or `MX_YEL_APP`) opens one first.
//!
//! Signed out, sign-in covers the window (`sign_in.rs`, `account.rs`) until
//! there's a workspace to open; `MX_DEV_TOKEN` skips it.

mod a11y;
mod account;
mod app_picker;
mod apps;
mod cull;
mod frame;
mod handles;
mod html;
mod icons;
mod layers;
mod look;
mod network;
mod region;
mod scrollbar;
mod settings;
mod sidebar;
mod sign_in;
mod ui;
mod workspace;
mod yel;

use frame::{Caption, Frame};
use a11y::Reachable;
use gpui::{
    AnimationExt, AnyElement, App, Bounds, Context, Entity, Render, SharedString,
    TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowOptions, div, point,
    prelude::*, px, size,
};
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use gpui::LinuxWindowBackground;
use tokens::{Traits, adaptive, colors};
use std::rc::Rc;
use yel::{AppView, paint};

struct Shell {
    traits: Traits,
    /// The window's own focus, on its page: where keys go when no control
    /// has focus (Tab among them), and where focus returns when the control
    /// that had it goes.
    focus: gpui::FocusHandle,
    caption: Caption,
    sidebar_caption: Caption,
    /// What to run: the app's build on disk, and where to open it.
    source: Option<(String, runtime::Intent)>,
    app: Option<Entity<AppView>>,
    /// Who's signed in; none when this launch doesn't sign in
    /// (`MX_DEV_TOKEN`).
    signed: Option<account::Signed>,
    /// Sign-in, over everything, while it's open.
    sign_in: Option<Entity<sign_in::SignInScreen>>,
    switcher_open: bool,
    sidebar: sidebar::Sidebar,
    /// Which workspace is open, and its services once they answer.
    place: workspace::Place,
    connection: Option<workspace::Connection>,
    /// What the page says while there's no app: starting, or why not.
    status: Option<String>,
    /// Counts connects and opens: an answer for an older one is dropped.
    turn: u64,
    /// The apps the selector lists (the registry's), and the open one's id.
    apps: Vec<apps::ShellApp>,
    current: Option<String>,
    /// A build named on the command line, listed first as its own.
    extra: Option<apps::ShellApp>,
    /// What the command line asked to open, until the apps are known.
    wanted: Option<(String, Option<runtime::Intent>)>,
    picker: app_picker::Picker,
    settings: settings::Settings,
    /// The shell's own panes' scrolls, for their bars.
    panes: Panes,
    /// The open app's main and detail regions, as views (`region.rs`): for
    /// the app entity they draw.
    regions: Option<(gpui::EntityId, Entity<region::Region>, Entity<region::Region>)>,
}

#[derive(Default)]
struct Panes {
    main: Rc<scrollbar::Scroll>,
    detail: Rc<scrollbar::Scroll>,
    sidebar: Rc<scrollbar::Scroll>,
    /// How tall the app's second row (`app-toolbar`) was in the bar over
    /// the main pane, last frame: the pane's page starts below it too.
    subbar: Rc<std::cell::Cell<f32>>,
}

impl Shell {
    /// Tab and Shift+Tab: the next control, or the one before, in the order
    /// they're drawn. Settings keeps focus inside it, as a browser's modal
    /// does; the app list closes, as a select's does (its rows go by the
    /// arrow keys).
    fn step_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_closed();
        cx.notify();
        let inside = self.settings.open.then(|| self.settings.focus.clone());
        let start = window.focused(cx);
        // Each stop at most once round: no stop inside, or none at all, ends it.
        for _ in 0..1024 {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            let now = window.focused(cx);
            let Some(inside) = &inside else { return };
            if inside.contains_focused(window, cx) || now == start {
                return;
            }
        }
    }

    fn new(
        traits: Traits,
        prefs: settings::Prefs,
        store: runtime::settings::Scope,
        app: Option<(String, Option<runtime::Intent>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The frame shows whether the window's active, and its state.
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        test_clicks(window, cx);
        a11y_dump(window, cx);
        cx.set_global(region::Look(traits));
        let signed = account::Signed::load();
        let place = workspace::Place::initial(signed.is_some());
        // Not a stop, but in the order before every one, so Tab from it
        // goes to the first.
        let focus = cx.focus_handle().tab_index(isize::MIN);
        window.focus(&focus, cx);
        cx.on_focus_lost(window, |shell, window, cx| window.focus(&shell.focus, cx))
            .detach();
        // Every key, before bindings (`EventRouter::OnKey`): Escape dismisses
        // the top layer, whatever it is (`layers.rs`), before anything under
        // it hears the key; any other key, or an Escape with nothing open, is
        // told to the app's field with focus.
        let this = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "escape" && layers::escape(window, cx) {
                cx.stop_propagation();
                return;
            }
            let app = this.upgrade().and_then(|shell| shell.read(cx).app.clone());
            if let Some(app) = app {
                app.update(cx, |view, cx| view.key_down(&event.keystroke, window, cx));
            }
        })
        .detach();
        let mut shell = Self {
            focus,
            traits,
            caption: Caption::default(),
            panes: Panes::default(),
            regions: None,
            sidebar_caption: Caption::default(),
            source: None,
            app: None,
            signed,
            sign_in: None,
            switcher_open: false,
            sidebar: sidebar::Sidebar::new(
                adaptive::sidebar::WIDTH.px(&traits).unwrap_or(sidebar::DEFAULT_WIDTH),
                cx,
            ),
            place,
            connection: None,
            status: None,
            turn: 0,
            apps: Vec::new(),
            current: None,
            extra: None,
            wanted: None,
            picker: app_picker::Picker::new(cx),
            settings: settings::Settings::new(prefs, store, cx),
        };
        if let Some((what, intent)) = app {
            if std::path::Path::new(&what).is_file() {
                shell.extra = Some(apps::from_build(std::path::Path::new(&what)));
                let id = shell.extra.as_ref().map(|a| a.id.clone()).unwrap_or_default();
                shell.wanted = Some((id, intent));
            } else {
                shell.wanted = Some((what, intent));
            }
        }
        let signed_out = shell.place == workspace::Place::Cloud
            && shell
                .signed
                .as_ref()
                .is_none_or(|signed| signed.accounts.current_workspace().is_none());
        if signed_out {
            // Nothing opens under it until there's a workspace.
            shell.show_sign_in(false, cx);
        } else {
            shell.connect(cx);
        }
        shell
    }

    /// Opens `place`'s workspace: its services, then its apps.
    pub(crate) fn go_to(&mut self, place: workspace::Place, cx: &mut Context<Self>) {
        self.place = place;
        self.current = None;
        self.connect(cx);
    }

    /// Reaches the open workspace's services (starting this device's) and
    /// lists its apps, then opens the one asked for, the one open, or the
    /// first that runs here.
    pub(crate) fn connect(&mut self, cx: &mut Context<Self>) {
        self.turn += 1;
        let turn = self.turn;
        self.app = None;
        self.connection = None;
        self.status = Some(match self.place {
            workspace::Place::ThisDevice => "Starting this device's workspace…".into(),
            _ => "Connecting…".into(),
        });
        let cloud = self
            .signed
            .as_ref()
            .and_then(|signed| workspace::CloudSide::of(&signed.accounts, signed.secrets.clone()));
        let place = self.place.clone();
        let task = sign_in::runtime().spawn(async move {
            let connection = workspace::connect(&place, cloud).await?;
            let listed = apps::list(&connection).await;
            Ok::<_, String>((connection, listed))
        });
        cx.spawn(async move |this, cx| {
            let answer = task.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |shell, cx| {
                if shell.turn != turn {
                    return;
                }
                match answer {
                    Ok((connection, listed)) => {
                        log::info!("workspace: {} at {}", connection.name, connection.registry);
                        shell.apps = match listed {
                            Ok(listed) => listed,
                            Err(e) => {
                                log::error!("apps: {e}");
                                shell.status = Some(format!("The workspace's apps can't be listed: {e}"));
                                Vec::new()
                            }
                        };
                        if let Some(extra) = &shell.extra {
                            shell.apps.insert(0, extra.clone());
                        }
                        shell.connection = Some(connection);
                        shell.open_first(cx);
                    }
                    Err(e) => {
                        log::error!("workspace: {e}");
                        shell.status = Some(format!("The workspace can't be reached: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Once the apps are known: what the command line asked for, else the
    /// one that was open, else the first that runs here.
    fn open_first(&mut self, cx: &mut Context<Self>) {
        let (what, intent) = match self.wanted.take() {
            Some((what, intent)) => (Some(what), intent),
            None => (self.current.take(), None),
        };
        let app = what
            .as_deref()
            .and_then(|what| {
                let found = apps::find(&self.apps, what);
                if found.is_none() {
                    log::error!("app: the workspace has no app {what}");
                }
                found
            })
            .or_else(|| self.apps.iter().find(|a| a.runs_here))
            .cloned();
        match app {
            Some(app) => self.open(app, intent, cx),
            None => {
                if self.status.as_deref().is_none_or(|s| s.ends_with('…')) {
                    self.status = Some("The workspace has no app that opens here.".into());
                }
            }
        }
    }

    /// (Re)starts the open app, with what it may reach now (the open
    /// workspace's grants and account, `network.rs`; its store,
    /// `workspace.rs`).
    /// The open app's main and detail regions, made for it once.
    fn regions_for(
        &mut self,
        app: &Entity<AppView>,
        cx: &mut Context<Self>,
    ) -> (Entity<region::Region>, Entity<region::Region>) {
        if let Some((id, main, detail)) = &self.regions
            && *id == app.entity_id()
        {
            return (main.clone(), detail.clone());
        }
        let (main_scroll, detail_scroll) = (self.panes.main.clone(), self.panes.detail.clone());
        let subbar = self.panes.subbar.clone();
        let main = cx.new(|cx| region::Region::new(app.clone(), "main", "app-main", Some(gpui::Role::Main), main_scroll, subbar, cx));
        let detail = cx.new(|cx| {
            region::Region::new(app.clone(), "app-detail", "app-detail", None, detail_scroll, Rc::default(), cx)
        });
        self.regions = Some((app.entity_id(), main.clone(), detail.clone()));
        (main, detail)
    }

    fn restart_app(&mut self, cx: &mut Context<Self>) -> bool {
        self.app = None;
        let Some((path, intent)) = self.source.clone() else {
            cx.notify();
            return false;
        };
        let app = self.current.as_deref().and_then(|id| apps::find(&self.apps, id)).cloned();
        match yel::Prepared::load(&path, app.as_ref().map(|a| a.short_id().to_string())) {
            Ok(prepared) => {
                // This device's and development's grants are the registry's;
                // a cloud workspace's, its directory's.
                let grants = app.as_ref().map_or(&[][..], |a| &a.grants[..]);
                let network = match self.connection.as_ref().and_then(|c| c.policy_for(grants)) {
                    Some(policy) => policy,
                    None => {
                        let signed_in = self.signed.as_ref().map(|signed| (&signed.accounts, signed.secrets.clone()));
                        network::policy_for(&prepared.name, signed_in)
                    }
                };
                log::info!("network: {} may reach {}", prepared.name, if network.endpoints.is_empty() {
                    "nothing".to_string()
                } else {
                    network.endpoints.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")
                });
                let store = self.connection.as_ref().and_then(workspace::Connection::store_link);
                let view = cx.new(|cx| AppView::start(prepared, intent, network, store, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                self.app = Some(view);
                self.status = None;
            }
            Err(e) => {
                log::error!("app: {path} won't open: {e:#}");
                self.status = Some(format!("The app won't open: {e:#}"));
            }
        }
        cx.notify();
        self.app.is_some()
    }

    /// Fetches `app`'s build (or takes the one kept), then opens it in the
    /// open one's place; if it won't open, the one before stays
    /// (`WorkspaceController::OpenInPlace`).
    fn open(&mut self, app: apps::ShellApp, intent: Option<runtime::Intent>, cx: &mut Context<Self>) {
        if !app.runs_here {
            log::warn!("app: {} has no build a native shell runs", app.id);
            return;
        }
        let Some(connection) = self.connection.clone() else {
            return;
        };
        self.turn += 1;
        let turn = self.turn;
        if self.app.is_none() {
            self.status = Some(format!("Opening {}…", app.name));
        }
        let fetched = app.clone();
        let task = sign_in::runtime().spawn(async move { apps::component(&connection, &fetched).await });
        cx.spawn(async move |this, cx| {
            let answer = task.await.unwrap_or_else(|e| Err(apps::NoBuild::Failed(e.to_string())));
            let _ = this.update(cx, |shell, cx| {
                if shell.turn != turn {
                    return;
                }
                let path = match answer {
                    Ok(path) => path,
                    Err(e) => {
                        log::error!("app: {e}");
                        let unpublished = matches!(e, apps::NoBuild::NotPublished(_));
                        if unpublished && let Some(listed) = shell.apps.iter_mut().find(|a| a.id == app.id) {
                            // Faded in the selector from now on.
                            listed.runs_here = false;
                        }
                        if shell.app.is_none() {
                            shell.status = Some(e.to_string());
                            if unpublished {
                                // Nothing's open yet: the next that runs here.
                                shell.open_first(cx);
                            }
                        }
                        cx.notify();
                        return;
                    }
                };
                log::info!("app: {} -> {}", shell.current.as_deref().unwrap_or(""), app.id);
                let before = (shell.source.clone(), shell.current.clone(), shell.traits.accent);
                let intent = intent.unwrap_or_else(|| home_intent(&app));
                shell.source = Some((path.to_string_lossy().into_owned(), intent));
                shell.current = Some(app.id.clone());
                shell.traits.accent = apps::accent_trait(Some(&app));
                cx.set_global(region::Look(shell.traits));
                if !shell.restart_app(cx) && before.0.is_some() {
                    log::error!("app: {} won't open; back to {}", app.id, before.1.as_deref().unwrap_or("none"));
                    (shell.source, shell.current, shell.traits.accent) = before;
                    cx.set_global(region::Look(shell.traits));
                    shell.restart_app(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens `id`, chosen in the selector.
    pub(crate) fn choose_app(&mut self, id: &str, cx: &mut Context<Self>) {
        self.picker_closed();
        cx.notify();
        if self.current.as_deref() == Some(id) {
            return;
        }
        if let Some(app) = self.apps.iter().find(|a| a.id == id).cloned() {
            self.open(app, None, cx);
        }
    }
}

/// Where an app opens: its home, or where its build says.
fn home_intent(app: &apps::ShellApp) -> runtime::Intent {
    if app.home.is_empty() {
        runtime::Intent::default()
    } else {
        runtime::Intent::view(app.home.clone())
    }
}

/// `MESHX_TEST_CLICKS="915,34;85,194;wheel:600,400,-300;type:a@b.c;key:enter"`:
/// left clicks the shell gives itself at those window points, wheel turns
/// (`wheel:x,y,dy`, dy in pixels, negative scrolls down), text typed into
/// what's focused (`type:`), keys pressed (`key:`, gpui's names), a
/// double-click (`double:x,y`), the pointer moved there (`hover:x,y`), and a
/// drag in parts (`press:x,y`, `move:x,y` with the button held,
/// `release:x,y`); `wait` does nothing for a turn. One every
/// `MESHX_TEST_CLICK_MS` (default 1500), through gpui's own dispatch. For
/// testing on a desktop someone is using: gpui reads X11's pointer through
/// XInput2, which can't be sent to one window alone, and nothing here
/// reaches the display.
/// `MESHX_A11Y_DUMP=<file>`: the accessibility tree built with no screen
/// reader connected, written there as JSON whenever it changes (`a11y.rs`).
fn a11y_dump(window: &mut Window, cx: &mut Context<Shell>) {
    let Some(path) = a11y::dump_path() else {
        return;
    };
    window.set_a11y_forced(true);
    cx.spawn_in(window, async move |_, cx| {
        let mut last = 0;
        loop {
            cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            let Ok(tree) = cx.update(|window, _| {
                let frame = window.a11y_frame_number();
                (frame != last).then(|| (frame, window.debug_a11y_tree_json()))
            }) else {
                return;
            };
            if let Some((frame, Some(json))) = tree {
                last = frame;
                if let Err(e) = std::fs::write(&path, json) {
                    log::warn!("MESHX_A11Y_DUMP {}: {e}", path.display());
                }
            }
        }
    })
    .detach();
}

fn test_clicks(window: &mut Window, cx: &mut Context<Shell>) {
    let Ok(spec) = std::env::var("MESHX_TEST_CLICKS") else {
        return;
    };
    let every = std::env::var("MESHX_TEST_CLICK_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .unwrap_or(1500);
    enum Step {
        Click(gpui::Point<gpui::Pixels>, usize),
        Wheel(gpui::Point<gpui::Pixels>, f32),
        Keys(Vec<String>),
        Hover(gpui::Point<gpui::Pixels>),
        Press(gpui::Point<gpui::Pixels>),
        Move(gpui::Point<gpui::Pixels>),
        Release(gpui::Point<gpui::Pixels>),
        Wait,
    }
    let numbers = |rest: &str| -> Vec<f32> { rest.split(',').filter_map(|n| n.trim().parse().ok()).collect() };
    let steps: Vec<Step> = spec
        .split(';')
        .filter_map(|step| {
            let step = step.trim();
            if let Some(text) = step.strip_prefix("type:") {
                let keys = text.chars().map(|c| if c == ' ' { "space".to_string() } else { c.to_string() });
                return Some(Step::Keys(keys.collect()));
            }
            if let Some(key) = step.strip_prefix("key:") {
                return Some(Step::Keys(vec![key.to_string()]));
            }
            if step == "wait" {
                return Some(Step::Wait);
            }
            let (kind, rest) = step.split_once(':').unwrap_or(("click", step));
            let n = numbers(rest);
            let at = point(px(*n.first()?), px(*n.get(1)?));
            Some(match kind {
                "click" => Step::Click(at, 1),
                "double" => Step::Click(at, 2),
                "wheel" => Step::Wheel(at, *n.get(2)?),
                "hover" => Step::Hover(at),
                "press" => Step::Press(at),
                "move" => Step::Move(at),
                "release" => Step::Release(at),
                _ => return None,
            })
        })
        .collect();
    cx.spawn_in(window, async move |_, cx| {
        let modifiers = gpui::Modifiers::default();
        let button = gpui::MouseButton::Left;
        let moved = |position, pressed_button| {
            gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent { position, pressed_button, modifiers })
        };
        let down = |position, click_count| {
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            })
        };
        let up = |position, click_count| {
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent { button, position, modifiers, click_count })
        };
        for step in steps {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(every))
                .await;
            let events: Vec<gpui::PlatformInput> = match step {
                Step::Wait => continue,
                Step::Keys(keys) => {
                    log::info!("test keys {keys:?}");
                    let _ = cx.update(|window, cx| {
                        for key in keys {
                            match gpui::Keystroke::parse(&key) {
                                Ok(keystroke) => {
                                    window.dispatch_keystroke(keystroke, cx);
                                }
                                Err(error) => log::warn!("test key {key:?}: {error:?}"),
                            }
                        }
                    });
                    continue;
                }
                Step::Wheel(position, dy) => {
                    log::info!("test wheel at {position:?} by {dy}");
                    vec![
                        moved(position, None),
                        gpui::PlatformInput::ScrollWheel(gpui::ScrollWheelEvent {
                            position,
                            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(dy))),
                            modifiers,
                            touch_phase: gpui::TouchPhase::Moved,
                        }),
                    ]
                }
                Step::Click(position, count) => {
                    log::info!("test click at {position:?} ({count})");
                    let mut events = vec![moved(position, None)];
                    for n in 1..=count {
                        events.extend([down(position, n), up(position, n)]);
                    }
                    events
                }
                Step::Hover(position) => {
                    log::info!("test hover at {position:?}");
                    vec![moved(position, None)]
                }
                Step::Press(position) => {
                    log::info!("test press at {position:?}");
                    vec![moved(position, None), down(position, 1)]
                }
                Step::Move(position) => {
                    log::info!("test drag to {position:?}");
                    vec![moved(position, Some(button))]
                }
                Step::Release(position) => {
                    log::info!("test release at {position:?}");
                    vec![moved(position, Some(button)), up(position, 1)]
                }
            };
            // A window behind others gets no frames, so a step lays one out
            // first: its hitboxes are then what the last step left, and the
            // press lands on what is drawn now.
            let _ = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                for event in events {
                    window.dispatch_event(event, cx);
                }
            });
        }
    })
    .detach();
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let traits = self.traits;
        let dark = traits.is_dark();
        let bar = adaptive::toolbar::HEIGHT.px(&traits).unwrap_or(44.);
        frame::place_traffic_lights(window, bar);
        let frame = Frame::update(window);
        let chrome = Chrome {
            traits: &traits,
            scale: window.scale_factor(),
            bar,
            leading: frame.controls_right,
            trailing: frame::controls_width(frame, window),
            inactive: if window.is_window_active() { 0. } else { 1. },
        };
        let look = sign_in::Look { t: &traits };
        let account = self.account_row(&look, cx);
        let switcher = self.switcher(&look, window, cx);
        let side = self.sidebar_parts(&chrome, cx);
        let selector = self.app_selector(&chrome, cx);
        let on_settings: Option<Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>> = Some(Box::new(
            cx.listener(|shell, _: &gpui::ClickEvent, window, cx| shell.open_settings(window, cx)),
        ));
        let regions = self.app.clone().map(|app| self.regions_for(&app, cx));
        let page = match (&self.sign_in, &self.app) {
            (Some(screen), _) => div().size_full().relative().child(screen.clone()).child(
                // The window's to drag by its top, as by a titlebar.
                self.caption.apply(
                    frame,
                    div().id("sign-in-bar").absolute().top_0().left_0().right_0().h(px(bar)),
                ),
            ),
            (None, None) => chrome.layout(
                Parts {
                    selector,
                    sidebar_scroll: self.panes.sidebar.clone(),
                    title: chrome.title("MeshX"),
                    main: chrome.note(self.status.as_deref().unwrap_or("Choose an app to open."), true),
                    account,
                    on_settings,
                    ..Parts::default()
                },
                side,
                frame,
                &self.caption,
                &self.sidebar_caption,
            ),
            (None, Some(app)) => {
                let (main_region, detail_region) = regions.expect("an app has its regions");
                let on_subbar = subbar_measured(&self.panes.subbar, &main_region);
                let draw = yel::Draw::new(app, &traits, cx)
                    .with_overlay_top(bar)
                    .culling((!window.is_a11y_active()).then(|| window.viewport_size()));
                let title = draw.region("app-title");
                let title = if title.is_empty() {
                    chrome.title(draw.title())
                } else {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .children(title)
                        .into_any_element()
                };
                let note = draw
                    .stopped()
                    .map(|why| format!("The app stopped: {why}"))
                    .or_else(|| draw.waiting().map(str::to_string));
                let main = match note {
                    Some(note) => chrome.note(&note, false),
                    // Its pane and what's in it are a view (`region.rs`).
                    None => main_region.cached(gpui::StyleRefinement::default().size_full()).into_any_element(),
                };
                // The detail scrolls in its own pane, as `main` does.
                let detail = detail_region.cached(gpui::StyleRefinement::default().size_full()).into_any_element();
                let layout = self
                    .current
                    .as_deref()
                    .and_then(|id| apps::find(&self.apps, id))
                    .map_or(apps::Layout::TwoColumn, |a| a.layout_for(&app.read(cx).location));
                chrome
                    .layout(
                        Parts {
                            layout,
                            selector,
                            sidebar_scroll: self.panes.sidebar.clone(),
                            tools: draw.region("app-action"),
                            search: draw.region("app-search"),
                            nav: draw.region("app-nav"),
                            leading: Group::of(&draw, "app-leading"),
                            title,
                            actions: Group::of(&draw, "app-actions"),
                            toolbar_row: draw.region("app-toolbar"),
                            on_subbar: Some(on_subbar),
                            main,
                            detail_actions: Group::of(&draw, "app-detail-actions"),
                            detail,
                            account,
                            on_settings,
                        },
                        side,
                        frame,
                        &self.caption,
                        &self.sidebar_caption,
                    )
                    .children(draw.region("overlay"))
            }
        };
        let page = page
            .text_color(paint(colors::fg::DEFAULT.resolve(&traits)))
            .children(switcher)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .child(frame::window_controls(frame, window, dark, bar, a11y::ring(&traits))),
            )
            .children(self.settings_layer(window, cx))
            .track_focus(&self.focus)
            .on_action(cx.listener(|shell, _: &a11y::FocusNext, window, cx| shell.step_focus(true, window, cx)))
            .on_action(cx.listener(|shell, _: &a11y::FocusPrev, window, cx| shell.step_focus(false, window, cx)));
        frame::framed(
            frame,
            window,
            paint(colors::bg::DEFAULT.resolve(&traits)),
            dark,
            page,
        )
    }
}

/// What the shell's frame holds of an app.
struct Parts {
    /// How it's framed, for the screen it's on.
    layout: apps::Layout,
    /// The app selector, in the sidebar's bar.
    selector: AnyElement,
    /// The app's primary action, over its nav (`app-action`).
    tools: Vec<AnyElement>,
    /// Its search, under the action (`app-search`).
    search: Vec<AnyElement>,
    nav: Vec<AnyElement>,
    /// The toolbar's start (`app-leading`).
    leading: Group,
    /// The toolbar's middle: the app's `app-title`, or its name.
    title: AnyElement,
    /// The toolbar's end (`app-actions`).
    actions: Group,
    /// What shapes the content (`app-toolbar`: a list's views, its filters,
    /// its display options), a second row under the toolbar: on the Mac in
    /// the bar, over its edge's line, as Finder's list header is; elsewhere
    /// the pane's first row, ruled off, as the web shell's.
    toolbar_row: Vec<AnyElement>,
    /// Told the second row's height in a bar over the pane, each frame.
    on_subbar: Option<Rc<dyn Fn(f32, &mut gpui::App)>>,
    /// What the pane shows.
    main: AnyElement,
    /// Three columns: the open item's toolbar (`app-detail-actions`) and
    /// what its pane shows (`app-detail`).
    detail_actions: Group,
    detail: AnyElement,
    /// Who's signed in, at the sidebar's foot.
    account: Option<AnyElement>,
    /// What the foot's Settings row does: opens Settings.
    on_settings: Option<Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static>>,
    /// The sidebar's scroll, kept from frame to frame, for its bar.
    sidebar_scroll: Rc<scrollbar::Scroll>,
}

/// What the bar over the main pane tells of its second row's height: kept
/// for the pane, which is drawn again (after this frame) when it changes.
fn subbar_measured(height: &Rc<std::cell::Cell<f32>>, pane: &Entity<region::Region>) -> Rc<dyn Fn(f32, &mut gpui::App)> {
    let (height, pane) = (height.clone(), pane.downgrade());
    Rc::new(move |now, cx| {
        if (height.get() - now).abs() < 0.5 {
            return;
        }
        height.set(now);
        let pane = pane.clone();
        cx.defer(move |cx| {
            if let Some(pane) = pane.upgrade() {
                pane.update(cx, |_, cx| cx.notify());
            }
        });
    })
}

/// A group of the bar's: its items, and what its platter pads them by.
#[derive(Default)]
struct Group {
    items: Vec<AnyElement>,
    /// How many items it shows, and whether the first and the last are (or
    /// hold) controls.
    shown: usize,
    starts_with_control: bool,
    ends_with_control: bool,
}

impl Group {
    fn of(draw: &yel::Draw<'_>, region: &str) -> Self {
        let (shown, starts_with_control, ends_with_control) = draw.region_ends(region);
        Self { items: draw.region(region), shown, starts_with_control, ends_with_control }
    }
}

impl Default for Parts {
    fn default() -> Self {
        Self {
            layout: apps::Layout::TwoColumn,
            selector: div().into_any_element(),
            tools: Vec::new(),
            search: Vec::new(),
            nav: Vec::new(),
            leading: Group::default(),
            title: div().into_any_element(),
            actions: Group::default(),
            toolbar_row: Vec::new(),
            on_subbar: None,
            main: div().into_any_element(),
            detail_actions: Group::default(),
            detail: div().into_any_element(),
            account: None,
            on_settings: None,
            sidebar_scroll: Rc::default(),
        }
    }
}

/// The shell's frame, as the C++ shell builds it on the desktop
/// (`app/window/sidebar.cc`, `app/window/app_area.cc`): a sidebar flush to
/// the window (its bar with the app selector and the toggle, a rule, the
/// app's nav scrolling, the shell's own rows at its foot), a divider with a
/// grip, and the content column: the toolbar (the title in its middle, the
/// app's actions at its end), then the pane, framed 6px in with 12px
/// corners, which scrolls. Three columns (`apps::Layout`) narrow the
/// content column to 384 and put a rule and the detail column (its own bar
/// and framed pane) beside it; Settings rules the bar off and leaves the
/// pane unframed.
struct Chrome<'a> {
    traits: &'a Traits,
    /// Device pixels to a logical one, for what's drawn to the pixel.
    scale: f32,
    /// The toolbar's height.
    bar: f32,
    /// Where the system's window controls end over the bars' start (macOS's
    /// traffic lights); 0: there are none there.
    leading: f32,
    /// Room the window controls take at the toolbar's end.
    trailing: f32,
    /// 1 in a window that isn't the active one: its glass goes flat
    /// (docs/mac-toolbar.md, "An inactive window").
    inactive: f32,
}

/// The toolbars' horizontal inset (`sidebar.cc`'s `kInset`).
const INSET: f32 = 12.;

/// The list's column in three columns (`app_area.cc`'s `kContentWidth`,
/// three-column.svelte's `calc(var(--spacing) * 96)`).
const CONTENT_WIDTH: f32 = 384.;

impl Chrome<'_> {
    fn color(&self, token: &tokens::ColorToken) -> gpui::Rgba {
        paint(token.resolve(self.traits))
    }

    fn faded(&self, token: &tokens::ColorToken, alpha: f32) -> gpui::Rgba {
        paint(token.resolve(self.traits).fade(alpha))
    }

    fn len(&self, token: &tokens::LengthToken, fallback: f32) -> f32 {
        token.px(self.traits).unwrap_or(fallback)
    }

    /// Whether the bars are over their panes, which scroll under them
    /// (`toolbar.over`): the Mac's.
    fn bars_over(&self) -> bool {
        adaptive::toolbar::OVER.get(self.traits) == Some(adaptive::PositionType::Absolute)
    }

    /// A bar over its pane (`BarOver`), and the band of the pane it covers
    /// (`PaneUnder`'s hard edge): what scrolls under it blurred, under the
    /// page's colour, with a hairline along its foot. It goes after the
    /// pane, so it sees what the pane drew. AppKit 26's band shows at rest
    /// too (`toolbar.edge-after`). iOS 27's lightens and darkens rather than
    /// only blurring: here it's the Mac's.
    fn bar_over<E: Styled>(&self, bar: E) -> E {
        if !self.bars_over() {
            return bar;
        }
        let bar = bar.absolute().top_0().left_0().right_0();
        if !matches!(
            adaptive::toolbar::EDGE_KIND.get(self.traits),
            Some(adaptive::EdgeEffectKind::Hard | adaptive::EdgeEffectKind::Hard27)
        ) {
            return bar;
        }
        // gpui's blur is CSS's radius, twice the deviation.
        let blur = 2. * self.len(&adaptive::toolbar::EDGE_BLUR, 0.);
        let tint = paint(adaptive::toolbar::EDGE_TINT.color(self.traits));
        let line = paint(adaptive::toolbar::EDGE_LINE.color(self.traits));
        bar.backdrop_blur(px(blur)).bg(tint).border_b_1().border_color(line)
    }

    /// A bar's button or group on its glass (`look::on_platter`).
    fn on_platter<E: Styled>(&self, element: E) -> E {
        look::on_platter(element, self.traits, self.inactive)
    }

    /// A lengths token as CSS sides: top, right, bottom, left.
    fn sides(&self, token: &tokens::LengthsToken) -> [f32; 4] {
        let v: Vec<f32> = token
            .items(self.traits)
            .iter()
            .map(|v| v.px(self.traits).unwrap_or(0.))
            .collect();
        match v.as_slice() {
            [all] => [*all; 4],
            [y, x] => [*y, *x, *y, *x],
            [t, x, b] => [*t, *x, *b, *x],
            [t, r, b, l, ..] => [*t, *r, *b, *l],
            [] => [0.; 4],
        }
    }

    /// The app's name in the toolbar's middle (`text-heading-16
    /// font-medium`).
    fn title(&self, name: &str) -> AnyElement {
        div()
            .id("title")
            .role(gpui::Role::Heading)
            .aria_level(1)
            .aria_label(name.to_string())
            .text_size(px(self.len(&adaptive::toolbar::TITLE_SIZE, 16.)))
            .font_weight(gpui::FontWeight(
                adaptive::toolbar::TITLE_WEIGHT.get(self.traits),
            ))
            .line_height(px(24.))
            .whitespace_nowrap()
            .child(SharedString::from(name.to_string()))
            .into_any_element()
    }

    /// A line in the pane, for no app or one that isn't running.
    fn note(&self, text: &str, centered: bool) -> AnyElement {
        let note = div()
            .text_color(self.color(&colors::fg::MUTED))
            .child(SharedString::from(text.to_string()));
        if centered {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(note)
                .into_any_element()
        } else {
            div().p(px(24.)).child(note).into_any_element()
        }
    }

    /// A shell row at the sidebar's foot (`sidebar.cc`'s `Row`).
    fn row(&self, icon: &str, label: &'static str) -> gpui::Stateful<gpui::Div> {
        let [pt, pr, pb, pl] = self.sides(&adaptive::nav_item::PADDING);
        div()
            .id(label)
            .role(gpui::Role::Button)
            .reachable(a11y::ring(self.traits))
            .aria_label(label)
            .h(px(self.len(&adaptive::nav_item::HEIGHT, 28.)))
            .pt(px(pt))
            .pr(px(pr))
            .pb(px(pb))
            .pl(px(pl))
            .flex()
            .items_center()
            .gap(px(self.len(&adaptive::nav_item::GAP, 8.)))
            .rounded(px(self.len(&adaptive::nav_item::RADIUS, 6.)))
            .text_size(px(self.len(&adaptive::nav_item::FOOT_SIZE, 13.)))
            .font_weight(gpui::FontWeight(
                adaptive::nav_item::FOOT_WEIGHT.get(self.traits),
            ))
            .line_height(px(18.))
            .text_color(self.faded(&colors::fg::DEFAULT, 0.8))
            .hover_style({
                let (bg, fg) = (
                    self.color(&colors::bg::MUTED),
                    self.color(&colors::fg::DEFAULT),
                );
                move |row| row.bg(bg).text_color(fg)
            })
            .child(icons::icon(
                icon,
                "",
                self.len(&adaptive::nav_item::ICON_SIZE, 18.),
                self.color(&colors::fg::DEFAULT),
            ))
            .child(div().flex_1().min_w_0().whitespace_nowrap().child(label))
    }

    fn layout(
        &self,
        parts: Parts,
        side: sidebar::SidebarParts,
        frame: Frame,
        caption: &Caption,
        sidebar_caption: &Caption,
    ) -> gpui::Div {
        let t = self.traits;
        let width = side.width;
        let floating = side.peek != sidebar::Peek::Hidden;
        let button = self.len(&adaptive::toolbar::BUTTON_SIZE, 28.);
        let rule = paint(adaptive::sidebar::RULE.color(t));
        let border = self.color(&colors::border::DEFAULT);
        let [group_y, group_x, ..] = self.sides(&adaptive::nav_item::GROUP_PADDING);

        // The sidebar's bar: the selector up to the toggle. Where the window
        // controls float over the bar's start (macOS's traffic lights), the
        // selector takes a row of its own under the bar's rule, as the C++
        // shell's (`app_area.cc`), and the bar holds the controls and the
        // toggle.
        let in_bar = self.leading <= 0.;
        let (bar_selector, row_selector) = if in_bar {
            (Some(parts.selector), None)
        } else {
            (None, Some(div().flex_none().pt(px(12.)).px(px(12.)).child(parts.selector)))
        };
        let sidebar_bar = sidebar_caption
            .apply(frame, div().id("sidebar-bar"))
            .h(px(self.bar))
            .flex_none()
            .flex()
            .items_center()
            .pl(px(INSET))
            .pr(px(INSET + button + 8.))
            .children(bar_selector);
        // Above the nav: the app's primary action, then its search (on a
        // wide window, the app's field alone: the magnifier and the clear
        // button are a compact window's, `search-field.icon`/`.clear`).
        let tools = (!parts.tools.is_empty() || !parts.search.is_empty()).then(|| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(8.))
                .pt(px(12.))
                .px(px(12.))
                .when(!parts.tools.is_empty(), |d| {
                    d.child(div().flex_none().flex().flex_col().children(parts.tools))
                })
                .when(!parts.search.is_empty(), |d| {
                    d.child(div().id("app-search").flex_none().flex().flex_col().children(parts.search))
                })
        });
        let rail = div()
            .id("sidebar")
            .role(gpui::Role::Navigation)
            .aria_label("Sidebar")
            .w(px(width))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(sidebar_bar)
            .child(div().h(px(1.)).flex_none().bg(rule))
            .children(row_selector)
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&parts.sidebar_scroll.handle)
                    .flex()
                    .flex_col()
                    .children(tools)
                    .child(div().flex_none().flex().flex_col().children(parts.nav))
                    .child(scrollbar::Scrollbar::new(
                        parts.sidebar_scroll.clone(),
                        gpui::Axis::Vertical,
                        yel::Ink(&t).color("fg.default"),
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .py(px(group_y))
                    .px(px(group_x))
                    .border_t_1()
                    .border_color(rule)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(parts.account)
                    .child(
                        self.row("gear-six", "Settings")
                            .when_some(parts.on_settings, |row, open| row.on_click(open)),
                    ),
            );
        // Docked, the rail sits in the row, flush to the window, its edge a
        // hairline over its content (brighter while the grip's active).
        // Revealed, it's lifted out as a panel floating 6px in, with the
        // overlays' ring and two shadows, sliding in from the window's edge.
        // Closed, it's gone.
        let edge = if side.active {
            self.faded(&colors::fg::DEFAULT, 0.3)
        } else {
            border
        };
        // A Mac's (`sidebar.panel-*`): a glass panel 8 in from the window's
        // top, start and foot, its corners concentric with the window's,
        // over the page; its column keeps the room. Its shadow is on the
        // page alone, as AppKit's: none on the window's edge beside it.
        let [panel_top, panel_end, panel_foot, panel_start] = self.sides(&adaptive::sidebar::PANEL_MARGIN);
        let panel_glass = look::glass(&t, self.inactive, &adaptive::sidebar::PANEL_GLASS);
        let (docked, panel) = if let Some(mut glass) = panel_glass.filter(|_| side.open && !floating) {
            glass.tint = gpui::rgb_to_hsla(paint(adaptive::sidebar::PANEL_TINT.color(t)));
            let radius = self.len(&adaptive::sidebar::PANEL_RADIUS, 0.);
            let blur = self.len(&adaptive::sidebar::PANEL_SHADOW_BLUR, 0.);
            let shadow = gpui::BoxShadow {
                color: paint(adaptive::sidebar::PANEL_SHADOW.color(t)).into(),
                offset: point(px(0.), px(self.len(&adaptive::sidebar::PANEL_SHADOW_Y, 0.))),
                // The token's is CSS's blur, twice gpui's deviation.
                blur_radius: px(blur / 2.),
                spread_radius: px(0.),
                inset: false,
            };
            let edge = panel_start + width;
            // The clip starts 2 under the panel: gpui paints nothing of an
            // element wholly outside its clip, the shadow included.
            let shade = div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(edge - 2.))
                .w(px(blur * 2.))
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top(px(panel_top))
                        .bottom(px(panel_foot))
                        .left(px(2. - width))
                        .w(px(width))
                        .rounded(px(radius))
                        .shadow(vec![shadow]),
                );
            let panel = rail
                .absolute()
                .top(px(panel_top))
                .bottom(px(panel_foot))
                .left(px(panel_start))
                .rounded(px(radius))
                .glass(glass)
                .occlude();
            let panel = div().absolute().inset_0().child(shade).child(panel).into_any_element();
            let column = div().id("sidebar-column").w(px(edge + panel_end)).h_full().flex_none();
            (Some(column), Some(panel))
        } else if floating {
            let leaving = side.peek == sidebar::Peek::Leaving;
            let radius = self.len(&adaptive::toolbar::PANE_RADIUS, 12.);
            let panel = rail
                .absolute()
                .top(px(sidebar::FRAME))
                .bottom(px(sidebar::FRAME))
                .left(px(sidebar::FRAME))
                .rounded(px(radius))
                .bg(self.color(&colors::bg::DEFAULT))
                .border_1()
                .border_color(self.color(&colors::border::OVERLAY))
                .shadow(vec![
                    gpui::BoxShadow {
                        color: gpui::hsla(0., 0., 0., 0.5).into(),
                        // CSS's 0 16 40 -12 and 0 2 8: gpui takes half the blur.
                        offset: point(px(0.), px(16.)),
                        blur_radius: px(20.),
                        spread_radius: px(-12.),
                        inset: false,
                    },
                    gpui::BoxShadow {
                        color: gpui::hsla(0., 0., 0., 0.25).into(),
                        offset: point(px(0.), px(2.)),
                        blur_radius: px(4.),
                        spread_radius: px(0.),
                        inset: false,
                    },
                ])
                .occlude()
                .with_animation(
                    gpui::ElementId::NamedInteger("sidebar-slide".into(), side.slide),
                    gpui::Animation::new(std::time::Duration::from_millis(
                        adaptive::motion::PANEL.millis(t) as u64,
                    ))
                    .with_easing(gpui::ease_out_quint()),
                    move |panel, delta| {
                        let shown = if leaving { 1. - delta } else { delta };
                        panel
                            .opacity(shown)
                            .left(px(sidebar::FRAME - 16. * (1. - shown)))
                    },
                )
                .into_any_element();
            (None, Some(panel))
        } else if side.open {
            let docked = rail
                .relative()
                .h_full()
                .flex_none()
                .child(div().absolute().inset_0().border_r_1().border_color(edge));
            (Some(docked), None)
        } else {
            (None, None)
        };

        // The divider: no width of its own but a pixel, its grip centred on
        // the gap to the pane. It shows while the rail's docked, and for the
        // whole of a drag.
        let divider = side.grip.map(|grip| {
            div()
                .relative()
                .w(px(1.))
                .mr(px(self.len(&adaptive::toolbar::DIVIDER_MARGIN, 0.)))
                .h_full()
                .flex_none()
                .child(grip)
        });

        let three = parts.layout == apps::Layout::ThreeColumn;
        let settings = parts.layout == apps::Layout::Settings;
        // A group of the bar's (`AddPlatter`); an empty one has no surface.
        // A text at an end sits further in, and several controls a little
        // (`FollowBars`).
        let platter = |group: Group| {
            let pad = |control: bool| {
                if !control {
                    self.len(&adaptive::toolbar::TEXT_INSET, 0.)
                } else if group.shown > 1 {
                    self.len(&adaptive::toolbar::PLATTER_PADDING, 0.)
                } else {
                    0.
                }
            };
            let (left, right) = (pad(group.starts_with_control), pad(group.ends_with_control));
            (!group.items.is_empty()).then(|| {
                self.on_platter(div())
                    .h(px(self.len(&adaptive::toolbar::PLATTER_HEIGHT, 28.)))
                    .pl(px(left))
                    .pr(px(right))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(self.len(&adaptive::toolbar::PLATTER_GAP, 4.)))
                    .children(group.items)
            })
        };
        // The window controls sit over the window's end: the detail bar's,
        // in three columns, else this one's.
        let trailing = if three { 0. } else { self.trailing };

        // The toolbar: `grid-cols-[1fr_auto_1fr]`, so the title stays
        // centred whatever the sides hold.
        let over = self.bars_over();
        let toolbar = caption
            .apply(frame, div().id("toolbar"))
            .role(gpui::Role::Toolbar)
            .h(px(self.bar))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .pl(px(sidebar::toolbar_start(
                side.open,
                if sidebar::paneled(&t) { sidebar::mac_toggle(false, button).0 } else { button },
                self.leading,
                sidebar::paneled(&t),
            )))
            .pr(px(INSET + trailing))
            .when(settings, |bar| bar.border_b_1().border_color(border))
            .child(
                div()
                    .flex_grow(adaptive::toolbar::LEADING_GROW.get(t))
                    .flex_basis(px(0.))
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .children(platter(parts.leading)),
            )
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .px(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(parts.title),
            )
            .child(
                div()
                    .flex_1()
                    .flex_basis(px(0.))
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .children(platter(parts.actions)),
            );
        // The second row (`app-toolbar`), its rows 8 apart. On the Mac it's
        // in the bar, inset as the bar's items are, the bar's edge (its blur,
        // tint and line) under both rows; its height goes to the pane, whose
        // page starts below it.
        let has_row = !parts.toolbar_row.is_empty();
        let row = div()
            .id("app-toolbar")
            .flex()
            .flex_col()
            .gap(px(8.))
            .min_w_0()
            .children(parts.toolbar_row);
        let (toolbar, pane_row) = if over {
            let row = row.when(has_row, |row| row.px(px(INSET)).pb(px(8.)));
            let measured = div().flex().flex_col().child(row).when_some(parts.on_subbar, |d, told| {
                d.on_children_prepainted(move |bounds, _, cx| {
                    told(bounds.first().map_or(0., |b| f32::from(b.size.height)), cx);
                })
            });
            let bars = self
                .bar_over(div().id("toolbar-bars"))
                .flex()
                .flex_col()
                .child(toolbar)
                .child(measured);
            (bars.into_any_element(), None)
        } else {
            let row = has_row.then(|| {
                row.flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(border)
            });
            (toolbar.into_any_element(), row)
        };
        let [mt, mr, mb, ml] = self.sides(&adaptive::toolbar::PANE_MARGIN);
        // A pane framed 6px in with 12px corners (`FramePane`), or, for
        // Settings, the whole column.
        let pane = |framed: bool, child: AnyElement| {
            let pane = div().flex_1().min_h_0().overflow_hidden().child(child);
            if framed {
                pane.mt(px(mt))
                    .mr(px(mr))
                    .mb(px(mb))
                    .ml(px(ml))
                    .rounded(px(self.len(&adaptive::toolbar::PANE_RADIUS, 12.)))
                    .border(px(self.len(&adaptive::toolbar::PANE_EDGE, 1.)))
                    .border_color(border)
            } else {
                pane
            }
        };
        let content = div()
            .id("app-content-column")
            .when(three, |c| c.w(px(CONTENT_WIDTH)).flex_none())
            .when(!three, |c| c.flex_1())
            .min_w_0()
            .h_full()
            .relative()
            .flex()
            .flex_col();
        // Elsewhere the second row is the pane's first, as the web shell's.
        let main = match pane_row {
            Some(row) => div()
                .size_full()
                .flex()
                .flex_col()
                .child(row)
                .child(div().flex_1().min_h_0().child(parts.main))
                .into_any_element(),
            None => parts.main,
        };
        // Over its pane, the bar goes after it (`BarOver`).
        let content = if over {
            content.child(pane(!settings, main)).child(toolbar)
        } else {
            content.child(toolbar).child(pane(!settings, main))
        };
        // The list's column, a rule, then the open item's: its bar spans
        // the column with no title (`mx-3 h-full items-center gap-1`).
        let detail = three.then(|| {
            // Over its pane, it spans the column, its items inset.
            let over = self.bars_over();
            let bar = self
                .bar_over(caption.apply(frame, div().id("detail-toolbar")))
                .role(gpui::Role::Toolbar)
                .h(px(self.bar))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .when(over, |bar| bar.pl(px(INSET)).pr(px(INSET + self.trailing)))
                .when(!over, |bar| bar.ml(px(INSET)).mr(px(INSET + self.trailing)))
                .children(platter(parts.detail_actions));
            let column = div()
                .id("app-detail-column")
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .flex()
                .flex_col();
            let column = if over {
                column.child(pane(true, parts.detail)).child(bar)
            } else {
                column.child(bar).child(pane(true, parts.detail))
            };
            [
                div().w(px(1.)).h_full().flex_none().bg(border).into_any_element(),
                column.into_any_element(),
            ]
        });

        div()
            .size_full()
            .relative()
            .flex()
            .flex_row()
            .text_size(px(14.))
            .children(docked)
            .children(divider)
            .child(content)
            .children(detail.into_iter().flatten())
            .children(panel)
            .child(side.toggle)
            .child(side.watch)
    }
}

fn main() {
    // The store's reconciler logs every statement at info: warnings will do.
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,meshx_query_store=warn,wash_runtime=warn,tracing::span=warn"),
    )
    .init();
    // The look (`MX_LOOK`) and its glass, as the C++ shell's `ComputeTraits`.
    let mut traits = look::apply(Traits::default());
    let store = runtime::settings::Settings::shared().scope("shell");
    let mut prefs = settings::Prefs::load(&store);
    if let Ok(name) = std::env::var("MESHX_THEME") {
        match tokens::find_theme(&name) {
            Some(theme) => prefs = settings::Prefs::from_theme(theme),
            None => eprintln!("MESHX_THEME: no theme {name:?}; using the default"),
        }
    }
    traits.theme = prefs.effective(settings::system_dark());

    // `meshx-shell <app.wasm | id> [uri]`, else `MX_YEL_APP`.
    let mut args = std::env::args().skip(1);
    let app = args
        .next()
        .or_else(|| std::env::var("MX_YEL_APP").ok().filter(|a| !a.is_empty()))
        .map(|what| (what, args.next().map(runtime::Intent::view)));

    gpui_platform::application()
        .with_assets(icons::Icons::new())
        .run(move |cx: &mut App| {
            // The text fields' keys, then sign-in's Enter over them.
            cx.bind_keys(
                gpui_elements::editable_text::actions::default_bindings()
                    .as_keybindings(Some(gpui_elements::editable_text::actions::DEFAULT_INPUT_CONTEXT)),
            );
            sign_in::bind_keys(cx);
            yel::bind_keys(cx);
            // Tab over the fields' own Tab, so bound after them.
            a11y::bind_keys(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let system_titlebar = std::env::var("MESHX_TITLEBAR").is_ok_and(|flag| flag == "1");
            // `MX_WINDOW_SIZE=1120x720`, as the C++ shell takes it.
            let asked = std::env::var("MX_WINDOW_SIZE").ok().and_then(|s| {
                let (w, h) = s.split_once('x')?;
                Some(size(px(w.parse().ok()?), px(h.parse().ok()?)))
            });
            // The sign-in's size, until there's a workspace to open.
            let opens = app.is_some() || std::env::var_os("MX_WORKSPACE").is_some() || std::env::var_os("MX_DEV_TOKEN").is_some();
            let window_size = asked.unwrap_or(if opens {
                size(px(1120.), px(720.))
            } else {
                size(px(480.), px(560.))
            });
            let bounds = Bounds::centered(None, window_size, cx);
            // macOS: no titlebar, the macOS 26 look (as the C++ shell's
            // `controls_bar_height`): the content fills the window, the
            // traffic lights float over the sidebar's bar, centred in it
            // (`frame::place_traffic_lights` puts them exactly once they're
            // there), and the bars move the window themselves (`Caption`).
            let inline_controls = cfg!(target_os = "macos") && !system_titlebar;
            let bar = adaptive::toolbar::HEIGHT.px(&traits).unwrap_or(44.);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("MeshX Shell".into()),
                        appears_transparent: inline_controls,
                        traffic_light_position: inline_controls
                            .then(|| point(px(frame::CONTROLS_INSET), px(frame::traffic_lights_top(bar, 14.)))),
                        // macOS 26's toolbar window's corners, Finder's.
                        unified_toolbar: inline_controls,
                    }),
                    app_owns_titlebar_drag: inline_controls,
                    // Linux: the toolbar's the titlebar, and the frame is drawn
                    // with a shadow round it where the alpha shows.
                    window_decorations: (!system_titlebar).then_some(WindowDecorations::Client),
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    linux_window_background: LinuxWindowBackground::Transparent,
                    ..Default::default()
                },
                move |window, cx| cx.new(|cx| Shell::new(traits, prefs, store.clone(), app, window, cx)),
            )
            .expect("failed to open the shell window");
        });
}
