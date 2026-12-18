//! The sign-in screen (docs/sign-in.md): the C++ shell's `SignInFlow`
//! (app/services/sign_in_flow.cc) and the look of its `SignInScreen`
//! (app/window/sign_in_screen.cc), on `crates/identity`.
//!
//! It covers the window. Top to bottom: the step's title and subtitle, and a
//! pill holding only what the step asks for; on the first step, the other
//! way in (a self-hosted server) under it. The work between steps (finding
//! where an email signs in, the provider, the token exchange, the
//! workspaces) runs on a runtime of its own, off the UI thread; a step that's
//! been left by the time its work answers ignores the answer.
//!
//! Linux has no browser sheet: the provider's page opens in the system's
//! browser, which comes back to a loopback port. `MX_SIGN_IN_BROWSER=<command>`
//! (development builds) runs that command with the page's URL instead.
//!
//! Not here yet: scanning a code (no camera), and the providers' and
//! workspaces' logos (their initials stand in).

use std::future::Future;
use std::sync::{Arc, OnceLock};

use crate::a11y::Reachable;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, KeyBinding, Rgba, SharedString,
    Window, div, prelude::*, px,
};
use gpui_elements::editable_text::{EditableTextState, StringStorage, text_input};
use identity::discovery::{RouteKind, SignInRoute, email_domain};
use identity::loopback::LoopbackRedirect;
use identity::oidc::REDIRECT_PATH;
use identity::{
    Claims, Directory, Discovery, Failure, FailureKind, Http, Identity, OidcClient, Origins,
    ProviderMetadata, Tokens,
};
use tokens::Traits;
use tokens::adaptive::shell_screen as ss;

use crate::yel::paint;

gpui::actions!(sign_in, [Submit]);

/// Enter in a sign-in field submits it. Bound after the text field's own
/// bindings, and as deep, so it's this rather than the field's Enter (which
/// a single-line field ignores).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", Submit, Some("SignInField > EditableText"))]);
}

/// Where signing in's requests run: reqwest's, which want tokio.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("meshx-sign-in")
            .enable_all()
            .build()
            .expect("a runtime for signing in")
    })
}

/// A step of signing in (the reference apps' `Step`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Your email.
    #[default]
    Email,
    /// Finding where it signs in.
    Finding,
    /// MeshX ID's own accounts.
    Personal,
    /// An organisation's sign-in (its SSO).
    Tenant,
    /// A self-hosted server's address.
    Server,
    /// Checking it.
    Checking,
    /// "Is this your server?", before anything's sent to it.
    ServerCard,
    ServerSignIn,
    /// The browser, the tokens, the workspaces.
    Working,
    /// One of the account's workspaces.
    Choose,
}

#[derive(Clone, Debug, Default)]
struct Step {
    kind: Kind,
    /// Where to sign in (from Personal on).
    route: SignInRoute,
    /// For Working: what's under way.
    status: String,
    /// What went wrong the last time this step was left.
    error: String,
    /// For Choose: whose workspaces.
    identity: Identity,
}

impl Step {
    fn bare(kind: Kind) -> Self {
        Self { kind, ..Default::default() }
    }
}

/// A finished sign-in: who, their tokens, and the workspace to open.
pub struct Done {
    pub identity: Identity,
    pub tokens: Tokens,
    pub workspace: String,
}

pub enum SignInEvent {
    Done(Box<Done>),
    /// Closed, where there's somewhere to go back to (adding a workspace).
    Cancelled,
}

pub struct SignInScreen {
    traits: Traits,
    steps: Vec<Step>,
    cancellable: bool,
    /// Which step change background work belongs to.
    turn: u64,
    /// The last move went forward.
    origins: Origins,
    http: Arc<dyn Http>,
    email: Entity<EditableTextState>,
    server: Entity<EditableTextState>,
    /// While the browser's out: the port it comes back to.
    loopback: Option<LoopbackRedirect>,
    /// For Choose: the tokens the chosen workspace opens with.
    chosen: Option<Tokens>,
    /// A field to focus at the next draw (a step with one just showed).
    focus_field: bool,
}

impl EventEmitter<SignInEvent> for SignInScreen {}

/// What the screen says for a step's failure.
fn failure_words(failure: &Failure) -> String {
    match failure.kind {
        FailureKind::Unreachable => "Couldn't reach it. Check your connection and the address.",
        FailureKind::Refused => "Signing in was refused. Try again.",
        FailureKind::Insecure => "That server isn't secure. Plain http works only on your own network.",
        FailureKind::Cancelled => "",
        FailureKind::NotFound => "Nothing's there for that address.",
        FailureKind::Invalid => "That didn't work. It isn't a MeshX server, or it answered something unexpected.",
    }
    .to_string()
}

/// How `identity` is signed in, in words (the reference's `Identity.how`).
pub fn how_signed_in(identity: &Identity) -> String {
    match identity.kind {
        RouteKind::Tenant => format!(
            "Signed in through {}",
            if identity.branding.name.is_empty() { &identity.host } else { &identity.branding.name }
        ),
        RouteKind::Server => "Self-hosted server".into(),
        RouteKind::Personal => "MeshX account".into(),
    }
}

impl SignInScreen {
    /// `cancellable`: there's somewhere to go back to (adding a workspace);
    /// otherwise no one's signed in and nothing's behind it.
    pub fn new(traits: Traits, cancellable: bool, cx: &mut Context<Self>) -> Self {
        let field = |cx: &mut Context<Self>| {
            let state = cx.new(|cx| EditableTextState::new(StringStorage::from(""), cx));
            // Continue follows what's typed.
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            state
        };
        Self {
            traits,
            steps: vec![Step::default()],
            cancellable,
            turn: 0,
            origins: Origins::from_environment(),
            http: Arc::new(identity::web::Client::new()),
            email: field(cx),
            server: field(cx),
            loopback: None,
            chosen: None,
            focus_field: true,
        }
    }

    fn current(&self) -> &Step {
        self.steps.last().expect("a step")
    }

    fn current_mut(&mut self) -> &mut Step {
        self.steps.last_mut().expect("a step")
    }

    fn text(&self, field: &Entity<EditableTextState>, cx: &App) -> String {
        field.read(cx).as_str().trim().to_string()
    }

    // --- Moving between steps ----------------------------------------------------

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.turn += 1;
        self.focus_field = matches!(step.kind, Kind::Email | Kind::Server);
        self.steps.push(step);
        cx.notify();
    }

    fn replace(&mut self, step: Step, cx: &mut Context<Self>) {
        self.turn += 1;
        *self.current_mut() = step;
        cx.notify();
    }

    /// One step back; from the first, closes (where it can).
    fn back(&mut self, cx: &mut Context<Self>) {
        self.turn += 1;
        self.loopback = None; // a tab left open there now comes back to nothing
        if self.steps.len() <= 1 {
            if self.cancellable {
                cx.emit(SignInEvent::Cancelled);
            }
            return;
        }
        self.steps.pop();
        self.current_mut().error.clear();
        self.focus_field = matches!(self.current().kind, Kind::Email | Kind::Server);
        cx.notify();
    }

    /// Back to the step before, saying `error` there.
    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.turn += 1;
        self.loopback = None;
        if self.steps.len() > 1 {
            self.steps.pop();
        }
        self.current_mut().error = error;
        self.focus_field = matches!(self.current().kind, Kind::Email | Kind::Server);
        cx.notify();
    }

    /// `work` on the sign-in runtime, then `then` here, unless the step's
    /// been left by then.
    fn run<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let turn = self.turn;
        let task = runtime().spawn(work);
        cx.spawn(async move |this, cx| {
            let Ok(value) = task.await else {
                return;
            };
            let _ = this.update(cx, |screen, cx| {
                if screen.turn == turn {
                    then(screen, value, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // --- What the person does ----------------------------------------------------

    fn submit_email(&mut self, cx: &mut Context<Self>) {
        let email = self.text(&self.email, cx);
        if email_domain(&email).is_empty() {
            self.current_mut().error = "Enter your whole email, like name@company.com.".into();
            cx.notify();
            return;
        }
        self.current_mut().error.clear();
        self.go(Step::bare(Kind::Finding), cx);
        let discovery = Discovery::new(self.http.clone(), self.origins.clone());
        self.run(cx, async move { discovery.find(&email).await }, |screen, route, cx| match route {
            Err(failure) => {
                log::info!("sign-in: finding: {}", failure.detail);
                screen.fail(failure_words(&failure), cx);
            }
            Ok(route) => {
                let kind = match route.kind {
                    RouteKind::Tenant => Kind::Tenant,
                    RouteKind::Server => Kind::ServerCard,
                    RouteKind::Personal => Kind::Personal,
                };
                screen.replace(Step { kind, route, ..Default::default() }, cx);
            }
        });
    }

    fn use_server(&mut self, cx: &mut Context<Self>) {
        self.go(Step::bare(Kind::Server), cx);
    }

    fn submit_server(&mut self, cx: &mut Context<Self>) {
        let typed = self.text(&self.server, cx);
        if typed.is_empty() {
            return;
        }
        self.current_mut().error.clear();
        self.go(Step::bare(Kind::Checking), cx);
        let discovery = Discovery::new(self.http.clone(), self.origins.clone());
        self.run(cx, async move { discovery.check_server(&typed).await }, |screen, route, cx| match route {
            Err(failure) => {
                log::info!("sign-in: checking a server: {}", failure.detail);
                screen.fail(failure_words(&failure), cx);
            }
            Ok(route) => screen.replace(Step { kind: Kind::ServerCard, route, ..Default::default() }, cx),
        });
    }

    /// The step's main button.
    fn proceed(&mut self, cx: &mut Context<Self>) {
        let step = self.current().clone();
        match step.kind {
            Kind::Email => self.submit_email(cx),
            Kind::Server => self.submit_server(cx),
            Kind::ServerCard => self.go(Step { kind: Kind::ServerSignIn, error: String::new(), ..step }, cx),
            Kind::Personal | Kind::Tenant | Kind::ServerSignIn => self.sign_in(step.route, cx),
            _ => {}
        }
    }

    /// Signs in at `route`: the provider, its page in the browser, the
    /// browser back at the loopback port, the code exchanged.
    fn sign_in(&mut self, route: SignInRoute, cx: &mut Context<Self>) {
        self.current_mut().error.clear();
        let status = match route.kind {
            RouteKind::Tenant if !route.branding.provider.is_empty() => {
                format!("Signing in with {}…", route.branding.provider)
            }
            _ => "Signing in…".to_string(),
        };
        self.go(Step { kind: Kind::Working, route: route.clone(), status, ..Default::default() }, cx);
        let mut loopback = match LoopbackRedirect::listen(REDIRECT_PATH) {
            Ok(loopback) => loopback,
            Err(error) => {
                log::warn!("sign-in: no port on 127.0.0.1 to come back to: {error}");
                self.fail("Signing in couldn't start here.".into(), cx);
                return;
            }
        };
        let redirect = loopback.uri().to_string();
        let answer = loopback.answer();
        self.loopback = Some(loopback);
        let http = self.http.clone();
        let asked = route.clone();
        let begin = async move {
            let oidc = OidcClient::new(http, &asked.issuer, &asked.client, Some(&asked.resource));
            let provider = oidc.discover().await?;
            oidc.begin(&provider, &asked.email, &redirect)
        };
        self.run(cx, begin, move |screen, pending, cx| {
            let pending = match pending {
                Ok(pending) => pending,
                Err(failure) => {
                    log::info!("sign-in: {}: {}", route.issuer, failure.detail);
                    return screen.fail(failure_words(&failure), cx);
                }
            };
            if !screen.open_browser(&pending.url, cx) {
                return screen.fail("Signing in on the web isn't available here yet.".into(), cx);
            }
            screen.current_mut().status = "Continue in your browser…".into();
            let http = screen.http.clone();
            let asked = route.clone();
            let finish = async move {
                // None: the port was let go (Back), and nothing waits for this.
                let callback = answer.await.ok_or_else(|| Failure::new(FailureKind::Cancelled, "stopped listening"))?;
                let oidc = OidcClient::new(http, &asked.issuer, &asked.client, Some(&asked.resource));
                let (tokens, claims) = oidc.finish(&pending, &callback).await?;
                Ok((pending.provider, tokens, claims))
            };
            screen.run(cx, finish, move |screen, answer: identity::Result<(ProviderMetadata, Tokens, Claims)>, cx| {
                screen.loopback = None; // it came back: the port's let go
                match answer {
                    Ok((provider, tokens, claims)) => screen.finish(route, provider, tokens, claims, cx),
                    Err(failure) if failure.kind == FailureKind::Cancelled => screen.back(cx),
                    Err(failure) => {
                        log::info!("sign-in: finishing at {}: {}", route.issuer, failure.detail);
                        screen.fail(failure_words(&failure), cx);
                    }
                }
            });
        });
    }

    /// The provider's page, in the system's browser (or `MX_SIGN_IN_BROWSER`).
    fn open_browser(&self, url: &str, cx: &mut Context<Self>) -> bool {
        if let Some(command) = identity::dev_setting("MX_SIGN_IN_BROWSER") {
            log::warn!("sign-in: the page goes to {command} (MX_SIGN_IN_BROWSER)");
            return std::process::Command::new(&command)
                .arg(url)
                .spawn()
                .map_err(|error| log::warn!("sign-in: {command}: {error}"))
                .is_ok();
        }
        cx.open_url(url);
        true
    }

    /// Signed in at `route`: the workspaces, then the one to open (asked when
    /// there are several).
    fn finish(
        &mut self,
        route: SignInRoute,
        provider: ProviderMetadata,
        tokens: Tokens,
        claims: Claims,
        cx: &mut Context<Self>,
    ) {
        let working = Step {
            kind: Kind::Working,
            route: route.clone(),
            status: "Opening your workspaces…".into(),
            ..Default::default()
        };
        if self.current().kind == Kind::Working {
            self.replace(working, cx);
        } else {
            self.go(working, cx);
        }
        let directory = Directory::new(self.http.clone(), self.origins.clone());
        let (server, access) = (route.server.clone(), tokens.access.clone());
        self.run(cx, async move { directory.list(&server, &access).await }, move |screen, workspaces, cx| {
            let workspaces = match workspaces {
                Ok(workspaces) => workspaces,
                Err(failure) => {
                    log::info!("sign-in: workspaces: {}", failure.detail);
                    let words = match failure.kind {
                        FailureKind::NotFound => "There are no workspaces for you here.".to_string(),
                        _ => failure_words(&failure),
                    };
                    return screen.fail(words, cx);
                }
            };
            let identity = Identity {
                kind: route.kind,
                subject: claims.subject,
                email: if claims.email.is_empty() { route.email.clone() } else { claims.email },
                name: claims.name,
                picture: claims.picture,
                host: route.host.clone(),
                issuer: route.issuer.clone(),
                client: route.client.clone(),
                token_endpoint: provider.token_endpoint,
                server: route.server.clone(),
                secure: route.secure,
                branding: route.branding.clone(),
                workspaces,
            };
            if identity.workspaces.len() == 1 {
                let workspace = identity.workspaces[0].id.clone();
                cx.emit(SignInEvent::Done(Box::new(Done { identity, tokens, workspace })));
                return;
            }
            screen.chosen = Some(tokens);
            screen.replace(Step { kind: Kind::Choose, identity, ..Default::default() }, cx);
        });
    }

    fn choose(&mut self, workspace: String, cx: &mut Context<Self>) {
        let step = self.current();
        if step.kind != Kind::Choose || step.identity.find_workspace(&workspace).is_none() {
            return;
        }
        let Some(tokens) = self.chosen.clone() else {
            return;
        };
        let identity = step.identity.clone();
        cx.emit(SignInEvent::Done(Box::new(Done { identity, tokens, workspace })));
    }
}

// --- The look ------------------------------------------------------------------------

/// The step's title, as the reference words it.
fn title(step: &Step) -> String {
    match step.kind {
        Kind::Email | Kind::Finding => "Sign in to MeshX".into(),
        Kind::Personal => "Welcome back".into(),
        Kind::Tenant => format!(
            "Sign in with {}",
            if step.route.branding.name.is_empty() { "your organisation" } else { &step.route.branding.name }
        ),
        Kind::Server | Kind::Checking => "Self-hosted server".into(),
        Kind::ServerCard => "Is this your server?".into(),
        Kind::ServerSignIn => format!("Sign in to {}", step.route.host),
        Kind::Working => "Signing in".into(),
        Kind::Choose => "Choose a workspace".into(),
    }
}

/// The line under it, if the step has one.
fn subtitle(step: &Step) -> Option<String> {
    match step.kind {
        Kind::Email => Some("One workspace for your company's apps, on the web, your phone, or your own servers.".into()),
        Kind::Server => Some("Enter the address of your organisation's MeshX server.".into()),
        Kind::Choose => Some(format!("Workspaces for {}", step.identity.email)),
        _ => None,
    }
}

/// A `#RRGGBB` colour; none if it isn't one.
fn hex(color: &str) -> Option<Rgba> {
    let digits = color.strip_prefix('#').filter(|d| d.len() == 6)?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(gpui::rgb(value))
}

/// The first letter of `name`, upper-case, for a tile.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

/// The screens' look, from `shell_screen`'s tokens.
pub struct Look<'a> {
    pub t: &'a Traits,
}

impl Look<'_> {
    pub fn ink(&self, token: &tokens::PaintToken) -> Rgba {
        paint(token.color(self.t))
    }

    pub fn len(&self, token: &tokens::LengthToken, fallback: f32) -> f32 {
        token.px(self.t).unwrap_or(fallback)
    }

    pub fn words(&self, text: impl Into<SharedString>, size: &tokens::LengthToken, ink: &tokens::PaintToken) -> gpui::Div {
        div().text_size(px(self.len(size, 14.))).text_color(self.ink(ink)).child(text.into())
    }

    /// A tile with a letter: a provider's, a workspace's (in its colour).
    pub fn tile(&self, letter: &str, color: Option<Rgba>, size: f32) -> gpui::Div {
        div()
            .size(px(size))
            .flex_none()
            .rounded(px(size * 0.25))
            .bg(color.unwrap_or_else(|| self.ink(&ss::TILE)))
            .text_color(if color.is_some() { gpui::rgb(0xffffff) } else { self.ink(&ss::TILE_INK) })
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(size * 0.45))
            .flex()
            .items_center()
            .justify_center()
            .child(SharedString::from(letter.to_string()))
    }

    /// The step's main button: filled, in the look's colours or a
    /// provider's own.
    fn button(&self, id: &'static str, words: String, icon: Option<&str>, enabled: bool, color: Option<Rgba>) -> gpui::Stateful<gpui::Div> {
        let (fill, ink) = match (enabled, color) {
            (false, _) => (self.ink(&ss::ACTION_OFF_FILL), self.ink(&ss::ACTION_OFF_INK)),
            (true, Some(color)) => (color, gpui::rgb(0xffffff)),
            (true, None) => (self.ink(&ss::ACTION_FILL), self.ink(&ss::ACTION_INK)),
        };
        div()
            .id(id)
            .role(gpui::Role::Button)
            .when(enabled, |el| el.reachable(crate::a11y::ring(self.t)))
            .aria_label(words.clone())
            .aria_disabled(!enabled)
            .h(px(self.len(&ss::FIELD_HEIGHT, 36.)))
            .w_full()
            .rounded(px(self.len(&ss::FIELD_RADIUS, 8.)))
            .bg(fill)
            .text_color(ink)
            .opacity(if enabled { 1. } else { 0.5 })
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(self.len(&ss::BODY_SIZE, 14.)))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .when(enabled, |button| button.cursor_pointer().hover_style(|b| b.opacity(0.9)))
            .children(icon.map(|icon| crate::icons::icon(icon, "", 18., ink)))
            .child(SharedString::from(words))
    }

    /// A quieter button: words only.
    fn text_button(&self, id: &'static str, words: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .role(gpui::Role::Button)
            .reachable(crate::a11y::ring(self.t))
            .aria_label(words)
            .h(px(self.len(&ss::ROW_HEIGHT_SHORT, 36.)))
            .px(px(12.))
            .rounded(px(self.len(&ss::FIELD_RADIUS, 8.)))
            .text_color(self.ink(&ss::LINK))
            .text_size(px(self.len(&ss::BODY_SIZE, 14.)))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover_style({
                let fill = self.ink(&ss::ROW_FILL);
                move |b| b.bg(fill)
            })
            .flex()
            .items_center()
            .justify_center()
            .child(words)
    }

    /// A provider's card: its tile, its name, a line under it.
    fn provider(&self, letter: &str, color: Option<Rgba>, name: &str, line: &str) -> gpui::Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .child(self.tile(letter, color, 40.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        self.words(name.to_string(), &ss::NAME_SIZE, &ss::INK)
                            .font_weight(FontWeight(ss::NAME_WEIGHT.get(self.t))),
                    )
                    .child(self.words(line.to_string(), &ss::NOTE_SIZE, &ss::INK_MUTED)),
            )
    }

    fn note(&self, text: String) -> gpui::Div {
        self.words(text, &ss::NOTE_SIZE, &ss::INK_MUTED)
    }

    /// A spinner and what's under way.
    fn waiting(&self, text: &str) -> gpui::Div {
        let spinner = gpui::AnimationExt::with_animation(
            crate::icons::icon("circle-notch", "bold", 18., self.ink(&ss::INK_MUTED)),
            "sign-in-spinner",
            gpui::Animation::new(std::time::Duration::from_secs(1)).repeat(),
            |svg, delta| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta))),
        );
        div()
            .h(px(self.len(&ss::FIELD_HEIGHT, 36.)))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(spinner)
            .child(self.words(text.to_string(), &ss::BODY_SIZE, &ss::INK_MUTED))
    }
}

impl SignInScreen {
    /// A field: its label over it, Enter submits.
    fn field(
        &self,
        look: &Look,
        id: &'static str,
        label: &'static str,
        placeholder: &'static str,
        state: &Entity<EditableTextState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .key_context("SignInField")
            .on_action(cx.listener(|screen, _: &Submit, _, cx| screen.proceed(cx)))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                look.words(label, &ss::LABEL_SIZE, &ss::FIELD_LABEL)
                    .font_weight(FontWeight(ss::LABEL_WEIGHT.get(look.t))),
            )
            .child(
                // The input's one line sits at the top of its own box (it's a
                // text leaf: nothing in it to centre), so the box is around
                // it, centring it, and a press anywhere in it is the field's.
                div()
                    .id(SharedString::from(format!("{id}-box")))
                    .h(px(look.len(&ss::FIELD_HEIGHT, 36.)))
                    .px(px(look.len(&ss::FIELD_INSET, 12.)))
                    .rounded(px(look.len(&ss::FIELD_RADIUS, 8.)))
                    .border_1()
                    .border_color(look.ink(&ss::FIELD_EDGE))
                    .bg(look.ink(&ss::FIELD_FILL))
                    .cursor_text()
                    .flex()
                    .items_center()
                    .on_mouse_down(gpui::MouseButton::Left, {
                        let handle = gpui::Focusable::focus_handle(state.read(cx), cx);
                        move |_, window, cx| handle.focus(window, cx)
                    })
                    .child(
                        // A Tab stop named by the label over it, as a
                        // browser's `<label for>` names its input.
                        text_input(id)
                            .track_focus(&gpui::Focusable::focus_handle(state.read(cx), cx).tab_stop(true))
                            .aria_label(label)
                            .state(state.downgrade())
                            .placeholder(placeholder)
                            .caret_blink_interval_500ms()
                            .w_full()
                            .text_color(look.ink(&ss::INK))
                            .text_size(px(look.len(&ss::BODY_SIZE, 14.)))
                            .whitespace_nowrap()
                            .overflow_x_scroll(),
                    ),
            )
            .into_any_element()
    }

    /// What the step's pill holds.
    fn pill(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let step = self.current().clone();
        let go = cx.listener(|screen, _: &gpui::ClickEvent, _, cx| screen.proceed(cx));
        let mut out = Vec::new();
        match step.kind {
            Kind::Email => {
                let typed = self.email.read(cx).as_str().contains('@');
                out.push(self.field(look, "sign-in-email", "Work or personal email", "name@company.com", &self.email, cx));
                out.push(look.button("sign-in-continue", "Continue".into(), None, typed, None).mt(px(12.)).on_click(go).into_any_element());
            }
            Kind::Finding => out.push(look.waiting("Finding your sign-in…").into_any_element()),
            Kind::Checking => out.push(look.waiting("Checking server…").into_any_element()),
            Kind::Working => {
                out.push(look.waiting(&step.status).into_any_element());
                if self.loopback.is_some() {
                    out.push(
                        look.text_button("sign-in-stop", "Cancel")
                            .mt(px(4.))
                            .on_click(cx.listener(|screen, _: &gpui::ClickEvent, _, cx| screen.back(cx)))
                            .into_any_element(),
                    );
                }
            }
            Kind::Personal => {
                out.push(look.provider("M", None, "MeshX ID", &step.route.email).into_any_element());
                out.push(look.button("sign-in-continue", "Continue with passkey".into(), Some("key"), true, None).mt(px(16.)).on_click(go).into_any_element());
                out.push(
                    look.text_button("sign-in-password", "Use password")
                        .mt(px(4.))
                        .on_click(cx.listener(|screen, _: &gpui::ClickEvent, _, cx| screen.proceed(cx)))
                        .into_any_element(),
                );
            }
            Kind::Tenant => {
                let name = if step.route.branding.name.is_empty() { step.route.host.clone() } else { step.route.branding.name.clone() };
                let color = hex(&step.route.branding.color);
                out.push(look.provider(&initial(&name), color, &name, &step.route.host).into_any_element());
                out.push(look.note(format!("{} signs in through your organisation.", step.route.email)).mt(px(12.)).into_any_element());
                let provider = &step.route.branding.provider;
                let words = if provider.is_empty() { "Continue".to_string() } else { format!("Continue with {provider}") };
                out.push(look.button("sign-in-continue", words, None, true, color).mt(px(16.)).on_click(go).into_any_element());
            }
            Kind::Server => {
                let typed = !self.server.read(cx).as_str().trim().is_empty();
                out.push(self.field(look, "sign-in-server", "Server address", "meshx.example.com", &self.server, cx));
                out.push(look.button("sign-in-continue", "Continue".into(), None, typed, None).mt(px(12.)).on_click(go).into_any_element());
            }
            Kind::ServerCard | Kind::ServerSignIn => {
                // The address it's connected to first: what the server calls
                // itself is only its claim, and the words say so.
                let route = &step.route;
                let line = if route.branding.name.is_empty() {
                    "Self-hosted server".to_string()
                } else {
                    format!("Says it's {}", route.branding.name)
                };
                out.push(look.provider(&initial(&route.host), None, &route.host, &line).into_any_element());
                if step.kind == Kind::ServerCard {
                    let (icon, words, ink) = if route.secure {
                        ("lock", "Secure connection", &ss::INK_MUTED)
                    } else {
                        ("warning", "Not secure: http", &ss::DANGER)
                    };
                    out.push(
                        div()
                            .mt(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(crate::icons::icon(icon, "", 18., look.ink(ink)))
                            .child(look.words(words, &ss::NOTE_SIZE, ink))
                            .into_any_element(),
                    );
                    if !route.source_domain.is_empty() {
                        out.push(look.note(format!("Found from {}.", route.source_domain)).mt(px(4.)).into_any_element());
                    }
                    // Someone other than the server signs you in: your
                    // password goes there, so the card says who.
                    let issuer = identity::web::parse_url(&route.issuer).map(|url| url.host);
                    let server = identity::web::parse_url(&format!("https://{}", route.host)).map(|url| url.host);
                    if let Some(issuer) = issuer.filter(|issuer| Some(issuer) != server.as_ref()) {
                        out.push(look.note(format!("Signs you in with {issuer}.")).mt(px(4.)).into_any_element());
                    }
                }
                out.push(look.button("sign-in-continue", "Continue".into(), None, true, None).mt(px(16.)).on_click(go).into_any_element());
            }
            Kind::Choose => {
                let count = step.identity.workspaces.len();
                let rows = step.identity.workspaces.iter().enumerate().map(|(i, workspace)| {
                    let id = workspace.id.clone();
                    let (outer, inner) = (look.len(&ss::ROW_RADIUS_OUTER, 8.), look.len(&ss::ROW_RADIUS, 8.));
                    div()
                        .id(SharedString::from(format!("sign-in-choose-{}", workspace.id)))
                        .role(gpui::Role::Button)
                        .reachable(crate::a11y::ring(look.t))
                        .aria_label(workspace.name.clone())
                        .min_h(px(look.len(&ss::ROW_HEIGHT, 56.)))
                        .px(px(16.))
                        .py(px(12.))
                        .bg(look.ink(&ss::ROW_FILL))
                        .rounded_t(px(if i == 0 { outer } else { inner }))
                        .rounded_b(px(if i + 1 == count { outer } else { inner }))
                        .cursor_pointer()
                        .hover_style({
                            let fill = look.ink(&ss::ROW_CURRENT);
                            move |row| row.bg(fill)
                        })
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .child(look.tile(&initial(&workspace.name), hex(&workspace.color), 32.))
                        .child(
                            look.words(workspace.name.clone(), &ss::NAME_SIZE, &ss::INK)
                                .font_weight(FontWeight(ss::NAME_WEIGHT.get(look.t))),
                        )
                        .on_click(cx.listener(move |screen, _: &gpui::ClickEvent, _, cx| screen.choose(id.clone(), cx)))
                        .into_any_element()
                });
                out.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(look.len(&ss::ROW_GAP, 4.)))
                        .children(rows.collect::<Vec<_>>())
                        .into_any_element(),
                );
            }
        }
        out
    }
}

impl Render for SignInScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let traits = self.traits;
        let look = Look { t: &traits };
        let step = self.current().clone();
        if std::mem::take(&mut self.focus_field) {
            let field = match step.kind {
                Kind::Email => Some(&self.email),
                Kind::Server => Some(&self.server),
                _ => None,
            };
            if let Some(field) = field {
                let handle = gpui::Focusable::focus_handle(field.read(cx), cx);
                handle.focus(window, cx);
            }
        }
        let can_back = self.steps.len() > 1 || self.cancellable;
        let back = can_back.then(|| {
            div()
                .id("sign-in-back")
                .role(gpui::Role::Button)
                .reachable(crate::a11y::ring(look.t))
                .aria_label("Back")
                .absolute()
                .top(px(-48.))
                .left(px(-8.))
                .size(px(look.len(&ss::TOP_BUTTON, 36.)))
                .rounded_full()
                .cursor_pointer()
                .hover_style({
                    let fill = look.ink(&ss::ROW_FILL);
                    move |b| b.bg(fill)
                })
                .flex()
                .items_center()
                .justify_center()
                .child(crate::icons::icon(
                    if self.steps.len() > 1 { "arrow-left" } else { "x" },
                    "",
                    20.,
                    look.ink(&ss::INK),
                ))
                .on_click(cx.listener(|screen, _: &gpui::ClickEvent, _, cx| screen.back(cx)))
        });
        let heading = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                look.words(title(&step), &ss::TITLE_SIZE, &ss::INK)
                    .font_weight(FontWeight(ss::TITLE_WEIGHT.get(&traits)))
                    .line_height(gpui::relative(ss::TITLE_LEADING.get(&traits))),
            )
            .children(subtitle(&step).map(|line| {
                look.words(line, &ss::BODY_SIZE, &ss::INK_MUTED)
                    .line_height(gpui::relative(ss::BODY_LEADING.get(&traits)))
            }));
        let error = (!step.error.is_empty()).then(|| look.words(step.error.clone(), &ss::NOTE_SIZE, &ss::DANGER));
        let ways = (step.kind == Kind::Email).then(|| {
            div()
                .flex()
                .justify_center()
                .child(
                    look.text_button("sign-in-server-way", "Self-hosted server")
                        .on_click(cx.listener(|screen, _: &gpui::ClickEvent, _, cx| screen.use_server(cx))),
                )
        });
        let pill = self.pill(&look, cx);
        div()
            .id("sign-in")
            .size_full()
            .bg(look.ink(&ss::PAGE))
            .text_color(look.ink(&ss::INK))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .relative()
                    .w(px(look.len(&ss::WIDTH, 384.)))
                    .max_w_full()
                    .px(px(look.len(&ss::SIDE, 24.)))
                    .flex()
                    .flex_col()
                    .gap(px(24.))
                    .children(back)
                    .child(heading)
                    .child(div().flex().flex_col().children(pill))
                    .children(error)
                    .children(ways),
            )
    }
}
