//! The shell's data handles shared with an app (the C++ shell's
//! `app/services/handle_grants.cc`): rows its List or Tree binds to by name
//! (`handle: "items"`) and draws. The app never reads them.
//!
//! Least privilege: an app gets only what it's meant to see. For now that's
//! shell-next's two demo handles (`handles.ts`), and only for Axiom, whose
//! Items (handle) and Tree (handle) sections show them. An app's own handles
//! (`meshx:data/handle`) stay its own.

use runtime::dom::Row;

/// The handles granted to the app whose short id is `app` (`axiom-next`;
/// `axiom`, its build's name, opened from a file).
pub fn granted_to(app: &str) -> Vec<(String, Vec<Row>)> {
    match app {
        "axiom" | "axiom-next" => vec![("items".into(), demo_items()), ("files".into(), demo_files())],
        _ => Vec::new(),
    }
}

fn row(fields: &[(&str, &str)]) -> Row {
    fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// shell-next's `demoItems`: a flat list.
fn demo_items() -> Vec<Row> {
    let item = |id: &str, title: &str, subtitle: &str| {
        let to = format!("meshx://axiom-next/items-handle/{id}");
        row(&[("id", id), ("title", title), ("subtitle", subtitle), ("icon", "cube"), ("to", &to)])
    };
    vec![
        item("delta", "Delta", "From a host handle."),
        item("epsilon", "Epsilon", "Data the guest never reads."),
        item("zeta", "Zeta", "Rendered host-side."),
    ]
}

/// shell-next's `demoFiles`: flat records that each name their parent,
/// which a Tree nests.
fn demo_files() -> Vec<Row> {
    let file = |id: &str, parent: &str, title: &str, icon: &str, color: Option<&str>| {
        let to = format!("meshx://axiom-next/tree/{id}");
        let mut out = row(&[("id", id), ("parent", parent)]);
        if let Some(color) = color {
            out.extend(row(&[("color", color)]));
        }
        out.extend(row(&[("title", title), ("icon", icon), ("to", &to)]));
        out
    };
    vec![
        file("docs", "", "Docs", "folder", None),
        file("readme", "docs", "README.md", "file-text", None),
        file("guide", "docs", "Guide.md", "file-text", None),
        file("src", "", "Source", "folder", Some("teal")),
        file("main", "src", "main.ts", "file-code", None),
        file("lib", "src", "lib", "folder", Some("violet")),
        file("util", "lib", "util.ts", "file-code", None),
    ]
}
