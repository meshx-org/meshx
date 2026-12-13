//! What a component imports and exports, with the labels it gives them.

use anyhow::{Context as _, bail};
use wit_component::DecodedWasm;
use wit_parser::{Resolve, TypeDefKind, WorldItem as WitItem, WorldKey};

/// An interface that a component imports or exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldItem {
    /// `namespace:package/interface@version`.
    pub interface: String,
    /// The label the component gives it, as in `import orders: meshx:records/store`.
    pub label: Option<String>,
}

/// A component's imports and exports. Interfaces that only define types are
/// left out: there is nothing to bind or call in them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComponentWorld {
    pub imports: Vec<WorldItem>,
    pub exports: Vec<WorldItem>,
}

/// Read a component's world.
pub fn component_world(bytes: &[u8]) -> anyhow::Result<ComponentWorld> {
    let decoded = wit_component::decode(bytes).context("failed to decode the component")?;
    let DecodedWasm::Component(resolve, world) = decoded else {
        bail!("this is a WIT package, not a component");
    };
    let world = &resolve.worlds[world];
    Ok(ComponentWorld {
        imports: world
            .imports
            .iter()
            .filter_map(|(key, item)| world_item(&resolve, key, item))
            .collect(),
        exports: world
            .exports
            .iter()
            .filter_map(|(key, item)| world_item(&resolve, key, item))
            .collect(),
    })
}

fn world_item(resolve: &Resolve, key: &WorldKey, item: &WitItem) -> Option<WorldItem> {
    let WitItem::Interface { id, .. } = item else {
        // Bare functions and types: nothing a resource binds.
        return None;
    };
    let interface = &resolve.interfaces[*id];
    let has_resources = interface
        .types
        .values()
        .any(|ty| matches!(resolve.types[*ty].kind, TypeDefKind::Resource));
    if interface.functions.is_empty() && !has_resources {
        return None;
    }
    match key {
        WorldKey::Interface(_) => Some(WorldItem {
            interface: resolve.id_of(*id)?,
            label: None,
        }),
        WorldKey::Name(label) => Some(WorldItem {
            // An inline interface has no name of its own; its label is all
            // there is.
            interface: resolve.id_of(*id).unwrap_or_else(|| label.clone()),
            label: Some(label.clone()),
        }),
    }
}

/// Whether `interface` (`ns:pkg/iface@version`) matches `pattern`.
///
/// A pattern is `*`, `ns:*`, `ns:pkg/*`, `*/iface` (that interface in any
/// package) or `ns:pkg/iface`, with an optional
/// `@version`. Without one, any version matches.
pub fn interface_matches(pattern: &str, interface: &str) -> bool {
    let (interface_name, interface_version) = split_version(interface);
    let (pattern_name, pattern_version) = split_version(pattern);
    if pattern_version.is_some() && pattern_version != interface_version {
        return false;
    }
    if pattern_name == "*" {
        return true;
    }
    if let Some(name) = pattern_name.strip_prefix("*/") {
        return interface_name
            .rsplit_once('/')
            .is_some_and(|(_, interface)| interface == name);
    }
    if let Some(prefix) = pattern_name.strip_suffix('*') {
        return interface_name.starts_with(prefix);
    }
    pattern_name == interface_name
}

fn split_version(interface: &str) -> (&str, Option<&str>) {
    match interface.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (interface, None),
    }
}

/// `ns:pkg/iface@version` as `(ns, pkg, iface, version)`.
pub fn split_interface(interface: &str) -> Option<(&str, &str, &str, Option<&str>)> {
    let (name, version) = split_version(interface);
    let (package, iface) = name.split_once('/')?;
    let (namespace, package) = package.split_once(':')?;
    Some((namespace, package, iface, version))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A component built from `wit`, whose world `component` it targets.
    pub(crate) fn component(wit: &str) -> Vec<u8> {
        let mut resolve = Resolve::default();
        let package = resolve.push_str("test.wit", wit).expect("valid WIT");
        let world = resolve
            .select_world(&[package], Some("component"))
            .expect("a world named component");
        let mut module =
            wit_component::dummy_module(&resolve, world, wit_parser::ManglingAndAbi::Standard32);
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            false,
        )
        .expect("metadata embeds");
        wit_component::ComponentEncoder::default()
            .module(&module)
            .and_then(|encoder| encoder.validate(true).encode())
            .expect("a component")
    }

    pub(crate) const WIT: &str = r#"
        package test:app;

        package example:store@0.1.0 {
            interface store { get: func(key: string) -> option<string>; }
            interface types { record point { x: u32 } }
        }

        package example:web@0.1.0 {
            interface handler { handle: func(path: string) -> string; }
        }

        world component {
            import orders: example:store/store@0.1.0;
            import example:store/store@0.1.0;
            import example:store/types@0.1.0;
            export example:web/handler@0.1.0;
            export admin: example:web/handler@0.1.0;
        }
    "#;

    #[test]
    fn reads_labels_and_drops_type_only_interfaces() -> anyhow::Result<()> {
        let world = component_world(&component(WIT))?;
        assert_eq!(
            world.imports,
            [
                WorldItem {
                    interface: "example:store/store@0.1.0".into(),
                    label: Some("orders".into()),
                },
                WorldItem {
                    interface: "example:store/store@0.1.0".into(),
                    label: None,
                },
            ]
        );
        assert_eq!(
            world.exports,
            [
                WorldItem {
                    interface: "example:web/handler@0.1.0".into(),
                    label: None,
                },
                WorldItem {
                    interface: "example:web/handler@0.1.0".into(),
                    label: Some("admin".into()),
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn patterns() {
        for (pattern, interface, matches) in [
            ("*", "wasi:http/types@0.2.0", true),
            ("wasi:*", "wasi:http/types@0.2.0", true),
            ("wasi:http/*", "wasi:http/types@0.2.0", true),
            ("wasi:http/*", "wasi:httpx/types@0.2.0", false),
            ("wasi:http/types", "wasi:http/types@0.2.0", true),
            ("wasi:http/types@0.2.0", "wasi:http/types@0.2.0", true),
            ("wasi:http/types@0.3.0", "wasi:http/types@0.2.0", false),
            ("wasi:http/handler", "wasi:http/types@0.2.0", false),
            ("*/app-component", "yel:app/app-component@0.1.0", true),
            ("*/app-component", "yel:app/other@0.1.0", false),
        ] {
            assert_eq!(
                interface_matches(pattern, interface),
                matches,
                "{pattern} {interface}"
            );
        }
    }
}
