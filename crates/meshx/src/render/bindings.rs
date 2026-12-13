//! Which resource each of a workload's imports and exports is bound to.
//!
//! - **By label, nothing written.** An import or export whose label is a
//!   resource's name is bound to that resource.
//! - `!ref <resource>`: binds the resource to the items its driver serves
//!   that carry no label (or carry the resource's name).
//! - `{ ref: <resource>, name: <label> }`: binds the resource to the items
//!   with that label.
//!
//! An import that nothing binds fails the render, unless the workload's own
//! driver serves it (its `provides`) or a plain `hostInterfaces` entry names
//! its package. Exports may stay unbound: nothing calls them.

use std::collections::BTreeMap;

use anyhow::{Context as _, bail};
use serde_json::{Map, Value};

use super::world::{ComponentWorld, WorldItem, interface_matches, split_interface};
use crate::manifest::{HostInterface, Workload};

/// What a resource's driver serves, from its `capabilities`.
#[derive(Clone, Debug, Default)]
pub struct Serves {
    /// Interface patterns the driver gives importers.
    pub provides: Vec<String>,
    /// Interface patterns of exports the driver feeds.
    pub accepts_exports: Vec<String>,
}

/// Whether the workload imports or exports what a binding serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direction {
    Imported,
    Exported,
}

/// A resource bound to one label of a workload, in one direction.
#[derive(Clone, Debug, PartialEq)]
pub struct Bound {
    /// The resource's name in the workload's manifest.
    pub resource: String,
    /// The label the binding serves: the items' label, or the resource's name
    /// for unlabeled items.
    pub label: String,
    pub direction: Direction,
    /// The binding's `config`, `{}` if it gives none.
    pub config: Map<String, Value>,
    /// The interfaces bound, as the component names them.
    pub interfaces: Vec<String>,
}

/// The workload's bindings, and findings that don't stop the render.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolution {
    pub bound: Vec<Bound>,
    pub warnings: Vec<String>,
}

/// Resolve a workload's bindings.
///
/// `worlds` are its components' (and service's) worlds; `serves` what each of
/// the manifest's resources' drivers serves; `workload_provides` the
/// interface patterns the workload's own driver serves.
pub fn resolve(
    workload_name: &str,
    workload: &Workload,
    worlds: &[ComponentWorld],
    serves: &BTreeMap<String, Serves>,
    workload_provides: &[String],
) -> anyhow::Result<Resolution> {
    resolve_inner(workload, worlds, serves, workload_provides)
        .with_context(|| format!("in workload `{workload_name}`"))
}

fn resolve_inner(
    workload: &Workload,
    worlds: &[ComponentWorld],
    serves: &BTreeMap<String, Serves>,
    workload_provides: &[String],
) -> anyhow::Result<Resolution> {
    let items: Vec<(Direction, &WorldItem)> = worlds
        .iter()
        .flat_map(|world| {
            world
                .imports
                .iter()
                .map(|item| (Direction::Imported, item))
                .chain(world.exports.iter().map(|item| (Direction::Exported, item)))
        })
        .collect();
    // Which binding took each item, by index into `items`.
    let mut taken: Vec<Option<usize>> = vec![None; items.len()];
    // (resource, label, direction) -> index into `bound`
    let mut bound: Vec<Bound> = Vec::new();
    let mut index: BTreeMap<(String, String, Direction), usize> = BTreeMap::new();
    let mut warnings = Vec::new();

    let mut take = |i: usize,
                    resource: &str,
                    label: &str,
                    config: &Map<String, Value>,
                    taken: &mut Vec<Option<usize>>|
     -> anyhow::Result<()> {
        let (direction, item) = items[i];
        let key = (resource.to_string(), label.to_string(), direction);
        let at = *index.entry(key).or_insert_with(|| {
            bound.push(Bound {
                resource: resource.to_string(),
                label: label.to_string(),
                direction,
                config: config.clone(),
                interfaces: Vec::new(),
            });
            bound.len() - 1
        });
        if let Some(other) = taken[i]
            && other != at
        {
            bail!(
                "`{}` is bound to both `{}` and `{resource}`",
                describe(item),
                bound[other].resource
            );
        }
        taken[i] = Some(at);
        if !bound[at].interfaces.contains(&item.interface) {
            bound[at].interfaces.push(item.interface.clone());
        }
        Ok(())
    };

    // Written bindings first: they say more than a label does.
    for entry in &workload.host_interfaces {
        let HostInterface::Binding(binding) = entry else {
            continue;
        };
        let config = binding.config.clone().unwrap_or_default();
        let serve = serves.get(&binding.resource).cloned().unwrap_or_default();
        // Unlabeled items the resource's driver serves.
        let served: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, (direction, item))| {
                let patterns = match direction {
                    Direction::Imported => &serve.provides,
                    Direction::Exported => &serve.accepts_exports,
                };
                let unlabeled_or_named = item
                    .label
                    .as_deref()
                    .is_none_or(|label| label == binding.resource);
                unlabeled_or_named
                    && patterns
                        .iter()
                        .any(|p| interface_matches(p, &item.interface))
            })
            .map(|(i, _)| i)
            .collect();
        let matched: Vec<usize> = match &binding.name {
            Some(label) => {
                let labeled: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, item))| item.label.as_deref() == Some(label))
                    .map(|(i, _)| i)
                    .collect();
                // With no item labeled so, `name` is the name an unlabeled
                // import opens, as in `get-container("mail")`.
                if labeled.is_empty() { served } else { labeled }
            }
            None => served,
        };
        if matched.is_empty() {
            match &binding.name {
                Some(label) => bail!(
                    "`ref: {}` names `{label}`, but no component imports or exports anything \
                     labeled `{label}`, or anything unlabeled that its driver serves",
                    binding.resource
                ),
                // A UI's capabilities are its shell's to decide, so a `!ref`
                // that matches nothing yet is only reported.
                None => warnings.push(format!(
                    "`!ref {}` matches no import or export that its driver serves",
                    binding.resource
                )),
            }
        }
        for i in matched {
            take(i, &binding.resource, binding.label(), &config, &mut taken)?;
        }
    }

    // Then labels that name a resource.
    let empty = Map::new();
    for i in 0..items.len() {
        if taken[i].is_some() {
            continue;
        }
        if let Some(label) = &items[i].1.label
            && serves.contains_key(label)
        {
            take(i, label, label, &empty, &mut taken)?;
        }
    }

    // Every import left must be served by the workload's driver or a plain
    // host interface entry.
    let plain: Vec<&crate::manifest::WitInterface> = workload
        .host_interfaces
        .iter()
        .filter_map(|entry| match entry {
            HostInterface::Wit(wit) => Some(wit),
            HostInterface::Binding(_) => None,
        })
        .collect();
    let unbound: Vec<String> = items
        .iter()
        .zip(&taken)
        .filter(|((direction, item), taken)| {
            *direction == Direction::Imported
                && taken.is_none()
                && !workload_provides
                    .iter()
                    .any(|p| interface_matches(p, &item.interface))
                && !plain.iter().any(|wit| names(wit, &item.interface))
        })
        .map(|((_, item), _)| describe(item))
        .collect();
    if !unbound.is_empty() {
        bail!(
            "nothing binds {}: declare a resource named after the label, or bind one with \
             `ref:`",
            unbound.join(", ")
        );
    }

    Ok(Resolution { bound, warnings })
}

/// Whether a plain `hostInterfaces` entry covers `interface`.
fn names(wit: &crate::manifest::WitInterface, interface: &str) -> bool {
    let Some((namespace, package, iface, _)) = split_interface(interface) else {
        return false;
    };
    wit.namespace == namespace
        && wit.package == package
        && (wit.interfaces.is_empty() || wit.interfaces.iter().any(|i| i == iface))
}

fn describe(item: &WorldItem) -> String {
    match &item.label {
        Some(label) => format!("`{label}: {}`", item.interface),
        None => format!("`{}`", item.interface),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest;

    fn item(interface: &str, label: Option<&str>) -> WorldItem {
        WorldItem {
            interface: interface.into(),
            label: label.map(Into::into),
        }
    }

    fn workload(yaml: &str) -> Workload {
        let text = format!(
            "apiVersion: meshx.co/v2\nmetadata: {{ name: app }}\nworkloads:\n  web:\n{yaml}\nresources:\n  orders: {{ type: records }}\n  api: {{ type: http-server }}\n  sessions: {{ type: keyvalue }}\n"
        );
        manifest::parse(&text)
            .expect("valid manifest")
            .workloads
            .remove("web")
            .unwrap()
    }

    fn serves() -> BTreeMap<String, Serves> {
        BTreeMap::from([
            (
                "orders".to_string(),
                Serves {
                    provides: vec!["example:store/*".into()],
                    accepts_exports: vec![],
                },
            ),
            (
                "api".to_string(),
                Serves {
                    provides: vec![],
                    accepts_exports: vec!["wasi:http/incoming-handler".into()],
                },
            ),
            (
                "sessions".to_string(),
                Serves {
                    provides: vec!["wasi:keyvalue/*".into()],
                    accepts_exports: vec![],
                },
            ),
        ])
    }

    fn world() -> ComponentWorld {
        ComponentWorld {
            imports: vec![
                item("example:store/store@0.1.0", Some("orders")),
                item("wasi:keyvalue/store@0.2.0-draft", None),
                item("wasi:logging/logging@0.1.0-draft", None),
            ],
            exports: vec![item("wasi:http/incoming-handler@0.2.0", None)],
        }
    }

    const COMPONENT: &str = "    components: [ { name: web, image: file://web.wasm } ]\n";

    #[test]
    fn binds_by_label_and_by_ref() -> anyhow::Result<()> {
        let w = workload(&format!(
            "{COMPONENT}    hostInterfaces: [ !ref sessions, {{ ref: api, config: {{ paths: [/] }} }} ]"
        ));
        let resolution = resolve("web", &w, &[world()], &serves(), &["wasi:logging/*".into()])?;
        let summary: Vec<_> = resolution
            .bound
            .iter()
            .map(|b| (b.resource.as_str(), b.label.as_str(), b.direction))
            .collect();
        assert_eq!(
            summary,
            [
                ("sessions", "sessions", Direction::Imported),
                ("api", "api", Direction::Exported),
                ("orders", "orders", Direction::Imported),
            ]
        );
        assert_eq!(
            resolution.bound[1].config["paths"],
            serde_json::json!(["/"])
        );
        assert!(resolution.warnings.is_empty());
        Ok(())
    }

    #[test]
    fn an_import_nothing_binds_fails() {
        let w = workload(COMPONENT);
        let error = resolve("web", &w, &[world()], &serves(), &[]).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("in workload `web`"), "{message}");
        assert!(
            message.contains("nothing binds `wasi:keyvalue/store@0.2.0-draft`, `wasi:logging/logging@0.1.0-draft`"),
            "{message}"
        );
    }

    #[test]
    fn a_plain_host_interface_covers_its_package() -> anyhow::Result<()> {
        let w = workload(&format!(
            "{COMPONENT}    hostInterfaces: [ !ref sessions, {{ namespace: wasi, package: logging, interfaces: [logging] }} ]"
        ));
        resolve("web", &w, &[world()], &serves(), &[])?;
        Ok(())
    }

    #[test]
    fn a_named_binding_must_match_a_label() {
        let w = workload(&format!(
            "{COMPONENT}    hostInterfaces: [ {{ ref: orders, name: archive }} ]"
        ));
        let error = resolve(
            "web",
            &w,
            &[ComponentWorld::default()],
            &serves(),
            &["*".into()],
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("anything labeled `archive`"),
            "{error:#}"
        );
    }

    #[test]
    fn a_name_no_label_carries_is_what_an_unlabeled_import_opens() -> anyhow::Result<()> {
        let w = workload(&format!(
            "{COMPONENT}    hostInterfaces: [ {{ ref: sessions, name: carts }} ]"
        ));
        let resolution = resolve("web", &w, &[world()], &serves(), &["wasi:logging/*".into()])?;
        let sessions = resolution
            .bound
            .iter()
            .find(|b| b.resource == "sessions")
            .expect("sessions is bound");
        assert_eq!(sessions.label, "carts");
        assert_eq!(sessions.interfaces, ["wasi:keyvalue/store@0.2.0-draft"]);
        Ok(())
    }

    #[test]
    fn a_ref_that_matches_nothing_is_a_warning() -> anyhow::Result<()> {
        let w = workload(&format!("{COMPONENT}    hostInterfaces: [ !ref api ]"));
        let empty = ComponentWorld::default();
        let resolution = resolve("web", &w, &[empty], &serves(), &[])?;
        assert_eq!(resolution.warnings.len(), 1);
        assert!(resolution.bound.is_empty());
        Ok(())
    }

    #[test]
    fn one_item_bound_twice_fails() {
        let w = workload(&format!(
            "{COMPONENT}    hostInterfaces: [ {{ ref: orders, name: orders }}, {{ ref: sessions, name: orders }} ]"
        ));
        let error = resolve("web", &w, &[world()], &serves(), &["*".into()]).unwrap_err();
        assert!(
            format!("{error:#}").contains("bound to both `orders` and `sessions`"),
            "{error:#}"
        );
    }
}
