//! The `Html` widget's body (`components/html.cc`, `gfx/html_content.cc`):
//! HTML laid out by Blitz (html5ever, Stylo, Taffy, Parley) and painted by
//! gpui. Blitz's `anyrender` scene goes into gpui's own primitives: quads,
//! paths, shadows, and glyphs from the very font files Parley shaped with, so
//! the text is gpui's, as litehtml's is the shell's canvas in C++.
//!
//! The host's rules are the C++ ones: the shell's text colour, 14px on 1.5,
//! accent links, no body margin; a body with colours of its own (an "island")
//! in black on white. Nothing runs (Blitz has no script engine) and nothing is
//! fetched: what a sanitizer would take out is counted for the report line.
//! Links are never followed in place: the shell opens them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;

use anyrender::{
    AntiAliasing, BoxShadowKind, Glyph, MaskMode, NonUniformRoundedRect, NormalizedCoord, Paint,
    PaintRef, PaintScene, RenderContext,
};
use blitz_dom::{DocumentConfig, FontContext, UserAgentStylesheet};
use blitz_html::HtmlDocument;
use blitz_traits::net::{NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use gpui::{
    App, AvailableSpace, Background, Bounds, BoxShadow, ContentMask, Corners, CursorStyle, Element,
    ElementId, FontId, GlobalElementId, GlyphId, Hitbox, HitboxBehavior, InspectorElementId,
    IntoElement, LayoutId, MouseButton, MouseUpEvent, PathBuilder, Pixels, Point, Rgba, Style, Window, point, px, size,
};
use kurbo::{Affine, PathEl, Rect, Shape, Stroke, Vec2};
use peniko::{BlendMode, Color, Fill, FontData, GradientKind, StyleRef};
use palette::IntoColor as _;
use tokens::{Traits, colors};

/// What a sanitizer would have taken out (`gfx::HtmlReport`).
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Report {
    pub scripts: usize,
    pub frames: usize,
    pub handlers: usize,
    pub remote: usize,
    pub unsafe_links: usize,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        *self == Report::default()
    }

    /// `HtmlReport::Summary`: `2 <script>, event handler`.
    pub fn summary(&self) -> String {
        [
            (self.scripts, "<script>"),
            (self.frames, "<iframe>/<object>"),
            (self.handlers, "event handler"),
            (self.remote, "remote resource"),
            (self.unsafe_links, "unsafe link"),
        ]
        .into_iter()
        .filter(|&(n, _)| n > 0)
        .map(|(n, what)| if n > 1 { format!("{n} {what}") } else { what.to_string() })
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// `render-html.ts`'s `plainTextToHtml`: escaped, blank lines between
/// paragraphs, single breaks kept.
pub fn plain_text_to_html(text: &str) -> String {
    let mut out = String::from("<p>");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' if chars.peek() == Some(&'\n') => {
                out.push_str("</p><p>");
                while chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out + "</p>"
}

/// Whether `href` is a link the host may open (`SafeHref`): the web, mail,
/// and the shell's own intents. Anything else (javascript:, data:, file:) isn't.
pub fn safe_href(href: &str) -> bool {
    let lower = href.chars().take(16).collect::<String>().to_ascii_lowercase();
    ["http://", "https://", "mailto:", "meshx://", "#"]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// Notes what the document asked to fetch, and fetches none of it.
struct Refuse(Arc<Mutex<Vec<String>>>);

impl NetProvider for Refuse {
    fn fetch(&self, _doc_id: usize, request: Request, _handler: Box<dyn NetHandler>) {
        if let Ok(mut asked) = self.0.lock() {
            asked.push(request.url.to_string());
        }
    }
}

/// No fields and no frames: a body can't put up a password prompt that looks
/// like the shell's, or a second document. `!important` in a UA sheet beats
/// anything the body's own styles say.
const FORMS: &str = "input, textarea, select, iframe, frame, frameset, object, embed, portal \
    { display: none !important; }";

/// Runs Blitz, which isn't hardened against hostile input: a panic in it
/// (blitz-dom 0.2.4 panicked on a relative URL) costs the body, not the shell.
fn guarded<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .inspect_err(|_| log::warn!("html: Blitz panicked while {what}: the body is dropped"))
        .ok()
}

/// The shell's styles for a theme, parsed once.
fn theme_sheet(css: &str) -> UserAgentStylesheet {
    thread_local! {
        static SHEETS: RefCell<HashMap<String, UserAgentStylesheet>> = RefCell::new(HashMap::new());
    }
    SHEETS.with_borrow_mut(|sheets| {
        sheets
            .entry(css.to_string())
            .or_insert_with(|| UserAgentStylesheet::parse(css))
            .clone()
    })
}

/// The fonts a body is laid out with: the system's, found once, and the
/// bullet font list markers are drawn in. Blitz scans the system's fonts
/// for each document it isn't handed them for, which is most of making one
/// (12 ms each in a debug build: 220 ms to open an 18-message thread).
fn fonts() -> FontContext {
    thread_local! {
        static FONTS: FontContext = {
            let mut fonts = FontContext::new();
            fonts.source_cache.make_shared();
            fonts.collection.register_fonts(blitz_dom::BULLET_FONT.to_vec().into(), None);
            fonts
        };
    }
    FONTS.with(FontContext::clone)
}

/// One body: its document, laid out at the last width asked for.
pub struct HtmlContent {
    /// Which body this is, of all the shell has made: what its layout node is
    /// kept by from frame to frame (a body is never changed, only replaced).
    serial: u64,
    /// None once Blitz panicked on it.
    doc: Option<HtmlDocument>,
    /// What it was made from: the markup and the theme's styles.
    key: (String, String),
    island: bool,
    report: Report,
    /// What it asked to fetch (an image when parsed, a frame when laid out).
    fetched: Arc<Mutex<Vec<String>>>,
    frames: Vec<String>,
    /// What the body's `prefers-color-scheme` queries see.
    scheme: ColorScheme,
    /// The width it's laid out at now, in whole pixels.
    width: u32,
    /// Its height at each width it's been measured at: gpui measures a body
    /// at more than one width a frame (its content's, then its box's), and
    /// laying a document out is what costs, so a width it's had isn't laid
    /// out again to be measured. Only painting lays it out, at its box.
    heights: HashMap<u32, f32>,
}

/// The most widths a body keeps its height at.
const MOST_HEIGHTS: usize = 16;

/// What relative URLs resolve against: nothing is fetched from it.
const BASE: &str = "https://html.invalid/";

impl HtmlContent {
    /// The shell's styles for this body (`Impl::Ensure`).
    fn css(island: bool, traits: &Traits) -> String {
        let css = |c: tokens::Color| {
            format!("rgba({}, {}, {}, {:.4})", c.r, c.g, c.b, c.a as f32 / 255.)
        };
        let (text, link) = if island {
            ("#000000".to_string(), "#0b57d0".to_string())
        } else {
            (
                css(colors::fg::DEFAULT.resolve(traits)),
                css(colors::color::ACCENT.resolve(traits)),
            )
        };
        format!(
            "html {{ color: {text}; font-size: 14px; line-height: 1.5; font-family: sans-serif; }} \
             a {{ color: {link}; text-decoration: underline; }} body {{ margin: 0; }} {FORMS}"
        )
    }

    /// A body that sets colours or backgrounds of its own (`render-html.ts`'s
    /// `island`) keeps them, on white.
    fn is_island(html: &str) -> bool {
        static OWN_COLOR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::RegexBuilder::new(
                r#"(bgcolor\s*=|<font[^>]*\scolor\s*=|(^|[;{\s"'])(background(-color|-image)?|color)\s*:)"#,
            )
            .case_insensitive(true)
            .build()
            .expect("the island pattern")
        });
        OWN_COLOR.is_match(html)
    }

    pub fn new(html: String, traits: &Traits) -> Self {
        let island = Self::is_island(&html);
        let css = Self::css(island, traits);
        let fetched = Arc::new(Mutex::new(Vec::new()));
        let doc = guarded("parsing", || HtmlDocument::from_html(
            &html,
            DocumentConfig {
                // After the browser's defaults, so `body { margin: 0 }` wins.
                // Each parsed once: the defaults are most of a parse.
                ua_stylesheets: vec![UserAgentStylesheet::default_sheet(), theme_sheet(&css)],
                // Without one, a relative URL panics (blitz-dom 0.2.4,
                // document.rs:550). Nothing is fetched from it.
                base_url: Some(BASE.into()),
                net_provider: Some(Arc::new(Refuse(fetched.clone()))),
                font_ctx: Some(fonts()),
                ..Default::default()
            },
        ));
        let (report, frames) = doc.as_ref().map(Self::census).unwrap_or_default();
        static SERIALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            serial: SERIALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            doc,
            fetched,
            frames,
            key: (html, css),
            island,
            report,
            scheme: Self::scheme(island, traits),
            // Never a width it's laid out at (that's at least 1).
            width: 0,
            heights: HashMap::new(),
        }
    }

    /// What a sanitizer would take out (`create_element` counts these in
    /// C++), and the frames' URLs.
    fn census(doc: &HtmlDocument) -> (Report, Vec<String>) {
        let count = |selector: &str| doc.query_selector_all(selector).map_or(0, |ids| ids.len());
        let handlers = doc.query_selector_all("*").map_or(0, |ids| {
            ids.iter()
                .filter_map(|&id| doc.get_node(id)?.attrs())
                .flat_map(|attrs| attrs.iter())
                .filter(|a| {
                    let name: &str = &a.name.local;
                    name.len() > 2 && name.starts_with("on")
                })
                .count()
        });
        let report = Report {
            scripts: count("script"),
            frames: count("iframe, object, embed"),
            handlers,
            remote: 0,
            unsafe_links: 0,
        };
        // A frame's document is counted as a frame, not a resource too.
        let frames = doc
            .query_selector_all("iframe[src], object[data], embed[src]")
            .map_or_else(|_| Vec::new(), |ids| {
                ids.iter()
                    .filter_map(|&id| {
                        let node = doc.get_node(id)?;
                        let src = node
                            .attr(blitz_dom::local_name!("src"))
                            .or_else(|| node.attr(blitz_dom::local_name!("data")))?;
                        Some(blitz_traits::net::Url::parse(BASE).ok()?.join(src).ok()?.to_string())
                    })
                    .collect()
            });
        (report, frames)
    }

    /// The shell's theme, for a body's `prefers-color-scheme` queries. An
    /// island is drawn on white whatever the theme, so it's told light: its
    /// dark styles would put light text on that white.
    fn scheme(island: bool, traits: &Traits) -> ColorScheme {
        if traits.is_dark() && !island {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        }
    }

    /// Whether this is still what `html` makes under `traits`.
    pub fn matches(&self, html: &str, traits: &Traits) -> bool {
        let island = Self::is_island(html);
        self.key.0 == html
            && self.key.1 == Self::css(island, traits)
            && self.scheme == Self::scheme(island, traits)
    }

    pub fn island(&self) -> bool {
        self.island
    }

    /// `load_image` and `import_css` count remote resources in C++: what
    /// it asked for, frames aside.
    pub fn report(&self) -> Report {
        let remote = self.fetched.lock().map_or(0, |asked| {
            asked.iter().filter(|url| !self.frames.contains(url)).count()
        });
        Report {
            remote,
            ..self.report
        }
    }

    /// Its height `width` wide: as it was the last time it was that wide, or
    /// laid out to find it.
    fn height_at(&mut self, width: f32) -> f32 {
        let key = width.max(1.).ceil() as u32;
        if let Some(height) = self.heights.get(&key) {
            return *height;
        }
        let height = self.layout(width);
        if self.heights.len() >= MOST_HEIGHTS {
            self.heights.clear();
        }
        self.heights.insert(key, height);
        height
    }

    /// Lays it out `width` wide; its height.
    fn layout(&mut self, width: f32) -> f32 {
        let Some(doc) = self.doc.as_mut() else {
            return 0.;
        };
        let w = width.max(1.).ceil() as u32;
        if w != self.width {
            self.width = w;
            let scheme = self.scheme;
            let laid_out = guarded("laying out", || {
                // As tall as C++'s viewport: `100vh` is long, not unbounded.
                doc.set_viewport(Viewport::new(w, 100_000, 1., scheme));
                doc.resolve(0.);
            });
            if laid_out.is_none() {
                self.doc = None;
                return 0.;
            }
        }
        doc.root_element().final_layout().size.height
    }

    /// The link at `at` (in the body's own coordinates), if there is one.
    fn link_at(&self, at: Point<Pixels>) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let hit = guarded("hit testing", || doc.hit(at.x.into(), at.y.into()))??;
        let mut node = doc.get_node(hit.node_id);
        while let Some(n) = node {
            if n.data.is_element_with_tag_name(&blitz_dom::local_name!("a")) {
                if let Some(href) = n.attr(blitz_dom::local_name!("href")) {
                    return Some(href.to_string());
                }
            }
            node = n.parent.and_then(|p| doc.get_node(p));
        }
        None
    }

    /// A press on `href`: the shell opens a safe one; an unsafe one is
    /// counted.
    fn press(&mut self, href: &str) -> bool {
        if safe_href(href) {
            return true;
        }
        self.report.unsafe_links += 1;
        false
    }
}

/// The body as a gpui element: as tall as its content at the width it gets.
pub struct HtmlBody {
    id: ElementId,
    content: Rc<RefCell<HtmlContent>>,
    open: Rc<dyn Fn(String, &mut Window, &mut App)>,
    /// When an unsafe link was pressed (the report line changes).
    refused: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl HtmlBody {
    pub fn new(
        id: impl Into<ElementId>,
        content: Rc<RefCell<HtmlContent>>,
        open: impl Fn(String, &mut Window, &mut App) + 'static,
        refused: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            content,
            open: Rc::new(open),
            refused: Rc::new(refused),
        }
    }
}

impl IntoElement for HtmlBody {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

/// What the body's prepaint leaves its paint.
pub struct Prepainted {
    hitbox: Hitbox,
    /// The window's scale, which a screen reader's bounds are in.
    scale: f32,
    /// Its links' nodes, for a screen reader's press: the node, its `href`.
    links: Vec<(gpui::accesskit::NodeId, String)>,
}

impl Element for HtmlBody {
    type RequestLayoutState = ();
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn a11y_role(&self) -> Option<gpui::Role> {
        Some(gpui::Role::Document)
    }

    /// Blitz's own tree of the document (its roles, names and states, as a
    /// browser's HTML-AAM mapping has them) under the body's node, each
    /// node where it's drawn.
    fn a11y_synthetic_children(&mut self, prepainted: &mut Prepainted, builder: &mut gpui::A11ySubtreeBuilder) {
        let content = self.content.borrow();
        let Some(doc) = content.doc.as_ref() else {
            return;
        };
        let Some(update) = guarded("describing", || doc.build_accessibility_tree()) else {
            return;
        };
        let (bounds, scale) = (prepainted.hitbox.bounds, prepainted.scale);
        prepainted.links = guarded("describing", || described::graft(doc, &update, bounds, scale, builder)).unwrap_or_default();
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let content = self.content.clone();
        // Its height at a width is the body's alone, so gpui keeps its layout
        // node (and what it measured) while the body is the same.
        let serial = content.borrow().serial;
        let id = window.request_keyed_measured_layout(Style::default(), serial, move |known, available, _, _| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                // C++'s unbounded width, near enough: its content decides.
                _ => px(100_000.),
            });
            let height = content.borrow_mut().height_at(width.into());
            size(width, px(height))
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) -> Prepainted {
        Prepainted {
            hitbox: window.insert_hitbox(bounds, HitboxBehavior::Normal),
            scale: window.scale_factor(),
            links: Vec::new(),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepainted: &mut Prepainted,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let hitbox = &prepainted.hitbox;
        let origin = bounds.origin;
        {
            let mut content = self.content.borrow_mut();
            content.layout(bounds.size.width.into());
            let (w, h): (f32, f32) = (bounds.size.width.into(), bounds.size.height.into());
            if let Some(doc) = content.doc.as_mut() {
                // Nothing it draws leaves its own box (`position: fixed`
                // included: its viewport is this box).
                let mut scene = GpuiScene::new(window, bounds);
                let painted = guarded("painting", || {
                    blitz_paint::paint_scene(&mut scene, doc, 1., w.ceil() as u32, h.ceil() as u32, 0, 0)
                });
                if painted.is_none() {
                    content.doc = None;
                }
            }
        }

        // Links show the pointing hand (`IsLinkAt`), and open on a press.
        let content = self.content.clone();
        window.set_cursor_style_with(hitbox, move |at| {
            content
                .borrow()
                .link_at(at - origin)
                .map(|_| CursorStyle::PointingHand)
        });
        let (content, open, refused, hitbox) = (
            self.content.clone(),
            self.open.clone(),
            self.refused.clone(),
            hitbox.clone(),
        );
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left || !hitbox.is_hovered(window) {
                return;
            }
            let Some(href) = content.borrow().link_at(event.position - origin) else {
                return;
            };
            if content.borrow_mut().press(&href) {
                open(href, window, cx);
            } else {
                refused(window, cx);
            }
        });

        // A screen reader's press on a link is a click on it.
        if window.is_a11y_active() {
            for (node, href) in std::mem::take(&mut prepainted.links) {
                let (content, open, refused) = (self.content.clone(), self.open.clone(), self.refused.clone());
                window.on_a11y_action(node, gpui::AccessibleAction::Click, move |_, window, cx| {
                    if content.borrow_mut().press(&href) {
                        open(href.clone(), window, cx);
                    } else {
                        refused(window, cx);
                    }
                });
            }
        }
    }
}

/// Blitz's accessibility tree, under the body's node in gpui's.
mod described {
    use std::collections::HashMap;

    use blitz_dom::{BaseDocument, NodeData, NodeId};
    use gpui::accesskit as ak;
    use gpui::{A11ySubtreeBuilder, Bounds, Pixels};

    /// Puts `update`'s document under the body's node, each node with its
    /// id made unique in the window and its place in `bounds` (window
    /// pixels, times `scale`), and returns its links: their nodes and where
    /// they go.
    pub fn graft(
        doc: &BaseDocument,
        update: &ak::TreeUpdate,
        bounds: Bounds<Pixels>,
        scale: f32,
        builder: &mut A11ySubtreeBuilder,
    ) -> Vec<(ak::NodeId, String)> {
        let nodes: HashMap<ak::NodeId, &ak::Node> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
        // The tree's root is a window, and the document's own node under it
        // another: what's under those (the `<html>` element) goes under the
        // body's own Document node.
        let Some(mut top) = update.tree.as_ref().and_then(|t| nodes.get(&t.root)) else {
            return Vec::new();
        };
        while let [only] = top.children()
            && let Some(next) = nodes.get(only)
            && next.role() == ak::Role::Window
        {
            top = next;
        }
        let ours = |id: &ak::NodeId| builder.synthetic_node_id(("html", id.0));
        // Text as it reads: whitespace collapsed, and the runs that are only
        // the source's indentation left out.
        let blank = |id: &ak::NodeId| {
            nodes.get(id).is_some_and(|n| n.role() == ak::Role::TextRun && n.value().is_none_or(|v| v.trim().is_empty()))
        };
        let kept = |list: &[ak::NodeId]| list.iter().filter(|id| nodes.contains_key(id) && !blank(id)).map(ours).collect::<Vec<_>>();
        let mut links = Vec::new();
        let mut out = Vec::new();
        let mut stack: Vec<(ak::NodeId, bool)> = top.children().iter().map(|c| (*c, true)).collect();
        while let Some((at, under_body)) = stack.pop() {
            let Some(&original) = nodes.get(&at) else {
                continue;
            };
            if blank(&at) {
                continue;
            }
            let mut node = original.clone();
            // An element with no role of its own (`<html>`, `<body>`, a
            // `<span>`) is a container a screen reader passes through, as a
            // browser's is, not an unknown thing.
            if node.role() == ak::Role::Unknown {
                node.set_role(ak::Role::GenericContainer);
            }
            if node.role() == ak::Role::TextRun {
                let text = node.value().map(collapse).unwrap_or_default();
                text_run(&mut node, text);
            } else if node.label().is_none() && named_by_content(node.role()) {
                // Blitz names these by its text runs (`labelled_by`), which
                // AccessKit doesn't read a name from: the text is the name.
                let mut text = String::new();
                flatten(&nodes, &at, &mut text);
                if !text.is_empty() {
                    node.set_label(text);
                }
            }
            node.set_children(kept(node.children()));
            node.set_labelled_by(kept(node.labelled_by()));
            node.set_described_by(kept(node.described_by()));
            if let Some(rect) = place(doc, at.0, bounds, scale) {
                node.set_bounds(rect);
            }
            if node.role() == ak::Role::Link
                && let Some(href) = doc.get_node(NodeId::from_u64(at.0)).and_then(|n| n.attr(blitz_dom::local_name!("href")))
            {
                node.add_action(ak::Action::Click);
                node.set_url(href.to_string());
                links.push((ours(&at), href.to_string()));
            }
            stack.extend(original.children().iter().map(|c| (*c, false)));
            out.push((ours(&at), node, under_body));
        }
        for (id, node, under_body) in out {
            if under_body {
                builder.push_child(id, node);
            } else {
                builder.push_descendant(id, node);
            }
        }
        links
    }

    /// Whether a node of `role` is named by the text in it: the web's name
    /// from content, and the blocks a screen reader reads by name.
    fn named_by_content(role: ak::Role) -> bool {
        crate::a11y::named_by_content(role)
            || matches!(
                role,
                ak::Role::ListItem
                    | ak::Role::Paragraph
                    | ak::Role::Caption
                    | ak::Role::Term
                    | ak::Role::Definition
                    | ak::Role::Label
            )
    }

    fn collapse(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The text under `at`, collapsed, hidden nodes left out.
    fn flatten(nodes: &HashMap<ak::NodeId, &ak::Node>, at: &ak::NodeId, out: &mut String) {
        let Some(node) = nodes.get(at) else {
            return;
        };
        if node.is_hidden() {
            return;
        }
        if node.role() == ak::Role::TextRun {
            let text = node.value().map(collapse).unwrap_or_default();
            if !text.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&text);
            }
            return;
        }
        for child in node.children() {
            flatten(nodes, child, out);
        }
    }

    /// A text run's text, and how it breaks into characters and words, which
    /// AccessKit needs of one (it indexes past the end without them, a panic
    /// on its adapter's thread); Blitz gives only the text.
    fn text_run(node: &mut ak::Node, text: String) {
        node.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
        let mut starts = Vec::new();
        let mut previous = ' ';
        // Word starts are bytes: past the 255th character, there are none.
        for (i, c) in text.chars().enumerate().take(u8::MAX as usize + 1) {
            if !c.is_whitespace() && previous.is_whitespace() {
                starts.push(i as u8);
            }
            previous = c;
        }
        node.set_word_starts(starts);
        node.set_value(text);
    }

    /// Where a node is drawn, in window pixels times `scale`; a node with no
    /// box of its own (text, an inline element) is where its nearest boxed
    /// ancestor is.
    fn place(doc: &BaseDocument, mut at: u64, bounds: Bounds<Pixels>, scale: f32) -> Option<ak::Rect> {
        loop {
            let node = doc.get_node(NodeId::from_u64(at))?;
            // Text and comments have no layout of their own (Blitz panics
            // when asked for it).
            let laid_out = matches!(node.data, NodeData::Element(_) | NodeData::AnonymousBlock(_));
            let size = if laid_out { node.final_layout().size } else { Default::default() };
            if size.width > 0. && size.height > 0. {
                let p = node.absolute_position(0., 0.);
                let (x, y) = (f32::from(bounds.origin.x) + p.x, f32::from(bounds.origin.y) + p.y);
                return Some(ak::Rect {
                    x0: (x * scale) as f64,
                    y0: (y * scale) as f64,
                    x1: ((x + size.width) * scale) as f64,
                    y1: ((y + size.height) * scale) as f64,
                });
            }
            at = node.parent?.as_u64();
        }
    }
}

/// The fonts Parley shaped with, as gpui knows them.
type Faces = HashMap<(u64, u32, Vec<NormalizedCoord>), Option<FontId>>;

thread_local! {
    static FACES: RefCell<Faces> = RefCell::new(HashMap::new());
}

/// An `anyrender` scene that paints straight into the window.
///
/// gpui clips to rectangles, so a layer clips to its shape's bounds (a
/// rounded `overflow: hidden` clips square); a layer's opacity multiplies into
/// what's drawn in it (overlapping children aren't grouped first).
struct GpuiScene<'w> {
    window: &'w mut Window,
    origin: Point<Pixels>,
    /// Each layer: its clip (in the window), and its opacity with its parents'.
    layers: Vec<(Option<Bounds<Pixels>>, f32)>,
}

impl<'w> GpuiScene<'w> {
    fn new(window: &'w mut Window, bounds: Bounds<Pixels>) -> Self {
        Self {
            window,
            origin: bounds.origin,
            layers: vec![(Some(bounds), 1.)],
        }
    }

    fn alpha(&self) -> f32 {
        self.layers.last().map_or(1., |l| l.1)
    }

    fn at(&self, p: kurbo::Point) -> Point<Pixels> {
        self.origin + point(px(p.x as f32), px(p.y as f32))
    }

    fn bounds(&self, r: Rect) -> Bounds<Pixels> {
        Bounds::from_corners(self.at(r.origin()), self.at(kurbo::Point::new(r.x1, r.y1)))
    }

    /// Runs `f` inside the current layer's clip.
    fn clipped(&mut self, f: impl FnOnce(&mut Window)) {
        let mask = self
            .layers
            .last()
            .and_then(|l| l.0)
            .map(|bounds| ContentMask {
                bounds,
                fade_out: Default::default(),
            });
        self.window.with_content_mask(mask, f);
    }

    fn color(&self, c: Color, alpha: f32) -> Rgba {
        let [r, g, b, a] = c.components;
        Rgba::new(r, g, b, a * alpha * self.alpha())
    }

    /// A brush as gpui paints it: colours and linear gradients (between
    /// their first and last stops); images and the rest aren't drawn.
    fn background(&self, brush: PaintRef<'_>, transform: Affine) -> Option<Background> {
        match brush {
            Paint::Solid(c) => Some(self.color(c, 1.).into()),
            Paint::Gradient(g) => {
                let first = g.stops.first()?;
                let last = g.stops.last()?;
                let stop = |s: &peniko::ColorStop| {
                    gpui::linear_color_stop(
                        self.color(s.color.to_alpha_color::<peniko::color::Srgb>(), 1.),
                        s.offset,
                    )
                };
                match g.kind {
                    GradientKind::Linear(line) => {
                        let (a, b) = (transform * line.start, transform * line.end);
                        // CSS's angle: 0 points up, 90 right.
                        let angle = (b.x - a.x).atan2(-(b.y - a.y)).to_degrees() as f32;
                        Some(
                            gpui::linear_gradient(angle, stop(first), stop(last))
                                .color_space(gpui::ColorSpace::Srgb),
                        )
                    }
                    // `FirstColor`, as C++ does for radial and conic ones.
                    _ => Some(self.color(first.color.to_alpha_color::<peniko::color::Srgb>(), 1.).into()),
                }
            }
            _ => None,
        }
    }

    /// The axis-aligned rectangle `shape` is under `transform`, if it is one.
    fn rect_of(shape: &impl Shape, transform: Affine) -> Option<Rect> {
        let [_, b, c, _, _, _] = transform.as_coeffs();
        if b != 0. || c != 0. {
            return None;
        }
        if let Some(r) = shape.as_rect() {
            return Some(transform.transform_rect_bbox(r));
        }
        // A closed path of four straight, axis-aligned sides.
        let mut points = Vec::with_capacity(5);
        for el in shape.path_elements(0.1) {
            match el {
                PathEl::MoveTo(p) if points.is_empty() => points.push(p),
                PathEl::LineTo(p) => points.push(p),
                PathEl::ClosePath => {}
                _ => return None,
            }
        }
        if points.len() == 5 && points[4] == points[0] {
            points.pop();
        }
        if points.len() != 4 {
            return None;
        }
        let straight = (0..4).all(|i| {
            let (p, q) = (points[i], points[(i + 1) % 4]);
            p.x == q.x || p.y == q.y
        });
        straight.then(|| {
            let bbox = points
                .iter()
                .fold(Rect::from_points(points[0], points[0]), |r, &p| r.union_pt(p));
            transform.transform_rect_bbox(bbox)
        })
    }

    fn path(&self, mut builder: PathBuilder, shape: &impl Shape, transform: Affine) -> Option<gpui::Path<Pixels>> {
        for el in shape.path_elements(0.1) {
            match transform * el {
                PathEl::MoveTo(p) => builder.move_to(self.at(p)),
                PathEl::LineTo(p) => builder.line_to(self.at(p)),
                PathEl::QuadTo(c, p) => builder.curve_to(self.at(p), self.at(c)),
                PathEl::CurveTo(c1, c2, p) => {
                    builder.cubic_bezier_to(self.at(p), self.at(c1), self.at(c2))
                }
                PathEl::ClosePath => builder.close(),
            }
        }
        builder.build().ok()
    }
}

impl RenderContext for GpuiScene<'_> {}

impl GpuiScene<'_> {
    fn push(&mut self, alpha: f32, transform: Affine, clip: &impl Shape) {
        let bounds = self.bounds(transform.transform_rect_bbox(clip.bounding_box()));
        let parent = self.layers.last().and_then(|l| l.0);
        let bounds = parent.map_or(bounds, |p| p.intersect(&bounds));
        let alpha = alpha * self.alpha();
        self.layers.push((Some(bounds), alpha));
    }
}

impl PaintScene for GpuiScene<'_> {
    fn reset(&mut self) {
        self.layers.truncate(1); // the body's own box stays
    }

    // Filters (CSS `filter`, `backdrop-filter`) and blend modes aren't drawn.
    fn push_layer(
        &mut self,
        _fill: Fill,
        _blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        _filter: Option<Arc<anyrender::Filter>>,
        _backdrop_filter: Option<Arc<anyrender::Filter>>,
    ) {
        self.push(alpha, transform, clip);
    }

    fn push_clip_layer(&mut self, _fill: Fill, transform: Affine, clip: &impl Shape) {
        self.push(1., transform, clip);
    }

    // A mask clips to its shape's bounds too (CSS `mask` isn't drawn).
    fn push_mask_layer(&mut self, _fill: Fill, _mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.push(1., transform, clip);
    }

    fn pop_layer(&mut self) {
        if self.layers.len() > 1 {
            self.layers.pop();
        }
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        _brush_transform: Option<Affine>,
        shape: &impl Shape,
        _anti_aliasing: AntiAliasing,
    ) {
        let Some(background) = self.background(brush.into(), transform) else {
            return;
        };
        // A straight line (text decorations): a quad as thick as the stroke.
        if let Some(line) = shape.as_line() {
            let (p0, p1) = (transform * line.p0, transform * line.p1);
            let half = style.width / 2.;
            let r = if p0.y == p1.y {
                Some(Rect::new(p0.x.min(p1.x), p0.y - half, p0.x.max(p1.x), p0.y + half))
            } else if p0.x == p1.x {
                Some(Rect::new(p0.x - half, p0.y.min(p1.y), p0.x + half, p0.y.max(p1.y)))
            } else {
                None
            };
            if let Some(r) = r {
                let bounds = self.bounds(r);
                self.clipped(|w| w.paint_quad(gpui::PaintQuad::new(bounds).background(background)));
                return;
            }
        }
        if let Some(path) = self.path(PathBuilder::stroke(px(style.width as f32)), shape, transform) {
            self.clipped(|w| w.paint_path(path, background));
        }
    }

    fn fill<'a>(
        &mut self,
        _style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        _brush_transform: Option<Affine>,
        shape: &impl Shape,
        _anti_aliasing: AntiAliasing,
    ) {
        let Some(background) = self.background(brush.into(), transform) else {
            return;
        };
        if let Some(r) = Self::rect_of(shape, transform) {
            let bounds = self.bounds(r);
            self.clipped(|w| w.paint_quad(gpui::PaintQuad::new(bounds).background(background)));
            return;
        }
        if let Some(rr) = shape.as_rounded_rect() {
            let [_, b, c, _, _, _] = transform.as_coeffs();
            if b == 0. && c == 0. {
                let bounds = self.bounds(transform.transform_rect_bbox(rr.rect()));
                let r = rr.radii();
                let radii = Corners {
                    top_left: px(r.top_left as f32),
                    top_right: px(r.top_right as f32),
                    bottom_right: px(r.bottom_right as f32),
                    bottom_left: px(r.bottom_left as f32),
                };
                self.clipped(|w| w.paint_quad(gpui::PaintQuad::new(bounds).background(background).corner_radii(radii)));
                return;
            }
        }
        if let Some(path) = self.path(PathBuilder::fill(), shape, transform) {
            self.clipped(|w| w.paint_path(path, background));
        }
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        _hint: bool,
        normalized_coords: &'a [NormalizedCoord],
        // Synthetic bold: the shell's own text has none either.
        _embolden: Vec2,
        _style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        // A synthetic italic's skew: the shell's own text has none either.
        _glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
        _anti_aliasing: AntiAliasing,
    ) {
        let Paint::Solid(c) = brush.into() else {
            return;
        };
        let color = self.color(c, brush_alpha);
        let key = (font.data.id(), font.index, normalized_coords.to_vec());
        let font_id = FACES.with_borrow_mut(|faces| {
            *faces.entry(key).or_insert_with(|| {
                self.window
                    .text_system()
                    .font_id_for_face(font.data.clone(), font.index, normalized_coords)
                    .inspect_err(|e| log::warn!("html: a font gpui can't take: {e}"))
                    .ok()
            })
        });
        let Some(font_id) = font_id else {
            return;
        };
        let glyphs: Vec<Glyph> = glyphs.collect();
        let origin = self.origin;
        self.clipped(|w| {
            for g in glyphs {
                let p = transform * kurbo::Point::new(g.x as f64, g.y as f64);
                let at = origin + point(px(p.x as f32), px(p.y as f32));
                let _ = w.paint_glyph(at, font_id, GlyphId(g.id), px(font_size), color.into_color());
            }
        });
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        box_shape: &NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        let bounds = self.bounds(transform.transform_rect_bbox(box_shape.rect));
        let r = &box_shape.radii;
        let radii = Corners {
            top_left: px(r.top_left.x as f32),
            top_right: px(r.top_right.x as f32),
            bottom_right: px(r.bottom_right.x as f32),
            bottom_left: px(r.bottom_left.x as f32),
        };
        let inset = matches!(kind, BoxShadowKind::Inset);
        let shadow = BoxShadow {
            color: self.color(color, 1.).into(),
            offset: point(px(offset.x as f32), px(offset.y as f32)),
            // gpui's blur radius is the Gaussian's deviation itself.
            blur_radius: px(std_dev as f32),
            spread_radius: px(spread as f32),
            inset,
        };
        // gpui draws an outer one under the whole box: the box covers it.
        self.clipped(|w| {
            if inset {
                w.paint_inset_shadows(bounds, radii, 0., &[shadow])
            } else {
                w.paint_drop_shadows(bounds, radii, 0., &[shadow])
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = r#"<p>Hi</p>
        <script>window.x = 1</script>
        <img src="https://tracker.example/pixel.gif" onerror="x()" alt="">
        <img src="data:image/gif;base64,R0lGODlhAQABAAAAACw=">
        <style>@import url(https://tracker.example/a.css); p { background: url(/b.png) }</style>
        <iframe src="https://example.com"></iframe><object data="https://attacker.example/o"></object>
        <form action="https://attacker.example"><input type="password"><textarea></textarea></form>
        <a id="js" href="javascript:alert(1)">js</a> <a id="web" href="https://example.com">web</a>"#;

    fn body(html: &str) -> HtmlContent {
        let mut body = HtmlContent::new(html.to_string(), &Traits::default());
        body.layout(600.);
        body
    }

    fn node<'a>(body: &'a HtmlContent, selector: &str) -> &'a blitz_dom::Node {
        let doc = body.doc.as_ref().expect("parsed");
        let id = doc.query_selector(selector).ok().flatten().expect(selector);
        doc.get_node(id).unwrap()
    }

    #[test]
    fn only_the_web_mail_and_the_shell_are_opened() {
        for href in ["https://a.example", "HTTP://a.example", "mailto:a@b", "meshx://app/x", "#top"] {
            assert!(safe_href(href), "{href}");
        }
        for href in ["javascript:alert(1)", " javascript:x", "JaVaScRiPt:x", "data:text/html,x", "file:///etc/passwd", "vbscript:x", "relative/path", ""] {
            assert!(!safe_href(href), "{href}");
        }
    }

    #[test]
    fn nothing_is_fetched_and_everything_is_counted() {
        let body = body(HOSTILE);
        let report = body.report();
        assert_eq!(report.scripts, 1);
        assert_eq!(report.frames, 2);
        assert_eq!(report.handlers, 1);
        // The pixel, the data: image, the import and the background: asked
        // for, and refused (nothing answers the provider).
        assert!(report.remote >= 3, "{}", report.summary());
        let asked = body.fetched.lock().unwrap();
        assert!(asked.iter().any(|u| u.starts_with("https://tracker.example/pixel.gif")));
        drop(asked);
        // A frame's own document is a frame, not a remote resource as well.
        assert!(body.frames.contains(&"https://example.com/".to_string()));
    }

    #[test]
    fn fields_and_frames_have_no_box() {
        let body = body(HOSTILE);
        for selector in ["input", "textarea", "iframe", "object"] {
            let size = node(&body, selector).final_layout().size;
            assert_eq!((size.width, size.height), (0., 0.), "{selector}");
        }
        // Not even when the body insists.
        let body = self::body(r#"<style>input { display: block !important; width: 200px; height: 40px }</style><input>"#);
        assert_eq!(node(&body, "input").final_layout().size.height, 0.);
    }

    #[test]
    fn a_link_is_found_and_judged() {
        let mut body = body(HOSTILE);
        assert!(!body.press("javascript:alert(1)"));
        assert!(body.press("https://example.com"));
        assert_eq!(body.report().unsafe_links, 1);
        assert!(body.report().summary().ends_with("unsafe link"));
    }

    #[test]
    fn a_width_it_has_had_is_measured_without_laying_it_out() {
        let mut body = self::body("<p>Some words that wrap at a narrow width, and more of them.</p>");
        let wide = body.height_at(500.);
        let narrow = body.height_at(120.);
        assert!(narrow > wide);
        assert_eq!(body.width, 120);
        // Measured again at both: the heights it had, and laid out still at 120.
        assert_eq!(body.height_at(500.), wide);
        assert_eq!(body.height_at(120.), narrow);
        assert_eq!(body.width, 120);
        // Painting lays it out at its box.
        assert_eq!(body.layout(500.), wide);
        assert_eq!(body.width, 500);
    }

    #[test]
    fn plain_text_stays_text() {
        assert_eq!(
            plain_text_to_html("a <b>&\"\n\n\nc\nd"),
            "<p>a &lt;b&gt;&amp;&quot;</p><p>c<br>d</p>"
        );
    }

    #[test]
    fn a_body_with_its_own_colours_is_an_island() {
        assert!(HtmlContent::is_island(r#"<p style="color: red">x</p>"#));
        assert!(HtmlContent::is_island(r##"<td bgcolor="#fff">"##));
        assert!(!HtmlContent::is_island("<p>colorless: no</p>"));
    }

    #[test]
    fn media_queries_see_the_shells_theme() {
        const ADAPTS: &str = "<style>p { width: 10px } \
            @media (prefers-color-scheme: dark) { p { width: 20px } }</style><p>x</p>";
        let width = |theme| {
            let traits = Traits { theme, ..Traits::default() };
            let mut body = HtmlContent::new(ADAPTS.to_string(), &traits);
            body.layout(600.);
            node(&body, "p").final_layout().size.width
        };
        assert_eq!(width(tokens::colors::Theme::Dark), 20.);
        assert_eq!(width(tokens::colors::Theme::Light), 10.);
        // On white, an island is told light whatever the theme.
        let traits = Traits { theme: tokens::colors::Theme::Dark, ..Traits::default() };
        let island = format!("{ADAPTS}<b style=\"color: red\">!</b>");
        let mut body = HtmlContent::new(island, &traits);
        body.layout(600.);
        assert_eq!(node(&body, "p").final_layout().size.width, 10.);
    }

    #[test]
    fn summary_reads_like_cpp() {
        let report = Report { scripts: 2, handlers: 1, ..Default::default() };
        assert_eq!(report.summary(), "2 <script>, event handler");
        assert!(Report::default().is_empty());
    }
}
