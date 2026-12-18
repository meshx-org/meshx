# The Rust shell

The MeshX shell, the desktop app, is written in Rust on
[gpui-ce](https://github.com/gpui-ce/gpui-ce) (GPUI Community Edition, a fork of
Zed's GPUI, Apache-2.0).

Why gpui-ce rather than Zed's GPUI:
- it already has backdrop blur and smoothed (squircle) corners;
- it writes each shader once and cross-compiles it to Metal, HLSL and GLSL;
- it takes UI-framework changes that upstream won't.

A spike on upstream GPUI (glass, transforms, a retained tree) measured
~0.4 ms CPU frames for 2,000 nodes on Linux.

![The Rust shell's window, light and dark: its own frame, GNOME's caption buttons, and a toolbar of MeshX glass over coloured rows](images/rust-shell.png)

## Layout

| Path | What |
|---|---|
| `Cargo.toml` | the workspace: the CLI, the shell's crates and the vendored gpui-ce crates |
| `rust-toolchain.toml` | the Rust version, with rustfmt and clippy |
| `wit/yel-ui`, `wit/meshx-data` | the interfaces the shell serves yel apps |
| `third_party/icons/` | the icons, copied in, not checked in (`MESHX_ICON_DIR`) |
| `crates/meshx-shell/` | the `meshx-shell` executable |
| `crates/meshx-runtime/` | `meshx-runtime`: runs yel apps (lib `runtime`) |
| `crates/meshx-services/` | `meshx-services`: the local store the apps read and write (lib `services`) |
| `crates/meshx-identity/` | `meshx-identity`: signing in to workspaces, without UI (lib `identity`) |
| `crates/meshx-tokens/` | `meshx-tokens`: MeshX's design tokens (lib `tokens`) |
| `third_party/gpui-ce/` | gpui-ce, vendored: its crates, licence and `REVISION` |
| `tools/vendor_gpui_ce.py` | vendors gpui-ce |

## Building

Install Rust with [rustup](https://rustup.rs). `rust-toolchain.toml` picks the
version. On Linux, install X11/xcb, Wayland, xkbcommon, fontconfig, FreeType and
the Vulkan drivers; on Ubuntu:

```sh
sudo apt install -y libfontconfig1-dev libfreetype-dev libx11-dev libx11-xcb-dev \
  libxcb-randr0-dev libxcb-shape0-dev libwayland-dev libxkbcommon-dev \
  mesa-vulkan-drivers
```

```sh
cargo run -p meshx-shell             # debug: our code unoptimised, gpui and dependencies at -O2
cargo run -p meshx-shell --release
MESHX_THEME=light cargo run -p meshx-shell   # any theme by name; dark by default
MESHX_TITLEBAR=1 cargo run -p meshx-shell    # the system's titlebar, not the shell's frame
cargo run -p meshx-shell -- app.wasm [uri]   # a yel app in the window (see Apps)
cargo test -p meshx-tokens -p meshx-runtime
cargo clippy -p meshx-shell -p meshx-runtime
cargo fmt -p meshx-shell -p meshx-runtime
```

`cargo build` at the root builds only the CLI (the root package); build the
shell with `-p meshx-shell`. The first build takes about a minute. A debug
build is about 6 GB in `target`. The
dependencies keep line tables only: full debug info for gpui-ce's tree is
about 12 GB.

Logs go through `env_logger`, at `info` by default. Use
`RUST_LOG=gpui=debug` to see more.

## Tokens

`crates/meshx-tokens` holds MeshX's design tokens, the same values the C++ shell
reads:
- `src/colors.rs`: every colour token in each of the ten themes, the palette
  and the accents (C++: `ui/tokens.generated.h`);
- `src/adaptive.rs`: the adaptive tokens (sizes, looks, motion) with their
  per-mode values (C++: `ui/adaptive_tokens.generated.h`);
- `src/lib.rs`, hand-written: `Traits` (theme, look layers, compact, touch,
  tinted, accent) and how a token resolves against them. The most specific
  mode a window meets wins, as in `ui/adaptive_tokens.cc`.

`tools/gen_tokens.py` writes the two generated files along with the C++
headers, from `packages/components/tokens` in meshx-shell. Don't edit them by
hand. Tokens are statics by path: `tokens::colors::bg::DEFAULT`,
`tokens::adaptive::toolbar::HEIGHT`; `find_color("bg.default")` and
`find_adaptive(...)` look one up by its path.

## Glass

`.glass(GlassFilter::regular(dark))` (or `::tinted(colour, dark)`) gives an
element MeshX's glass: UIKit's regular glass, as `gfx/glass.cc` draws it.
What's behind is blurred, bent by a lens at the rim, toned light or dark, and
lit along the edge. The sizes follow the element's shorter side, as
`PaintGlass` measures them.

It's a backdrop filter in gpui-ce. The renderers draw it in their
backdrop-blur composite (`gpui_render`'s `shaders/filters.rs`, `mod blur`), so
wgpu, Metal and Direct3D share one shader. `.tone(GlassTone::Mac)` (or
`MacTinted`, `MacPanel`, `MacSidebar`) tones it as the C++ shell's Mac
glasses, `MacPopover` as AppKit's popover, and
`.inactive(1.)` as an inactive window's: flat, with no lens or rim.

On a Mac, the look is the C++ shell's (`app/shell/shell_traits.cc`):
`MX_LOOK="apple macos"` turns it on, and the system's Liquid Glass setting
(`NSGlassDiffusionSetting`, or `MX_GLASS=tinted`) picks clear or tinted glass
(`src/look.rs`). The toolbar's groups, the sidebar's toggle, and their
shadows then follow `toolbar.platter-*`, as `AddPlatter` draws them, with a
platter's padding from `FollowBars`. Without `MX_LOOK` the desktop look has no
glass in the bar.

On the Mac the bars are over their panes (`toolbar.over`, `BarOver`): the
page starts 52 px down (`toolbar.pane-inset`, inside the pane's scroll, so it
scrolls up under the bar) and so does the scrollbar. Each bar draws the band
of the pane it covers (`PaneUnder`'s hard edge): what's under it blurred
(`toolbar.edge-blur`, a deviation: gpui's blur takes twice it), under the
page's colour at 90% (`toolbar.edge-tint`), with a hairline along its foot
(`toolbar.edge-line`), at rest too, as AppKit 26's. It's the bar's own
backdrop blur rather than the C++ shell's filter on the pane, so it blurs the
window under the page too; iOS 27's lighten and darken aren't ported.

Not ported yet: the inactive window's ink and its 0.2 s fade, panel glass on
menus and toasts, the iOS 27 glass, and the hump. The lens is measured on round corners, even where the corners are
smoothed. Small differences from the C++ shell's pixels are expected: the
backdrop's brightness is read from nine samples of the soft blur rather than
from a second, wider blur.

## Scroll edges

A ScrollLane's ends fade, or blur the way iOS does, where its content runs
past them, as the C++ painter draws `-mx-edge` (`FadeEdges` and
`kEdgeBlurSkSL` in `gfx/tree_painter.cc`). In gpui-ce it's a content filter,
`.edge(EdgeFilter::fade(horizontal, reach))` or `EdgeFilter::blur(.., tint)`:
the element's subtree is drawn into its own layer, and the renderers'
content-filter composite draws the edges, so wgpu, Metal and Direct3D share one
shader. On a scrolling element gpui cuts the edges itself each frame from its
scroll (`CutEdges`: an edge only once the content has run more than a pixel
past it, reaching at most half the view).

- Faded: the content's opacity follows `FadeEdges`'s seven stops (1 − (1 − t)³).
- Blurred: the blur passes' deviation at each point is the edge's eased
  strength times its most, 12 (gpui's blur radius is the deviation). This is
  the continuous form of the five copies `kEdgeBlurSkSL` mixes between. Over
  the first twelfth, the unblurred is mixed in, because the half-size blur
  can't be sharp. The wash, `bg.default` at 0.55, rides the same ramp.

On the Mac look a lane's ends are AppKit 26's soft scroll edge instead,
whatever the app asks for (`EdgeFilter::soft`). It's the edge Mail's message
list has under its toolbar. AppKit itself draws it only under a bar, never at a
lane's ends, so its shape is carried over along the lane's reach.
`tools/mac_reference/SoftEdgeReference.swift` lays out a split view as Mail
does (`REF_THREE=1 REF_AUTO=1 REF_KEEP=1`), its list being a black column,
one-point stripes and text. Its layers (`REF_LAYERS`) are the soft pocket's:

- `PocketMask`: a box blurred with radius 20;
- `PocketBlur`: a variable blur;
- `LuminanceAdjustment`: the page's background at 0.85 over the content.

The capture, inverted to sRGB, measured over the reach R (the bar's 52 points
and 28 below it), with t the fraction of R from the edge:

| | at the edge | half | gone |
|---|---|---|---|
| page colour over the content | 0.82 | 0.51 R | 0.95 R |
| the content's blur (a deviation) | 1.7 pt | 0.51 R | 0.7 R |

Both follow one mask, m = P((0.514 − t) / 0.18), with P the normal
distribution: the wash is 0.82 m and the blur 1.7 pt × m, as on iOS (the blur
1.6 m). The shader takes the same mask along the lane's reach, with the wash
in the page's colour (`bg.default`). Where the blur is under two pixels it mixes
in the unblurred content, since the half-size blur can't be sharp. A renderer
test checks the profile on wgpu and Metal.

The lane is laid out as in C++: the root holds the bars, the viewport scrolls
and has the edges, and the content is inside the viewport. Each end reaches
`fade` (48 by default).

## The window frame (Linux)

As in the C++ shell (`platform/linux/client_frame.h`), the toolbar takes the
titlebar's place: GNOME's round caption buttons sit at its end, and the
toolbar moves the window. A double click maximizes; a right click opens the
window manager's menu. Only the bar itself does: a press on a control in it
(a button, a field, a menu) is the control's, however quick, and a double
click needs both presses on the bar, so one that starts on the sidebar
toggle and ends where the toggle was doesn't maximize. The bar draws its own
surface under everything in it and acts only when that surface is what's
under the pointer (gpui's hit test). `crates/meshx-shell/src/frame.rs` draws it with gpui's
client-side decorations, as Zed's `client_side_decorations` does.
- **Where the window's alpha reaches the compositor** (Wayland, most X11),
  it's framed like a GNOME window: 12 px corners, a shadow in a 12 px margin,
  a thin outline outside and a hairline inside. It resizes from the margin.
- **Where it doesn't** (NVIDIA's Vulkan on X11: the surface offers only
  opaque alpha), it's opaque, its corners cut by X11's SHAPE. It resizes from
  a 6 px band inside its edges. Zed draws the margin anyway, and on such a
  machine the margin comes out black.
- Maximized or tiled, it's square, with neither.

Only Linux X11 (NVIDIA, the opaque case) has been run. Wayland and the framed
case are untested.

On macOS the titlebar goes too, as the C++ shell's (`platform/mac/mac_window.mm`,
`LayoutWindowControls`): the window's titlebar appears transparent, the content
fills it, and the system's traffic lights float over the sidebar's bar, 16 px
in and centred in it (gpui's `traffic_light_position`, set from their real
height). gpui-ce gained `Window::window_controls_bounds` (MeshX's), the lights'
union from AppKit's buttons, so the bars make room for them: the app selector
takes a row of its own under the sidebar's rule, and with the sidebar closed
the toggle sits 8 px after them. The bars are the titlebar through the same
`Caption` as Linux's (`app_owns_titlebar_drag`, so AppKit neither drags from
its own titlebar strip nor holds back clicks there); a double click does what
the system's "double-click a window's title bar" setting says. Full screen
puts the system's titlebar back. `MESHX_TITLEBAR=1` keeps the titlebar.
Windows keeps the system's titlebar for now.

## Apps

The shell opens a workspace, lists its apps, and opens them. There are three places:
- **This device**: the shell runs the workspace's server itself.
- **A cloud workspace**: the signed-in account's.
- **Development**: query-demo's.

In each, the app selector is app-registry's `GET /v1/apps`, and each app's build comes from
`GET /v1/apps/{id}/component`, cached by ETag. `meshx-shell [id | app.wasm] [uri]` opens one first:
an app by its id (`axiom-next`), or a build from disk. An app runs in the window, in the C++
shell's desktop chrome (`app/window/`):
- **The sidebar**, 240 wide and flush to the window. Its 44 px bar holds the
  app selector (a pill) and the sidebar toggle. An app's SVG logo is drawn
  from its vectors at the size it's shown, as the C++ shell draws it, not
  through gpui's `img` (which draws it at its own size and shrinks it, jagged). Below a rule are the app's
  `app-action` (its main button, a Button or ActionMenu drawn as it is
  anywhere else), its `app-search` (on a wide window, the
  app's field alone; the magnifier and clear button are a compact window's)
  and `app-nav`, which scroll, then Settings at the foot. A hairline and a grip mark its edge.

  It behaves as the C++ shell's (`crates/meshx-shell/src/sidebar.rs`): the toggle
  closes it, and then sits at the toolbar's start. The grip drags it between
  180 and 480 px; dragged under 120 it snaps closed, and 20 px back it
  opens again (let go closed, it opens later at 180). A double-click on the
  grip resets it to 240. On the grip, after a press, the arrows step 16 px
  (48 with Shift), Home and End go to the limits, and Enter toggles. Closed,
  resting the pointer on the window's left edge for 250 ms slides it in as
  a floating panel, which slides out 220 ms after the pointer leaves. The
  grip and edge brighten while hovered or dragged.
- **The toolbar**, as high as the sidebar's bar: the app's `app-leading` at
  its start, `app-title` in the middle (else its title), its `app-actions`
  at the end. An empty group takes no room.
- **The second row** (`app-toolbar`), what shapes the content: a list's views,
  its filters, its display options (Projects' `view-bar.yel`). Its rows are 8
  apart, and it takes no room while the app puts nothing there.
  - MeshX's own look (Linux's) puts it at the top of the pane, inside the
    pane's border: 12 px in, 8 px over and under, a rule under it. This is the
    web shell's layout (`shell.svelte`).
  - The Mac look puts it in the bar, under the title row, 12 in and 8 over its
    foot, as Finder's list header is. The bar's hard edge (blur, tint and the
    line) covers both rows, with the one line under the second
    (docs/mac-toolbar.md).
    - The bar measures the row each frame (`on_children_prepainted`). The
      main pane's page starts that much lower than `toolbar.pane-inset`, and
      the pane is drawn again when the height changes.
- **The pane**: the app's root on a card with 12 px corners and a 1 px
  border, 6 px in from the window. It scrolls; the app's content fills at
  least its height.

The registry's `app_handler.layout` picks how a screen is framed, as the C++
shell's `AppArea::SetLayout` does. The first handler with a layout whose
`intent_filters` pattern matches the app's location decides: `/**` is
anything further down, and the query and fragment don't count
(`apps.rs`'s `layout_for`, after `app_handlers.cc`'s `LayoutFor`). Re-read
on each render, so following a link can change it. The layouts:
- **Two columns** (the default): as above.
- **Three columns** (Mail, `meshx.mail-next.browser`): the toolbar and pane
  narrow to a 384 px column for the list, then a 1 px rule in
  `border.default`, then the open item's column. That column has a bar of
  its own, with no title, holding `app-detail-actions`; the window controls
  sit at its end. Under it is a framed pane that scrolls `app-detail`.
- **Settings**: a rule under the toolbar, and the pane unframed. No app in
  the local registry that runs here uses it yet, so it's untested on screen.

Mail checked side by side with the C++ shell's Linux build, both on the same
mail-jmap data, in three columns: its list (dividers, one-line previews cut
with an ellipsis), and a message open in the detail column with its actions,
in groups, in the detail bar, and its order card's details.

With no app open it's the same chrome, saying "Choose an app to open."
Tested with meshx-shell's Cloud console (`apps/cloud-yel/yel-out/cloud.wasm`),
which mounts in about 60 ms, and Axiom (`apps/axiom-yel/yel-out/axiom.wasm`),
checked side by side with the C++ shell. (The screenshots below predate the
chrome: they show the earlier glass toolbar.)

![The Cloud console, a yel app, in the Rust shell: its nav in the sidebar, its breadcrumb and Create button in the glass toolbar, and its Create sheet open in glass over the applications table](images/rust-cloud-app.png)

It's split as the C++ shell splits it (`runtime/app_dom.h`, `app/yel_renderer.cc`):
- `crates/meshx-runtime`: the app runs as a wash service on a wash host of its
  own, on a thread of its own, for as long as its window is open (below,
  "As a wash service"). Its
  `yel:ui/dom` calls build a shadow of the tree and record ops (`dom.rs`'s
  `AppDom`). Each turn (`mount`, a `dispatch`, a `set-intent`) hands the
  shell one batch, so the app can move to a process of its own later
  (docs/app-processes.md). The imports are bound from the C++ shell's WIT
  (`wit/yel-ui`, `wit/meshx-data`). The app's own export is found by
  name, since its package differs per app. wash links WASI 0.2 and 0.3.
- `crates/meshx-shell/src/yel.rs`: the shell's tree (`dom.rs`'s `Tree`) is
  drawn with gpui. It handles the base tags (VStack, HStack, Box, Text) and
  yel's style vocabulary in MeshX's tokens. It also draws the widgets the
  Cloud console's first pages use: Button, Input and Textarea (gpui's
  editable text, so typing, selection, IME, the clipboard and undo are
  gpui's; the app hears `input` on each edit, `change` on Enter in one line,
  and `keydown`/`keyup` named as the web names keys, told before the field's
  own keys act, as `EventRouter::TellApp` tells them; a `value` the app says
  replaces what's typed unless it's the app catching up with the user, as
  `yel_renderer.cc` holds one back; a `title` Input is a document's title;
  no `password` type, which the C++ shell refuses too), Icon, the nav (NavSection, NavTree, NavLink), List and
  Item, Tabs, Switch, Checkbox, InlineMessage, Badge, Kbd, EmptyState,
  ScrollLane, Breadcrumb, Table, Sheet, FormField, RadioGroup, Menu,
  ActionMenu (on a wide window, a split button as the web's
  `action-menu.svelte` draws it: the main action and an icon-sized caret,
  joined, each with its own shine, squared where they meet, a rule between
  them; the caret opens the rest in a menu at its end; a phone's FAB menu
  isn't here), ButtonGroup (its buttons joined, as `JoinButtonGroup` and the
  web component join them: square between, one border at each seam; across
  or down by `orientation`; groups of groups 8px apart), Tree (with
  `dividers`), Separator (upright as a toolbar's divider), Swatch and
  DescriptionList (dates and numbers worded as `description_list.cc` words
  them), Plot and Mark (`components/plot.cc`: an app's `x` and `y` scales,
  bands or a line, as JSON; rules every `gridY`, dashed every `gridYMinor`,
  and between bands; `yTicks` in a `gutter`; with `stepHeight` as tall as
  its units and scrolling, opened once at `scrollTo` and from then on the
  user's; the `minutes-of-day` now line, moved each minute; its Marks, through
  a `for`, placed by `x`, `y0`, `y1`; a drag on empty space shows a marquee
  and tells `select` its band and from where to where, as the guest's
  `selection`, a press on a Mark being the Mark's). Each
  follows its C++ component (`components/*.cc`) and its tokens. Any other
  widget is an outlined placeholder with its tag in small muted type, its
  children inside, as the C++ shell shows one, so a gap shows. A row or link with a `to` takes the app
  there (its `set-intent`), and an intent the app starts for a place of its
  own does the same. A fragment (a component's or a `for`'s), and a box
  styled `display: contents`, is laid out as CSS's `display: contents`, as
  the C++ shell lays it out, and the page is
  as tall as the pane or its content, whichever is more, so a `h: full`
  under it resolves (a board's lane).
- `crates/meshx-shell/src/ui/mac_menu.rs`: on a Mac (`MX_LOOK="apple macos"`), a
  Menu's and an ActionMenu's list opens in a window of its own, past the
  owner's edges, as AppKit's do: gpui's `AnchoredPopup`, which gpui-ce now
  places on macOS too (a borderless child panel against its anchor, flipped
  or slid to stay on screen). It's drawn as `NSMenu` draws on macOS 26,
  matched side by side at 2x (`tools/mac_reference/MenuReference.m` for the
  metrics): the system's glass under it, its content layer as round as the
  glass (so its shadow is), a row lit in `selectedContentBackgroundColor`.
  All public AppKit. Its window becomes key, as AppKit's does, and is never
  main: its glass is drawn as an active window's, and the keyboard is its
  own (arrows light a row, Return chooses, Escape closes). Its owner stays
  main, which gpui-ce on macOS now counts as active (key, or main while a
  panel of the app is key), so the owner keeps its active look. A press
  elsewhere, or the owner going to the back, closes it. Not yet: Select's
  listbox.
- `crates/meshx-shell/src/yel_drag.rs`: drag and drop within an app's window, on
  gpui's own drag (`on_drag`, `on_drag_move`, `on_drop_alt`), in two kinds.
  - Content (`yel:ui/content`), as the C++ shell drags it
    (`YelRenderer`'s `ui::DragClient`): an element that `offers` lifts what
    it gives once the pointer moves; the innermost element under the pointer
    that `accepts` some of it, and isn't it or inside it, is tinted 10% in
    the accent with a 2px ring; letting go there tells it `receive`, with
    only what it takes and its `index` among its children (`IndexAt`'s
    count, a wrapping row a line at a time); the element dragged from hears
    `offered` (`move` before `copy` before `link` within an app). One that
    `follow`s hears it come over, with the types, and leave. Under the
    pointer is the offer's label in a pill (`LabelPicture`), else the
    element itself. Only text and handles reach the app. Table rows and Tree rows
    offer and accept as any element does, so a list reorders by its rows'
    offers and its own `accepts` and `index`.
  - The web shell's reorderable lists, `Sortable`, `SortableItem` and
    `DropZone` (`widgets/sortable.svelte`; the C++ shell has none): an item
    is dragged within its Sortable's `group`, by the `handle` its Sortable
    names if it names one (`#id`, `[attr]`, `[attr=v]`, `^=`, `$=`, `*=`);
    over another item of the group a 2px accent line with a ring at its
    start (the web's `Line`) shows the side it would go, halfway across the
    Sortable's `gap`; a zone of the group it's over is tinted. Letting go
    beside an item tells its Sortable `reorder` (`{"id","targetId","edge"}`),
    in a zone and beside none tells the zone `accept` (`{"id","zone"}`), as
    the web's do. The dragged item is drawn at 40% and again under the
    pointer at 90%, at its size.

  Escape puts either back, telling the source `offered(none)`. A drop
  outside any target tells it the same.
  - Out of the window and in from other applications, as the C++ shell's
    `DeviceContent` has it. A content drag that leaves the window carries
    what may go everywhere: text as text, a handle that names a file as the
    file, a URL as `text/uri-list` (and as plain text where there's none);
    the element dragged from hears `offered` with how the other application
    took it. Brought back over its own window it's an in-app drag again.
    From another application, text stays text, and each file and any other
    bytes become a handle granted to the app (`runtime::grants`, the C++
    shell's `AppContent`: `h` and 128 random bits, read by the app through
    `meshx:data/handles` `open`, `describe` and `read`, at most to read);
    it's taken as a copy first. Media types come from `mime_guess`.
  - That needed gpui's platform layer: `ExternalDragPayload::Items`
    (`DragItems`: items of typed `DragFormat`s or a file, and the
    `DragOperations` allowed), `FileDropEvent::EnteredItems` for typed drops
    in, `FileDropEvent::Finished` with the operation taken, and
    `Window::cancel_platform_drag`. X11 had no drag source, and read only
    files: `gpui_linux/src/linux/x11/xdnd.rs` speaks XDND 5 both ways.
    Wayland offers and reads every type (`wayland/client.rs`). macOS writes
    `NSPasteboardItem`s and reads plain text, URLs and HTML; it isn't built
    or run here. gpui also set `XdndAware` with an atom it interned as
    "XA_ATOM" rather than the `ATOM` type, which hid its windows from other
    toolkits' drags; it's the `ATOM` type now.

  Not here yet: scrolling a list as the pointer nears its edge.

The engine is wash-runtime's (`runtime::engine()`, wasmCloud's host, the one
the meshx CLI and the server run their workloads on), with the component model's async
ABI on: `mount` and `dispatch` are `async func`s. That way the services an
app talks to can run here as they do on the server, on the same wasmtime. A
UI app isn't a wash *workload*: a workload component gets a fresh instance
per call, and its warm pool is a cache that drops an instance on a trap, a
timeout, or a burst, which would reset the app. It's a wash *service*, a
workload's one long-lived instance (below).

Icons are the C++ shell's Phosphor files (`third_party/icons/<variant>/`,
or `MESHX_ICON_DIR`), served to gpui as assets (`crates/meshx-shell/src/icons.rs`)
and drawn as masks in their ink: the colour they name, else the nearest `fg`
above them, a button's ink, else `fg.default`. Sizes follow `ui/icon.h`'s
ladder: inline 14, chrome 16, row 18 (the default), display 24. A variant
this checkout lacks (the icon source ships one bold file, so the C++ shell
draws no bold icon at all) falls back to its regular drawing. The shell's own
`mx` marks, the avatar's presence and status glyphs, are built in as in
`gfx/icons.cc`.

The nav follows `components/nav_section.cc` and `nav_tree.cc` in the
`list.*` tokens: a section's uppercase heading over its rows; a tree's 28 px
rows, 20 px further in per level, muted until hovered or current, with a
badge pill. A row goes to its `to`. A parent's icon well shows a caret on
hover and opens or closes it, for as long as the app runs.

The app's root draws on the C++ shell's page base: 16 px text on 1.5
leading. Styles follow `app/yel_style.generated.h`: besides spacing, sizes,
alignment and colour, `flex`, `display` and `flow` (a box made flex is a
row, as in CSS), `self`, `margin.*`, `position` and `inset.*`, `font.style`,
`font.family` (`mono`, as the `mono-*` type roles), `text.decoration` and
`cursor`. A `type` role applies before the other styles, so a `font.weight`
beside it wins.

Select (`components/select.cc`, its listbox from `menu.cc` and
`popups.cc`), Spinner (`gfx/spinner_content.cc`), Avatar
(`components/avatar.cc`), StatusBadge, Alert and Tooltip
(`status_badge.cc`, `alert.cc`, `tooltip.cc`), Menu (`menu_button.cc` on
`menu.cc`) and Dialog (`dialog.cc`, `titled_dialog.cc`) follow their C++
sources value for value. A tooltip shows after `motion.tooltip-delay`, 6 px
off its side. A menu opens under its button at its `align` edge; a dialog
over the whole window on its scrim (the window-wide overlay open sheets
use). Clicking outside closes either, and a dialog tells its app (`close`).
Not yet: keys (arrows, Return, Escape), flipping to the other side when
there's no room, the dialog's scrim blur and grain, enter and exit
animations, and the large and row dialog layouts.

gpui paints a box shadow under the whole box where CSS clips it to outside,
so an avatar's ring is two bands outside it instead. The vendored gpui grows
an outer shadow's corners with its spread, as CSS does, so rings (a
dialog's, a menu's) are concentric with their box: `spread_corner` in
`third_party/gpui-ce/crates/gpui/src/window.rs`, a local change to carry
over when re-vendoring.

**Culling** (`src/cull.rs`) draws only what's near the window, as nsh's
content culling does. In a container with eight or more children (after
fragments are flattened, so a `for` loop's rows count), a child far from
the window is drawn as an empty box the size it last was. It isn't built,
its text isn't shaped, and Taffy doesn't lay it out.
- "Near" is within a window's height or width of the window. Where each
  child is comes from the frame before. A stand-in that lands near the
  window asks for another frame, which draws it, a window's height before
  it shows.
- A child never drawn: a container's first six new ones are drawn; the
  rest stand in at their drawn siblings' average height (120px when there
  are none) until they come near.
- Nothing is culled while assistive technology is reading the window
  (`Window::is_a11y_active`), since it reads what's off screen too, or in a
  drag's picture.
- Measured on Xephyr (debug build), opening mail-next's 18-message thread:
  the slowest draw went from 143 ms to 47 ms, and a resize step from about
  54 ms to 30 ms. A message drawn for the first time as it nears costs one
  slower draw (up to about 77 ms) while scrolling.
- Not yet: rows a widget draws itself, such as a `Tree`'s or `Table`'s,
  aren't culled. A stand-in keeps its height from when it was last drawn, so
  after a resize the content can shift as it's drawn again. Keyboard focus
  in a culled child is lost.

**Regions as views** (`src/region.rs`). An app's main and detail regions
are each a gpui view (`Region`), which the shell places cached
(`Entity::cached`). A frame that doesn't touch a region replays its last
one instead of building, laying out and painting it again.
- A region draws again when the app notifies (it observes the `AppView`
  entity), when it notifies itself (hover, a scroll in it, a widget's own
  state), when its bounds change, when the shell's look changes (the `Look`
  global), and when the window is refreshed (assistive technology coming or
  going).
- gpui draws a cached view again for its own notifications only, not for
  those of entities it reads. So a region has to observe what it draws
  from.
- The sidebar, toolbar and sheets are still drawn in the shell's own
  `render`.
- Measured on Xephyr (debug build): opening mail-next's thread, the slowest
  draw is about 35–47 ms; a scroll step averages 15.5 ms (24 before), a
  resize step 20 ms (30 before).

**Widgets as components** (`src/ui/`). Every widget the shell draws for an
app is a gpui component (`RenderOnce`), as Zed's `ui` crate and nsh's are:
- controls: Button, ButtonGroup, Select, Menu, ActionMenu, Tabs (and
  yel's SegmentedControl, its secondary track), RadioGroup, Switch and
  Checkbox (`Toggle`), TextField (Input, Textarea), Chip;
- content: Badge, Kbd, StatusBadge, Alert, InlineMessage, Spinner, Avatar,
  EmptyState, Icon, Separator, Swatch, Breadcrumb, Tooltip, Placeholder;
- collections: List and ListRow (Item), Table, Tree, DescriptionList,
  FormField, ScrollLane, Plot (its Marks, `Scale`, `Tick`), and the
  settings rows, `SettingsGroup` and `SettingsRow` (yel's ListGroup and
  ListRow, the web's `list-group.svelte` and `list-row.svelte` as a wide
  screen has them);
- the sidebar's: NavSection, NavLink, NavTree, NavSwitcher;
- over the page: Dialog, Sheet, and `Popover` under Select, the menus and
  yel's Popover (its PopoverTrigger a Button, ghost and icon-sm unless
  said; its PopoverContent the panel, `ui::panel`).

The panel is a menu's surface (`menu.glass` on a Mac, the overlay fill
elsewhere), 240 to 340 wide, 8 in, 4 under its trigger and hung from its
`align` edge. A press outside it or Escape closes it, and so does a press
inside unless it `keep`s (a panel of settings, as Projects' Display options).
A Select's list in it is a press inside, so it doesn't close the panel.

On a Mac (the look's pop-ups are a Mac's, `select::mac_pop_ups`) yel's
Popover opens its panel in a window of its own, as AppKit's popovers and the
menus are (`ui::open_panel`, gpui's anchored popup): it can hang past the
window's edges, and its surface is the system's glass (`NSGlassEffectView`,
12 round), so what's behind it, the desktop included, shows through as
AppKit's does. The window draws the PopoverContent from its node each frame,
reading the app, so gpui draws it again as the app changes it. It opens
hidden at the panel's widest (340), lays out what it holds, takes that size
and only then shows, so it doesn't jump: resizing an anchored popup places
it again on its anchor in one move (gpui-ce's Mac window keeps its
`PopupOptions`), and a popup opened hidden joins its parent as it's shown.
Escape closes it, as does a press in its owner or the app going to the back.
A Select's menu opens from it as from the window: while the menu has the
keyboard the panel still counts as active (a window looks active while a
child popup of its is key), so the menu isn't closed as its window "went to
the back", and AppKit draws its glass active (the popup panel class answers
`_hasActiveAppearance`), not flat.

In its owner's window (a compact Mac look's), its glass is NSPopover's
(`GlassTone::MacPopover`), measured over
pages of one colour (tools/mac_reference/PopoverReference.swift, macOS 26.6).
It tones what's behind it by its luma and keeps its colour: in dark, black
shows as 18 grey and white as 113, and a red page stays red, deeper. In
light, black shows as 192 and white as 251, the colour paler. The shader's
fit (`glass_popover`, in sRGB, as the captures are once the display's grey
ramp is undone) is within 5 of 255 on every page measured. A Switch or
Select in its rows is a form's (docs/controls.md).

A Chip is the web's `chip.svelte` (24 or 28 high, a capsule, a hue's dot or
an icon, a remove mark). On Apple's looks it is glass, as their bars'
buttons are (`glass.material`): plain glass, or chosen, the glass tinted,
not filled: the accent at 0.22 over it, the label in the accent. (A glass
tint's alpha is how far its colour goes over the glass, UIKit's included;
an opaque one is the prominent glass.) Elsewhere, the web's: an outline on the
layer, chosen the accent at 15% with a 50% ring.

They know nothing of yel: `yel.rs` reads a node and hands a component its
props, children, callbacks and the node's style. Left as functions of
`Draw`: the stacks, boxes and Text, which are the app's tree itself (the
C++ shell lays those out directly too), and Html, which is Blitz's element.
- The node's style goes over the widget's look, so the app's word wins, as
  the C++ shell's `YelRenderer::DrawUnder` puts `entry.styles` back over a
  widget's look. The style is data (`Restyle`: the node's styles, the
  traits, its scroll handle), so a component can apply it as it renders,
  after `Draw` is gone. A widget that didn't take its node's style before
  (Icon, Table, FormField, the nav pieces) still doesn't.
- A widget with state that may be lost keeps it in its element state
  (`Window::use_keyed_state`, keyed by node), not in `AppView`: a Select's
  or menu's open list, whether a tooltip shows. Changing it draws again
  only the region it's in. A widget culled off screen, or no longer drawn,
  forgets it: an open list closes.
- State that must last as long as the app runs stays with the app view and
  is handed in, with a callback to change it (Zed's controlled components):
  which Tree and NavTree rows are open (`flipped`), a field's text
  (`fields`, synced with the app's `value`).
- A Tree builds only its visible rows: `Tree::rows` places its items and
  asks the caller for each visible row's parts while `Draw` is still there.
- A popup is built by a function of `Ink` and owned data (`select_list`,
  `menu_list`, `tooltip_bubble`), which the popover calls only while it's
  open. A popover's trigger is anything that's a `Trigger`: a div (Select's
  field) or a `Button` (a menu's).

**Scrollbars** (`src/scrollbar.rs`) are drawn over every pane that scrolls:
the app's main and detail panes, the sidebar, and any app node with
`overflow` `auto` or `scroll`. They follow Zed's look, written fresh: no
track, and a thin rounded thumb in the text's ink.
- The thumb shows while the pane scrolls or the pointer is on the bar's
  10px strip. It fades a second after.
- It thickens under the pointer, drags, and a press beside it brings it
  there.
- gpui has no scrollbar element, only its pieces. A pane tracks a
  `ScrollHandle` kept from frame to frame. The bar is the pane's last child:
  absolute and of no size, it reads the handle's bounds and reach, and
  draws over the content wherever the content has scrolled to.

**Html** (`src/html.rs`) lays its body out with
[Blitz](https://github.com/DioxusLabs/blitz) 0.3 (html5ever, Stylo, Taffy,
Parley) and paints it with gpui. Blitz's `anyrender` scene turns into gpui
quads, paths, shadows and glyphs. The glyphs come from the font files Parley
shaped with (`TextSystem::font_id_for_face`, below), so its text is gpui's
own, as litehtml's is the shell canvas's in C++. The host's rules are
`html_content.cc`'s:
- the shell's ink at 14 px on 1.5, accent links and no body margin;
- a body with colours of its own (an island) in black on white;
- `prefers-color-scheme` follows the shell's theme, except in an island,
  which is always told light because it sits on white;
- the report line of what a sanitizer would take out;
- a pressed link goes to the shell (`meshx://` in the app, the web and mail
  to the system), never followed in place.

What keeps a hostile body in:
- Nothing runs: Blitz has no script engine.
- Nothing loads: every fetch (images, `@import`, fonts, frames, `data:`
  URLs) goes to a provider that answers none of them and only notes them
  for the report.
- Blitz never sees an input event, so it never navigates or submits a form.
- No fields or frames: `input, textarea, select, iframe, object, embed` are
  `display: none !important` in the host's user-agent sheet, which beats
  anything the body says. So a body can't put up a password prompt.
- Nothing it paints leaves its box. The scene clips to the body's bounds
  before any layer, and `position: fixed` resolves against the body,
  because the body is Blitz's viewport.
- A panic in Blitz drops that body and logs it; the shell keeps going.

Every body shares one font collection (`fonts()`): the system's fonts, found
once, and the bullet font. Blitz otherwise scans the system's fonts for each
document it makes. That was about 12 ms a body in a debug build, so 220 ms
of the 360 ms it took to open an 18-message mail thread.

Unit tests cover these rules (`cargo test -p meshx-shell html::`). gpui clips
to rectangles, so a rounded `overflow: hidden` clips square. A layer's
opacity multiplies into what's in it. Filters, blend modes, CSS masks and
synthetic bold or italic aren't drawn. SVG is off.

Checked side by side with the C++ shell on Axiom's pages (Overview, Items,
Escape hatches, Drag and drop, Schedule, Board, Isolated HTML, Cloud nav,
Capabilities) and the Cloud console. Its Components page draws blank in the
C++ shell for now, so the widgets on it were checked against the source's
numbers there.

Toast and EventSource draw nothing in place, as in the C++ shell, but the toast it
shows over the window and the stream it holds aren't here yet.

Not yet: Plot and Mark, RichTextEditor, the app selector's menu, intents to
other apps, a process per app, and JS guests' `meshx:query-js`.

### The network

An app's `wasi:http` requests go out through wash's own client
(`DefaultOutgoingHandler`: a connection pool per app, the system's TLS roots,
no redirects followed), behind the C++ shell's rules
(`runtime/network_service.h`; `crates/meshx-runtime/src/egress.rs`). An app reaches
only the **endpoints** it was granted, by origin; anything else is refused
before a connection is made. A `session` endpoint's requests carry the user's
credential, which the app never sees.

What an app gets is the shell's to say (`crates/meshx-shell/src/network.rs`), as
the C++ shell's `AccountService` says it:

- **Signed in** (`~/.local/share/meshx/accounts.json`, the C++ shell's file,
  so signing in there signs this shell in too): the open workspace's
  endpoints, and the app's grants there by its id, paths and methods
  included. The account's token goes with a `session` endpoint's requests,
  refreshed a minute before it expires, and only to the workspace's own
  origins (its API, its server, its store, its `session` endpoints).
- **Signed out**: the C++ shell's development settings, against the web
  shell's catalog (`cloud-api`, `public-web`) and the dev servers
  (`drive-jmap`, `mail-jmap`, `calendar-jmap`, `matrix`, at
  `SHELL_<NAME>_URL`):

```bash
MX_ENDPOINT_GRANTS=public-web,cloud-api MX_DEV_TOKEN=… cargo run -p meshx-shell
```

Neither set: nothing goes out. A path that hides a `..` (however it's
encoded) matches no grant, and an `Authorization` the app set itself is
dropped. Not yet: the dev servers on `*.localhost`, which wash refuses as
host loopback.

### Signing in

`crates/meshx-identity` is the C++ shell's `identity/` (docs/sign-in.md): where an
email signs in (`discovery`), OpenID Connect with PKCE
(`oidc`, the `oauth2` crate for the OAuth requests, sent through our own
client: no redirects followed, a MiB at most), the loopback redirect
(`loopback`), the workspaces (`directory`), who's signed in (`accounts`) and
their refreshed token (`credentials`). The formats are the C++ shell's, so
the two shells share `accounts.json` and the Secret Service items
(`co.meshx.shell.identity`). Two differences: revoking at sign-out goes over
https only (the `oauth2` crate's rule; a local dev provider's isn't), and with
no accounts file nothing in the keyring is touched (the C++ shell purges its
items then).

```bash
python3 tools/dev_identity.py &
MX_IDENTITY_DEV=http://localhost:8092 cargo test -p meshx-identity --test live
```

The shell signs in as the C++ shell's does: signed out, sign-in covers the
window (`crates/meshx-shell/src/sign_in.rs`, the C++ `SignInScreen`'s steps and
words): the email, where it signs in (a company's provider, a personal
account, a self-hosted server, or the server's address typed in), the
browser, and the workspace when there's more than one. The network work runs
on a small tokio runtime of its own (reqwest's), and its answers come back to
the screen only if it's still on the step that asked. Signed in, the account
row at the sidebar's foot opens the switcher (`account.rs`): who's signed in,
their workspaces, adding one, signing out. Not yet: providers' logos, and
connecting by scanning a code. `MX_DEV_TOKEN` set: no sign-in (the
development settings above).

The fields are gpui-ce's `text_input` (`gpui_elements::editable_text`:
editing, selection, IME, the clipboard); Enter submits through an action
bound in the field's context.

To sign in on a desktop someone's using, without a browser:

```bash
python3 tools/dev_identity.py &
MX_IDENTITY_DEV=http://localhost:8092 MX_SECRETS=memory MX_SIGN_IN_BROWSER=approve.py \
  XDG_DATA_HOME=/tmp/mx cargo run -p meshx-shell -- app.wasm
```

`MX_SIGN_IN_BROWSER` is a command the sign-in page's URL is given to instead
of the browser (it posts the dev server's form and follows its redirect, as
the C++ live test's `Approve` does); `MX_SECRETS=memory` keeps tokens in
memory rather than the keyring, so sign-ins last until the shell quits. Both
are development settings, gone from a shipped build.

### Data handles

A List, Tree or Table whose `handle` names a data handle draws its rows
from it, as the C++ shell's renderer does (`crates/meshx-runtime/src/dom.rs`): the
`Item` (a Table's `Row`) the app put in it is a template, held out of the
tree, and the compound shows one row per record, the template said again
with the record's values where it has `field` bindings. The rows are the
shell's: their ids are out of the app's range and refused from it, and the
app never reads a value. Rows are keyed by the record's `id`, so a record
that didn't change keeps its row; a change to the template draws them all
again; at most 10,000 a compound.

A handle is the app's own (`meshx:data/handle`, written with `replace`,
`insert`, `set`, `remove`) or the shell's, granted to it by name
(`crates/meshx-shell/src/handles.rs`): for now only Axiom gets shell-next's two
demo handles, `items` and `files`, and it can't write them. A Tree nests
its Items by `parent` (another Item's `value`), with a caret per parent
that opens or closes it, and `layers` and `collapsed` as the C++ TreeView
has them.

A template's field is a `field` value (`attribute-value::%field`) or a string
that starts with `"\0field:"` (`"\0field:title"`), as yel-core's `field()`
writes it; a text node's content may be one too. yel views say it that way,
since a yel attribute can't be a `field` (yel2's `docs/typed-handles.md` is the
typed design), and so Axiom's Items (handle) and Tree (handle) sections do.
The C++ shell and the browser hosts don't read the string form yet.

Not yet: the List's own `action` and `change` for a row, which the Rust List
doesn't have for any row yet.

### The store

An app that imports `meshx:query/store@0.2.0` reaches the open workspace's
fiber-server over HTTP, as the browser does. `crates/meshx-runtime/src/fiber.rs`
encodes each call as fiber-server's JSON wire, the port of `store-wire.ts`.
With This device, that fiber-server is the one the shell runs, on loopback
behind a key (`crates/meshx-services/src/workspace.rs`), on the store below.

`MESHX_STORE=direct` instead gives the app the store in the shell's own
process, with nothing between, to compare. That store is the meshx CLI's
(`meshx-query-store`, from meshx-org/meshx) on a SQLite database
(`crates/meshx-services`). The runtime binds the
canonical WIT with the store's own generated types
(`crates/meshx-runtime/src/store.rs`), so an app's `open` and `client.query` /
`mutate` / `describe` reach `QueryStore` as they are. The notes below are
about that path.

- The store is a git dependency on meshx-org/meshx, pinned to the commit of
  meshx-org/meshx#44, which adds it, until that's merged.
- The workspace's claim and a new database's rows are still the workspace
  fixtures of a meshx-cloud-services checkout beside this repository
  (`../meshx-cloud-services`, or `MESHX_CLOUD_SERVICES`), as This device's
  workloads are. They move to a meshx.co/v2 manifest once meshx runs those.
- The database is `MESHX_DATABASE`, else
  `$XDG_DATA_HOME/meshx/workspace.db` (`~/.local/share/meshx`). It's seeded
  once (a `.seeded` file beside it marks that); what the apps write stays.
  The claim is registered on every start, since the store keeps claims in
  memory.
- It opens on a thread of its own when the first app that imports the store
  starts (about 50 ms).
- The apps must be built against the canonical `meshx:query` WIT
  (meshx's `wit/query`). The
  browser's componentize-js copy (`s32` integers, flat handle functions, no
  `async`) is a different interface, `meshx:query-js@0.2.0`, which the JS
  guests import; the Rust shell doesn't serve it yet.
- The store's calls are `async func`s, so an app reads in a task it starts
  at mount and writes in tasks its handlers start. The runtime keeps the
  app's store running between turns (wasmtime's `run_concurrent`,
  `App::session`): a task that changes the tree wakes it, and its ops are a
  turn of their own. Pages mounts its frame (71 ops), then its load task's
  turn brings the spaces and pages.
- `cargo run -p meshx-services --example run_app -- <app.wasm> [uri]` runs an
  app headless with the store and prints its tree once it's quiet.

![Pages, a yel app on the canonical meshx:query, in the Rust shell: its spaces in the sidebar and its first page open, read from the local store](images/rust-pages-store.png)

`MX_WINDOW_SIZE=1120x1400` opens the window at that size, as the C++
shell's does (for capturing a whole page).

`MESHX_TEST_CLICKS="915,34;85,194;wheel:600,400,-400;type:a@b.c;key:enter"`
makes the shell click itself at those window points (`wheel:x,y,dy` scrolls
by `dy` pixels there instead, `double:x,y` double-clicks, `hover:x,y` moves
the pointer, `press:`, `move:` and `release:` drag in parts, `type:` types
into what's focused, `key:` presses a key by gpui's name, `wait` lets a turn
pass), one every `MESHX_TEST_CLICK_MS` (1500 by default), through
gpui's own dispatch. It's for testing on a desktop someone is using: gpui
reads X11's pointer through XInput2, which can't be sent to one window
alone. The runtime's test (`crates/meshx-runtime/tests/guest.rs`) runs the C++
runtime's test guest (`crates/meshx-runtime/tests/guest`).

### Other imports

What an app may import beyond the UI and the store answers rather than traps,
as in the C++ shell (`LinkProviders` in `runtime/wasmtime_yel.cc`), so an app
like Axiom (meshx-shell `apps/axiom-yel`) starts:

- `meshx:settings/store`: the device's settings store
  (`crates/meshx-runtime/src/settings.rs`), kept in
  `$XDG_DATA_HOME/meshx/settings.json` (`MESHX_SETTINGS` names another
  file). Each app reaches only its own scope, `app:<id>`; the shell's
  Settings dialog keeps its Appearance (`appearance.mode`, `.light`,
  `.dark`) in the same store under `shell`. Every entry is writable; scopes
  per workspace or user, and keys an organisation locks, are still to come.
- `meshx:realtime/session`: `open` fails with an unsupported version, which
  an app shows as "not available here".
- `wasi:http`: wash's, whose requests go to wash's egress. The app's
  workload allows no host (`allowed_hosts` is empty), so every request is
  refused (`http client not available`): the shell has no endpoints or
  grants yet (docs/network.md). Grants would be a wash `HostHandler` of the
  shell's, with `allowed_hosts` from the registry.

### As a wash service

Every app runs as a wash *service* (`runtime::start`,
`crates/meshx-runtime/src/service.rs`; the spike that led here is
`spikes/wash-service`). Until 2026-12-07 the runtime ran an app in a
wasmtime store of its own and linked its imports itself; that path is gone.

- **The app stays a reactor.** A yel component can be an app or a library
  other yel apps compose, so it has no `run`. The shell composes it, as it
  opens it, with the **run adapter** (`crates/meshx-runtime/adapter`, yel, 45
  lines). The crate's `build.rs` builds it from source, stripped (96 KB),
  as it builds the test guest, when it finds yel's compiler (`YEL`, by
  default meshx-shell's `external/yel2` beside this repository, after its
  `./bootstrap.sh`) and wasi-sdk 34 (`WASI_SDK`). The runtime builds it in
  (`include_bytes!`), and `MESHX_RUN_ADAPTER` names another; a shell built
  without yel needs that. The adapter's `main` is the service's
  `wasi:cli/run@0.3.0`, which also makes wash take it for WASI 0.3. It makes
  the shell's calls on the app one at a time: `session.next` hands it the
  next (`mount`, `dispatch`, `set-intent`, `title`, `unmount`) and
  `session.done` ends it (`meshx:shell`, `crates/meshx-runtime/wit/deps/meshx-shell`).
  The composition finds the app's `*/app-component` whatever its package.
- **The shell is a wash plugin.** It serves `yel:ui`, `meshx:data`,
  `meshx:settings`, `meshx:realtime` and `meshx:query`, from the app's
  `State`, which the plugin keeps outside the instance, plus the adapter's
  `session`. wash links WASI and `wasi:http` (above). The shell's loop
  (`lib.rs`'s `drive`) takes a turn after each call and whenever the app's
  own tasks change its tree. Each app has a wash host of its own, on its own
  thread.
- **A trap costs the app its memory, not its place.** wash starts the service
  again with a fresh store, up to `MAX_RESTARTS` (3) times. The call it
  trapped in ends, what it drew goes as a turn of its own
  (`AppDom::restart`), and the adapter mounts it where it was
  (`session.resume`). After the last restart the app stops with an error, so
  nothing waits on it. The plugin learns that an instance ended from a guard
  in its store's resource table, which wash drops with the store.

Checked: the runtime's tests run the test guest (`tests/guest.rs`), through
a trap, a restart and a remount, and past its restarts (`AppHandle::trap`, a
hidden test hook, makes the adapter's `next` trap). Axiom (meshx-shell
`apps/axiom-yel`) at `meshx://axiom-next/capabilities` gives the same tree
the old path gave, its store query included (481 ops, 144 nodes). It mounts
in about 130 ms, against about 100 ms on the old path; a restart remounts the
test guest in about 11 ms.

Not yet: endpoint grants (above), the server's own `QueryStore` plugin in
place of `store.rs`, and wash's memory limits on an app.

## Accessibility

gpui-ce reports to assistive technology through AccessKit (AT-SPI on Linux,
X11 and Wayland alike). It reports an element only when the element has an id
and a role. AccessKit takes a control's name from its label only, never
from the text inside it, so `crates/meshx-shell/src/a11y.rs` gives each control a
role and a name:

- An app's nodes keep their stable ids (`("yel", id)`). A node's role is its
  `role` attribute, else its component's (`Button`, `NavLink`, `Tabs`,
  `Select`, …). A box with neither that goes somewhere (`to`) is a link, and
  one with a `click` handler is a button. Its name is `aria-label`, else the
  text inside it for controls named by their content, else `label` or
  `title`. `aria-selected`, `-current`, `-expanded`, `-checked`,
  `-disabled`, `-level`, `-modal` and an input's value and placeholder go
  across. Rows the renderer draws itself (nav and tree rows, tabs, select
  options, menu items, radios, dialogs, sheets) get theirs where it draws
  them.
- Text is its own label node unless a control around it is named by it.
- The shell's chrome: the sidebar (navigation), the app picker (a combo box
  over a listbox), the toolbar, the main pane, the window buttons, the
  sidebar toggle and grip, the account switcher (a menu), sign-in's buttons,
  and Settings (a modal dialog: a list of sections, a radio group of modes,
  listboxes of schemes).
- Sign-in's fields are named by the label over them, as `<label for>` names
  an input, and say their placeholder.
- An app's `Html` content is Blitz's own accessibility tree
  (`BaseDocument::build_accessibility_tree`, behind blitz-dom's
  `accessibility` feature): HTML-AAM's roles for its tags, ARIA's for its
  `role`s, `aria-labelledby`, and what `display: none` or `visibility`
  hides. `html.rs` puts it under the body's own Document node, each node
  where Blitz laid it out, and a screen reader's press on a link opens it
  as a click does. On the way it fills in what Blitz's tree leaves to the
  reader: elements are named by their text (AccessKit reads no name from
  Blitz's `labelled_by` text runs), runs get their character lengths
  (AccessKit panics without them), whitespace is collapsed, and elements
  with no role are plain containers rather than unknown.

Keyboard focus moves as a browser's does. Tab and Shift+Tab step through the
controls in the order they're drawn (gpui's `focus_next` and `focus_prev`
over its tab stops), and Enter or Space presses the focused one (gpui clicks
a focused element on either). A control becomes a stop through
`Reachable::reachable`, which is gpui's `focusable`, `tab_stop` and a
`focus_visible_style` ring in `border.focus-ring`, so the ring shows only
when the keyboard put focus there. gpui doesn't make an element focusable by
its role, so each control opts in: an app's nodes whose role takes focus
(buttons, links, tabs, options, menu items, tree rows, checkboxes,
switches, radios, combo boxes, text inputs) unless disabled, the rows the
renderer draws, and the shell's chrome. Tab in a text field moves on rather
than typing a tab. Settings keeps focus inside it while it's open; the app
list closes on Tab, as a select does (its rows go by the arrow keys). The
window's page holds a focus of its own, first in the order and not a stop:
keys reach the shell through it when no control has focus (gpui sends an
action only along the focused path), and focus goes back to it when the
control that had it goes. The app selector and the sidebar toggle come
first (`tab_index(-1)`): the toggle is drawn last, over the rail, and gpui
orders stops by index, then by drawing.

`MESHX_A11Y_DUMP=<file>` builds the tree with no screen reader connected and
writes gpui's JSON view of it there whenever it changes. Checked on Xephyr:
the JSON tree, and AT-SPI itself, read with `Atspi` on a private session
bus with its own accessibility bus, show the same roles, names and states.

AccessKit is 0.25 (gpui-ce's pin is 0.24): Blitz's tree is 0.25, so gpui's
is too, and its tree goes across as it is. `tools/vendor_gpui_ce.py` keeps
the bump (`OVERRIDES`) across a re-vendor. 0.25's AT-SPI adapter also stops
reporting a disabled control as enabled and sensitive, which 0.24's did.

Local changes in the vendored gpui-ce for this (each marked `MeshX:`):
`Interactivity::write_a11y_info` is public, and gpui_elements' text field
calls it, so `aria_label` and the other builders reach a field's node (it
dropped them); `A11ySubtreeBuilder::push_descendant` lets an element's
synthetic nodes be a tree, not only a flat list; and `aria_level`, one-based
as ARIA's is, is written zero-based, as AccessKit's level is (it went across
as it was, so every heading and tree row was a level too deep).

Checked on Xephyr with real key presses: the order, the ring, Enter
opening Settings, Tab kept inside it, Space choosing Light Mode, Escape
back to the page; and over AT-SPI, Back and Forward disabled, sign-in's
field named and focused by Tab, Axiom's Isolated HTML read as its heading,
paragraphs, list items and link.

Not yet: an app's `Html` content takes no keyboard focus (its links are
reached by a screen reader's own navigation, not by Tab), and its
document's text runs on from block to block with no break between them. A
yel dialog or sheet doesn't keep focus inside it, as Settings does. Checked
with an AT-SPI client, not with Orca speaking.

## gpui-ce, vendored

gpui-ce lives in `third_party/gpui-ce/crates`, keeping its own layout (its
crates refer to each other by relative path). The copy holds only the crates
the shell needs: `gpui-ce` and `gpui_ce_platform`, plus everything they
depend on by path, dev-dependencies included, because Cargo loads those
too. The crates use gpui-ce's workspace settings, which the root
`Cargo.toml` provides:
- `[workspace.package]` and `[workspace.lints]` were copied from gpui-ce;
- the block between `# BEGIN gpui-ce` and `# END gpui-ce` in
  `[workspace.dependencies]` is written by the script. Put MeshX's own
  dependencies above it.

**MeshX's changes to gpui-ce** are made in the vendored copy and committed
with it, each kept small so it can be carried forward. Each is marked
`MeshX:` in the source. So far, glass:
- `gpui/src/glass.rs` (new): `GlassFilter` and `ScaledGlass`;
- `gpui`: `Filter::Glass` and `ScaledFilter::Glass` (`style.rs`), sized by
  the element in `Window::paint_backdrop_filter`; `BackdropFilter::glass()`
  (`scene.rs`); `Styled::glass`;
- `gpui_render`: the glass fields of `BlurUniforms` and the shader
  (`shaders/filters.rs`), their layout entries (`shaders/interface.rs`),
  `BlurUniforms::with_glass` and `FilterCompositeParameters::glass`
  (`blur.rs`);
- `gpui_wgpu`, `gpui_apple` (Metal), `gpui_windows` (Direct3D 11): pass the
  glass to the composite, and blur as far out as the lens reads.
- `GlassTone` and `GlassFilter::{tone, inactive}` (`glass.rs`), and the Mac
  tones and inactive look in the shader (`glass_tone`, `glass_color`).

And for the Mac's titlebar: `PlatformWindow::window_controls_bounds` and
`Window::window_controls_bounds` (`gpui_macos`'s `window.rs`).

And for the window frame:
- `Window::keeps_alpha()`: whether what's transparent in the window shows
  what's behind it (`PlatformWindow::keeps_alpha`; `WgpuRenderer::keeps_alpha`
  from the surface's alpha modes; X11 and Wayland);
- `Window::set_rounded_shape()`: X11 SHAPE round corners that follow the
  window's size (`gpui_linux`'s x11 `window.rs`, and x11rb's `shape` feature
  in its `Cargo.toml`). Squaring a shaped window sets one window-sized
  rectangle rather than removing the shape: mutter misses the removal as the
  window maximizes and keeps clipping it to its old size.
- Resizing (x11 `client.rs` and `window.rs`): a ConfigureNotify is drawn
  as soon as its batch of events is handled, not at the next refresh tick;
  the surface takes the new size at that draw, once per batch (a swapchain
  costs 4-30 ms to configure on NVIDIA); and the `_NET_WM_SYNC` counter is
  answered after the frame is presented, not on receipt. The swapchain asks
  for no vsync (`AutoNoVsync`): wgpu waits for the device to go idle before
  rebuilding one, and behind Fifo's queued frames that was 10-35 ms a step;
  the refresh tick paces frames anyway. `MX_PRESENT_MODE=fifo|immediate|mailbox`
  to compare, and `MX_FRAME_LOG=1` prints what each resize and frame cost.

And for Html: `TextSystem::font_id_for_face` (`PlatformTextSystem`, with
the Parley text system's `ParleyTextSystem::font_id_for_face` interning
straight into its font store) gives a gpui `FontId` for the very font bytes
Blitz shaped with, so Blitz's glyph IDs paint as shaped.

And for layout, the C++ shell's persistent Yoga tree in gpui's terms. gpui
used to clear its Taffy tree after every frame. A 2000-node app view (a mail
thread of 18 bodies, nested 18 deep) was then laid out from nothing on every
hover and scroll: about 50 ms, with a text measured 300 times a frame.
- `TaffyLayoutEngine::finish_frame` (`gpui/src/taffy.rs`) keeps a frame's
  nodes. A node requested the same way in the next frame gets the same
  `LayoutId`, and Taffy's cache on it still holds. "The same way" means the
  same Taffy style, the same child nodes, and for a measured node an equal
  key, so nothing under a kept node changed.
- Paint-only styles (colours, hover backgrounds) and scroll offsets aren't
  in that request, so hover and scroll lay out next to nothing.
- `Window::request_keyed_measured_layout` takes the key. These are keyed:
  - text (`elements/text.rs`): its string, fonts, size, line height, and
    the text style minus paint;
  - inline paragraphs (`elements/div/inline.rs`): the same, plus their boxes;
  - the shell's Html bodies (by body).
- An unkeyed measured node is never kept, and nor is anything above it.
- A kept node isn't measured again, so text and paragraphs shape again in
  prepaint when nothing measured them at their final width.
- A change of rem size or scale factor keeps nothing.

Measured on Xephyr, the thread's layout went from about 52 ms a frame to
about 0.4 ms.

Text is shaped once per string, not once per width: the Parley text system
keeps each shaped paragraph (`paragraph_cache`, 512 of them) and only breaks
it into lines again at a new width. Re-breaking cost under half a
millisecond a frame while resizing the thread. What first opening the thread
still costs (about 140 ms in a debug build) is shaping its 224 new texts
(about 45 ms) and Taffy's first layout of it (about 100 ms, with about 22,000
measure calls).

Outside gpui-ce, one more patch: Stylo's derive macro emits `Ok(())?`, which
can't infer its error type once serde_fmt (log's `kv_unstable_serde`, which
gpui-ce's workspace turns on) adds a `From<_> for fmt::Error`. So
`third_party/stylo_derive` is stylo_derive 0.24 with three `Ok(())`s typed,
patched in by `[patch.crates-io]` at the end of the root `Cargo.toml`; see
its `README.meshx`.

**Moving to a newer gpui-ce:**

```sh
git diff <commit that last vendored> -- third_party/gpui-ce > /tmp/meshx-gpui-ce.patch   # our changes
python3 tools/vendor_gpui_ce.py --rev <commit>     # or --source <a gpui-ce checkout>
git apply --3way /tmp/meshx-gpui-ce.patch
cargo build -p meshx-shell
```

Then look at the shell. `third_party/gpui-ce/REVISION` records which commit
is vendored.

**Gotcha:** the shell turns on `wayland` and `x11` on both `gpui` and
`gpui_platform`. gpui only looks for a display when its own features are on.
Without them it picks its headless platform, and windows "open" without
appearing and without any error.

## Platforms

gpui-ce draws with wgpu on Linux, Metal on macOS (`gpui_platform`'s
`macos-wgpu` feature switches it to wgpu) and DirectX 11 on Windows. iOS and
Android aren't in gpui-ce. The plan for them is
[gpui-mobile](https://github.com/itsbalamurali/gpui-mobile) (wgpu on both).
So far only Linux (X11, NVIDIA, Vulkan) has been built and run. The Metal and
Direct3D renderers are type-checked from Linux, not run:

```sh
rustup target add aarch64-apple-darwin x86_64-pc-windows-msvc
cargo check -p gpui_ce_apple --target aarch64-apple-darwin
GPUI_RENDER_ALLOW_MISSING_DXBC=1 cargo check -p gpui_ce_windows --no-default-features --target x86_64-pc-windows-msvc
```

(Windows needs `--no-default-features` from Linux: the default
`windows-manifest` feature runs a resource compiler.)
