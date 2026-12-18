//! Who's signed in, in the shell: loading the accounts, signing in (the
//! screen in `sign_in.rs`), switching workspace, adding one, signing out (the
//! C++ shell's `AccountService` and `AccountSwitcher`).
//!
//! Every launch signs in, as the C++ shell's does, unless `MX_DEV_TOKEN` (a
//! development account that signs every request) is set. The switcher opens
//! from the account row at the sidebar's foot.

use std::sync::Arc;

use crate::a11y::Reachable;
use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use identity::{Accounts, SecretStore};
use tokens::adaptive::shell_screen as ss;

use crate::Shell;
use crate::workspace::Place;

/// The workspace on this machine, in the switcher.
const THIS_DEVICE: &str = "This device";
use crate::sign_in::{Look, SignInEvent, SignInScreen, how_signed_in};

/// The signed-in accounts, and the store their tokens are in.
pub struct Signed {
    pub accounts: Accounts,
    pub secrets: Arc<dyn SecretStore>,
}

impl Signed {
    /// None: this launch doesn't sign in (`MX_DEV_TOKEN`).
    pub fn load() -> Option<Self> {
        if identity::dev_setting("MX_DEV_TOKEN").is_some() {
            log::warn!("identity: MX_DEV_TOKEN is set: no sign-in");
            return None;
        }
        let file = Accounts::default_file();
        // No file, no one's signed in: the keyring isn't opened until someone
        // signs in.
        let secrets: Arc<dyn SecretStore> = if file.exists() {
            identity::secrets::system_store()
        } else {
            Arc::new(LazyStore::default())
        };
        let mut accounts = Accounts::new(file, secrets.clone());
        accounts.load();
        Some(Self { accounts, secrets })
    }
}

/// The system's store, opened when it's first needed.
#[derive(Default)]
struct LazyStore(std::sync::OnceLock<Arc<dyn SecretStore>>);

impl LazyStore {
    fn store(&self) -> &Arc<dyn SecretStore> {
        self.0.get_or_init(identity::secrets::system_store)
    }
}

impl SecretStore for LazyStore {
    fn save(&self, key: &str, value: &str) -> bool {
        self.store().save(key, value)
    }
    fn load(&self, key: &str) -> Option<String> {
        self.store().load(key)
    }
    fn delete(&self, key: &str) {
        self.store().delete(key)
    }
    fn keys(&self) -> Vec<String> {
        self.store().keys()
    }
}

impl Shell {
    /// Shows sign-in over the window. `cancellable`: someone's signed in
    /// already (adding a workspace).
    pub(crate) fn show_sign_in(&mut self, cancellable: bool, cx: &mut Context<Self>) {
        let traits = self.traits;
        let screen = cx.new(|cx| SignInScreen::new(traits, cancellable, cx));
        cx.subscribe(&screen, |shell, _, event: &SignInEvent, cx| match event {
            SignInEvent::Cancelled => {
                shell.sign_in = None;
                cx.notify();
            }
            SignInEvent::Done(done) => shell.signed_in(done, cx),
        })
        .detach();
        self.switcher_open = false;
        self.sign_in = Some(screen);
        cx.notify();
    }

    fn signed_in(&mut self, done: &crate::sign_in::Done, cx: &mut Context<Self>) {
        let Some(signed) = self.signed.as_mut() else {
            return;
        };
        if !signed.accounts.add(done.identity.clone(), &done.tokens, &done.workspace) {
            log::warn!("identity: the secret store wouldn't keep the tokens; not signed in");
            return;
        }
        log::info!("identity: signed in at {}", done.identity.host);
        self.sign_in = None;
        self.go_to(Place::Cloud, cx);
    }

    fn choose_workspace(&mut self, identity: String, workspace: String, cx: &mut Context<Self>) {
        self.switcher_open = false;
        if let Some(signed) = self.signed.as_mut()
            && signed.accounts.choose(&identity, &workspace)
        {
            self.go_to(Place::Cloud, cx);
        }
        cx.notify();
    }

    /// Signs the open workspace's identity out: its refresh token revoked at
    /// the provider (in the background, where it can), then forgotten here.
    fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.switcher_open = false;
        let Some(signed) = self.signed.as_mut() else {
            return;
        };
        let Some(who) = signed.accounts.current_identity().cloned() else {
            return;
        };
        let id = who.id();
        if let Some(tokens) = signed.accounts.load_tokens(&id) {
            crate::sign_in::runtime().spawn(async move {
                let http: Arc<dyn identity::Http> = Arc::new(identity::web::Client::new());
                let oidc = identity::OidcClient::new(http, &who.issuer, &who.client, None);
                if let Ok(provider) = oidc.discover().await {
                    let revoked = oidc.revoke(&provider, &tokens.refresh).await;
                    log::info!("identity: signed out at {}{}", who.host, if revoked { "" } else { " (not revoked there)" });
                }
            });
        }
        signed.accounts.sign_out(&id);
        if self.place != Place::Cloud {
            // This device's workspace stays open.
        } else if signed.accounts.current_workspace().is_none() {
            self.app = None;
            self.show_sign_in(false, cx);
        } else {
            self.go_to(Place::Cloud, cx);
        }
        cx.notify();
    }

    /// The account row at the sidebar's foot: the open workspace, and whose.
    pub(crate) fn account_row(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let accounts = &self.signed.as_ref()?.accounts;
        let who = accounts.current_identity()?;
        let (name, color) = match self.place {
            Place::Cloud => {
                let workspace = accounts.current_workspace()?;
                (workspace.name.clone(), workspace.color.clone())
            }
            Place::ThisDevice => (THIS_DEVICE.to_string(), String::new()),
            Place::Development => ("Development".to_string(), String::new()),
        };
        Some(
            div()
                .id("account")
                .role(gpui::Role::Button)
                .reachable(crate::a11y::ring(&self.traits))
                .aria_label(format!("Workspace: {name}"))
                .aria_expanded(self.switcher_open)
                .h(px(44.))
                .px(px(6.))
                .rounded(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(self.switcher_open, |row| row.bg(look.ink(&ss::ROW_FILL)))
                .hover_style({
                    let fill = look.ink(&ss::ROW_FILL);
                    move |row| row.bg(fill)
                })
                .child(look.tile(&initial(&name), hex(&color), 28.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            look.words(name, &ss::SMALL_SIZE, &ss::INK)
                                .font_weight(FontWeight::MEDIUM)
                                .whitespace_nowrap(),
                        )
                        .child(look.words(who.email.clone(), &ss::SMALL_SIZE, &ss::INK_MUTED).whitespace_nowrap()),
                )
                .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                    shell.switcher_open = !shell.switcher_open;
                    if shell.switcher_open {
                        // A layer while it's open: Escape closes it.
                        let (still, shut) = (cx.weak_entity(), cx.weak_entity());
                        crate::layers::opened(
                            cx,
                            ("switcher", 0),
                            crate::layers::Tier::Page,
                            move |cx| still.upgrade().is_some_and(|shell| shell.read(cx).switcher_open),
                            move |_, cx| {
                                let _ = shut.update(cx, |shell, cx| {
                                    shell.switcher_open = false;
                                    cx.notify();
                                });
                            },
                        );
                    }
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The switcher, over the sidebar's foot: who's signed in, each
    /// identity's workspaces (the open one checked), adding a workspace,
    /// signing out.
    pub(crate) fn switcher(&self, look: &Look, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.switcher_open {
            return None;
        }
        let accounts = &self.signed.as_ref()?.accounts;
        let current = accounts.current_identity()?;
        let open = accounts.current_workspace().map(|w| w.id.clone()).unwrap_or_default();
        let row = |id: SharedString| {
            div()
                .id(id)
                .role(gpui::Role::MenuItem)
                .reachable(crate::a11y::ring(look.t))
                .min_h(px(look.len(&ss::ROW_HEIGHT_SHORT, 36.)))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(look.len(&ss::SWITCHER_ROW_RADIUS, 8.)))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .hover_style({
                    let fill = look.ink(&ss::ROW_FILL);
                    move |row| row.bg(fill)
                })
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        // The workspace on this machine, the shell's own: no account.
        let here = self.place == Place::ThisDevice;
        rows.push(
            row("switch-this-device".into())
                .aria_label(THIS_DEVICE)
                .aria_selected(here)
                .when(here, |row| row.bg(look.ink(&ss::ROW_CURRENT)))
                .child(crate::icons::icon("desktop", "", 20., look.ink(&ss::INK)))
                .child(look.words(THIS_DEVICE, &ss::BODY_SIZE, &ss::INK).flex_1().min_w_0())
                .children(here.then(|| crate::icons::icon("check", "bold", 16., look.ink(&ss::INK))))
                .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                    shell.switcher_open = false;
                    if shell.place != Place::ThisDevice {
                        shell.go_to(Place::ThisDevice, cx);
                    }
                }))
                .into_any_element(),
        );
        for who in accounts.identities() {
            rows.push(
                div()
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(4.))
                    .flex()
                    .flex_col()
                    .child(look.words(who.email.clone(), &ss::SMALL_SIZE, &ss::INK).font_weight(FontWeight::MEDIUM))
                    .child(look.words(how_signed_in(who), &ss::SMALL_SIZE, &ss::INK_MUTED))
                    .into_any_element(),
            );
            for workspace in &who.workspaces {
                let on = !here && who.id() == current.id() && workspace.id == open;
                let (identity, id) = (who.id(), workspace.id.clone());
                rows.push(
                    row(SharedString::from(format!("switch-{}-{}", who.id(), workspace.id)))
                        .aria_label(format!("{} ({})", workspace.name, who.email))
                        .aria_selected(on)
                        .when(on, |row| row.bg(look.ink(&ss::ROW_CURRENT)))
                        .child(look.tile(&initial(&workspace.name), hex(&workspace.color), 24.))
                        .child(look.words(workspace.name.clone(), &ss::BODY_SIZE, &ss::INK).flex_1().min_w_0())
                        .children(on.then(|| crate::icons::icon("check", "bold", 16., look.ink(&ss::INK))))
                        .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                            shell.choose_workspace(identity.clone(), id.clone(), cx)
                        }))
                        .into_any_element(),
                );
            }
        }
        rows.push(div().h(px(1.)).my(px(4.)).bg(look.ink(&ss::DIVIDER)).into_any_element());
        rows.push(
            row("switch-add".into())
                .aria_label("Add a workspace")
                .child(crate::icons::icon("plus", "", 18., look.ink(&ss::INK)))
                .child(look.words("Add a workspace", &ss::BODY_SIZE, &ss::INK))
                .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.show_sign_in(true, cx)))
                .into_any_element(),
        );
        rows.push(
            row("switch-sign-out".into())
                .aria_label(format!("Sign out of {}", current.host))
                .child(crate::icons::icon("sign-out", "", 18., look.ink(&ss::INK)))
                .child(look.words(format!("Sign out of {}", current.host), &ss::BODY_SIZE, &ss::INK))
                .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| shell.sign_out(cx)))
                .into_any_element(),
        );
        Some(
            div()
                .id("switcher")
                .role(gpui::Role::Menu)
                .aria_label("Accounts and workspaces")
                .absolute()
                .left(px(8.))
                .bottom(px(96.))
                .w(px(280.))
                .p(px(6.))
                .rounded(px(12.))
                .bg(look.ink(&ss::PANEL))
                .border_1()
                .border_color(look.ink(&ss::DIVIDER))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(2.))
                .occlude()
                .children(rows)
                .into_any_element(),
        )
    }
}

fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

fn hex(color: &str) -> Option<gpui::Rgba> {
    let digits = color.strip_prefix('#').filter(|d| d.len() == 6)?;
    Some(gpui::rgb(u32::from_str_radix(digits, 16).ok()?))
}
