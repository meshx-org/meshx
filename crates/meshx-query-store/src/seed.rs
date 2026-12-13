//! JSON fixtures: a mock backend that is a real one.
//!
//! A fixture file names a holder, a source, and tables with typed columns and
//! rows. Loading it is two ordinary store operations — `register` the claim
//! and `mutate` the rows — against whatever engine the source is bound
//! to. Nothing here is a fourth engine: the point of a fixture is that an app
//! developed against it reads and writes through exactly the store it will
//! ship on, with SQLite as the zero-infrastructure default.
//!
//! ```jsonc
//! {
//!   "holder": "urn:meshx:workspace:tasks",  // optional; the loader's caller may supply one
//!   "source": "content",                    // optional; the binding name, default `content`
//!   "tables": [
//!     {
//!       "name": "task",
//!       "access": "read-write",             // optional; default `read-write`
//!       "columns": [
//!         { "name": "title",   "kind": "text", "index": true },
//!         { "name": "list_id", "kind": "text", "index": true, "references": "task_list" },
//!         { "name": "done",    "kind": "boolean", "required": true, "default": false },
//!         { "name": "due",     "kind": "date" },
//!         { "name": "meta",    "kind": "json" }
//!       ],
//!       "rows": [
//!         { "id": "t1", "title": "Ship it", "list_id": "l1", "done": false, "due": "2026-09-10",
//!           "meta": { "labels": ["urgent"] } }
//!       ]
//!     }
//!   ]
//! }
//! ```
//!
//! Row values are plain JSON, typed by the column's `kind`: strings for
//! `text`/`uuid`/`date`/`timestamp`/`decimal`, numbers for `integer`/`float`
//! (a string is accepted for either), booleans, `null`, any JSON value for a
//! `json` column (serialized as one document), and a hex string for `bytes`.
//! `id` is optional: a row with one is **patched** if it exists and inserted
//! with that id otherwise, so a fixture can be loaded again after it changed;
//! a row without one is inserted with a fresh id every time.
//!
//! Tables are loaded parents first (by `references`), so a source that
//! enforces foreign keys accepts them in any file order.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context as _, bail};
use serde::Deserialize;

use super::QueryStore;
use super::bindings::meshx::query::schema::{Access, Claim, Column, Kind, Table, Value};
use super::bindings::meshx::query::store::{Insert, Mutation, Patch, StoreError};

/// The default binding name a fixture loads into.
pub const DEFAULT_SOURCE: &str = "content";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    #[serde(default)]
    pub holder: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    pub tables: Vec<FixtureTable>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureTable {
    pub name: String,
    #[serde(default = "default_access")]
    pub access: String,
    pub columns: Vec<FixtureColumn>,
    #[serde(default)]
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

fn default_access() -> String {
    "read-write".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureColumn {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub index: bool,
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub references: Option<String>,
}

/// What a load did, for the runner's output and for tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeedReport {
    pub tables: usize,
    pub inserted: usize,
    pub patched: usize,
}

impl Fixture {
    pub fn from_json(text: &str) -> anyhow::Result<Self> {
        let fixture: Fixture = serde_json::from_str(text).context("parse fixture")?;
        fixture.check()?;
        Ok(fixture)
    }

    pub fn from_file(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read fixture {}", path.display()))?;
        Self::from_json(&text).with_context(|| format!("fixture {}", path.display()))
    }

    pub fn source(&self) -> &str {
        self.source.as_deref().unwrap_or(DEFAULT_SOURCE)
    }

    fn check(&self) -> anyhow::Result<()> {
        for t in &self.tables {
            if !matches!(t.access.as_str(), "read" | "read-write") {
                bail!("table '{}': access must be `read` or `read-write`", t.name);
            }
            for c in &t.columns {
                kind_of(&c.kind)
                    .with_context(|| format!("table '{}', column '{}'", t.name, c.name))?;
                if c.required && c.default.is_none() {
                    bail!(
                        "table '{}', column '{}': `required` needs a `default`",
                        t.name,
                        c.name
                    );
                }
            }
            for (i, row) in t.rows.iter().enumerate() {
                for key in row.keys() {
                    if key != "id" && !t.columns.iter().any(|c| &c.name == key) {
                        bail!(
                            "table '{}', row {i}: '{key}' is not one of its columns",
                            t.name
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// The claim this fixture registers: every table, every column, as asked.
    pub fn tables(&self) -> anyhow::Result<Vec<Table>> {
        self.tables.iter().map(table_of).collect()
    }

    /// One claim for several fixtures on one source — what a proxy that
    /// serves every app's data holds (a handle for claims the caller did not
    /// make, granted by the operator).
    pub fn merged_claim(holder: &str, fixtures: &[&Fixture]) -> anyhow::Result<Claim> {
        let mut by_name: BTreeMap<String, Table> = BTreeMap::new();
        for f in fixtures {
            for t in f.tables()? {
                match by_name.get_mut(&t.name) {
                    None => {
                        by_name.insert(t.name.clone(), t);
                    }
                    Some(existing) => {
                        // Two fixtures on one table: the union of their
                        // columns; the join decides whether it holds.
                        if matches!(t.access, Access::ReadWrite) {
                            existing.access = Access::ReadWrite;
                        }
                        for c in t.columns {
                            if !existing.columns.iter().any(|e| e.name == c.name) {
                                existing.columns.push(c);
                            }
                        }
                    }
                }
            }
        }
        Ok(Claim {
            holder: holder.to_string(),
            version: None,
            tables: by_name.into_values().collect(),
        })
    }
}

fn kind_of(name: &str) -> anyhow::Result<Kind> {
    Ok(match name {
        "text" => Kind::Text,
        "integer" => Kind::Integer,
        "bigint" => Kind::Bigint,
        "decimal" => Kind::Decimal,
        "float" => Kind::Float,
        "boolean" => Kind::Boolean,
        "timestamp" => Kind::Timestamp,
        "date" => Kind::Date,
        "uuid" => Kind::Uuid,
        "json" => Kind::Json,
        "bytes" => Kind::Bytes,
        other => bail!("unknown kind '{other}'"),
    })
}

fn table_of(t: &FixtureTable) -> anyhow::Result<Table> {
    let columns = t
        .columns
        .iter()
        .map(|c| {
            let kind = kind_of(&c.kind)?;
            let default = match &c.default {
                None => None,
                Some(v) => Some(value_of(v, kind).with_context(|| {
                    format!("table '{}', column '{}': default", t.name, c.name)
                })?),
            };
            Ok(Column {
                name: c.name.clone(),
                kind,
                references: c.references.clone(),
                required: c.required,
                default,
                // `unique` implies the index it needs.
                index: c.index || c.unique,
                unique: c.unique,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(Table {
        name: t.name.clone(),
        access: if t.access == "read" {
            Access::Read
        } else {
            Access::ReadWrite
        },
        columns,
    })
}

/// A JSON value as the `value` variant of the column's kind.
pub fn value_of(v: &serde_json::Value, kind: Kind) -> anyhow::Result<Value> {
    use serde_json::Value as J;
    if v.is_null() {
        return Ok(Value::Null);
    }
    Ok(match kind {
        Kind::Text => Value::Text(string_of(v)?),
        Kind::Uuid => Value::Uuid(string_of(v)?.to_ascii_lowercase()),
        Kind::Date => Value::Date(string_of(v)?),
        Kind::Timestamp => Value::Timestamp(string_of(v)?),
        Kind::Decimal => Value::Decimal(match v {
            J::Number(n) => n.to_string(),
            other => string_of(other)?,
        }),
        Kind::Integer | Kind::Bigint => Value::Integer(match v {
            J::Number(n) => n.as_i64().context("not a whole number")?,
            J::String(s) => s.parse().context("not a whole number")?,
            other => bail!("{other} is not an integer"),
        }),
        Kind::Float => Value::Float(match v {
            J::Number(n) => n.as_f64().context("not a number")?,
            J::String(s) => s.parse().context("not a number")?,
            other => bail!("{other} is not a number"),
        }),
        Kind::Boolean => Value::Boolean(match v {
            J::Bool(b) => *b,
            other => bail!("{other} is not a boolean"),
        }),
        // Any JSON value, kept as one document.
        Kind::Json => Value::Json(serde_json::to_string(v)?),
        Kind::Bytes => {
            let hex = string_of(v)?;
            if !hex.len().is_multiple_of(2) {
                bail!("bytes are a hex string");
            }
            Value::Bytes(
                (0..hex.len())
                    .step_by(2)
                    .map(|i| {
                        u8::from_str_radix(&hex[i..i + 2], 16).context("bytes are a hex string")
                    })
                    .collect::<anyhow::Result<Vec<u8>>>()?,
            )
        }
    })
}

fn string_of(v: &serde_json::Value) -> anyhow::Result<String> {
    match v {
        serde_json::Value::String(s) => Ok(s.clone()),
        other => bail!("{other} is not a string"),
    }
}

/// Tables ordered so that every referenced table comes before the tables that
/// reference it; a cycle falls back to file order for what remains.
fn load_order(tables: &[FixtureTable]) -> Vec<usize> {
    let index: HashMap<&str, usize> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();
    let mut done: HashSet<usize> = HashSet::new();
    let mut order = Vec::with_capacity(tables.len());
    let mut progress = true;
    while order.len() < tables.len() && progress {
        progress = false;
        for (i, t) in tables.iter().enumerate() {
            if done.contains(&i) {
                continue;
            }
            let ready = t.columns.iter().all(|c| match &c.references {
                Some(r) if r != &t.name => index.get(r.as_str()).is_none_or(|j| done.contains(j)),
                _ => true,
            });
            if ready {
                done.insert(i);
                order.push(i);
                progress = true;
            }
        }
    }
    for i in 0..tables.len() {
        if !done.contains(&i) {
            order.push(i);
        }
    }
    order
}

impl QueryStore {
    /// Register a fixture's claim under `holder_id` and load its rows.
    ///
    /// `holder_id` is the bound holder — a component id, or a dynamic holder
    /// bound with `bind_holder` — and the claim is registered with the
    /// fixture's own `holder` name (or `holder_id` when it has none). Loading
    /// again is safe: rows with an `id` are patched.
    pub async fn seed(&self, holder_id: &str, fixture: &Fixture) -> anyhow::Result<SeedReport> {
        let source = fixture.source();
        let claim = Claim {
            holder: fixture
                .holder
                .clone()
                .unwrap_or_else(|| holder_id.to_string()),
            version: None,
            tables: fixture.tables()?,
        };
        self.declare(holder_id, source, claim).await?;
        self.seed_rows(holder_id, source, fixture).await
    }

    /// Load a fixture's rows through a claim already registered under
    /// `holder_id` — the merged claim of several fixtures, typically.
    pub async fn seed_rows(
        &self,
        holder_id: &str,
        source: &str,
        fixture: &Fixture,
    ) -> anyhow::Result<SeedReport> {
        let mut report = SeedReport::default();
        for i in load_order(&fixture.tables) {
            let t = &fixture.tables[i];
            report.tables += 1;
            let kinds: HashMap<&str, Kind> = t
                .columns
                .iter()
                .map(|c| Ok((c.name.as_str(), kind_of(&c.kind)?)))
                .collect::<anyhow::Result<_>>()?;
            for (n, row) in t.rows.iter().enumerate() {
                let mut values = Vec::with_capacity(row.len());
                let mut id: Option<String> = None;
                for (k, v) in row {
                    if k == "id" {
                        id = Some(
                            string_of(v)
                                .with_context(|| format!("table '{}', row {n}: id", t.name))?,
                        );
                        continue;
                    }
                    let kind = kinds[k.as_str()];
                    let value = value_of(v, kind)
                        .with_context(|| format!("table '{}', row {n}, column '{k}'", t.name))?;
                    values.push((k.clone(), value));
                }
                match id {
                    None => {
                        self.mutate(
                            holder_id,
                            source,
                            vec![Mutation::Insert(Insert {
                                table: t.name.clone(),
                                values,
                            })],
                        )
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("table '{}', row {n}: insert: {e:?}", t.name)
                        })?;
                        report.inserted += 1;
                    }
                    Some(id) => {
                        let patch = Mutation::Patch(Patch {
                            table: t.name.clone(),
                            id: id.clone(),
                            values: values.clone(),
                        });
                        match self.mutate(holder_id, source, vec![patch]).await {
                            Ok(_) => report.patched += 1,
                            Err(StoreError::NotFound(_)) => {
                                let mut with_id = vec![("id".to_string(), Value::Text(id))];
                                with_id.extend(values);
                                self.mutate(
                                    holder_id,
                                    source,
                                    vec![Mutation::Insert(Insert {
                                        table: t.name.clone(),
                                        values: with_id,
                                    })],
                                )
                                .await
                                .map_err(|e| {
                                    anyhow::anyhow!("table '{}', row {n}: insert: {e:?}", t.name)
                                })?;
                                report.inserted += 1;
                            }
                            Err(e) => bail!("table '{}', row {n}: patch: {e:?}", t.name),
                        }
                    }
                }
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "holder": "urn:meshx:workspace:tasks",
      "tables": [
        { "name": "task",
          "columns": [
            { "name": "title", "kind": "text", "index": true },
            { "name": "list_id", "kind": "text", "index": true, "references": "task_list" },
            { "name": "done", "kind": "boolean", "required": true, "default": false },
            { "name": "meta", "kind": "json" },
            { "name": "blob", "kind": "bytes" }
          ],
          "rows": [ { "id": "t1", "title": "Ship", "list_id": "l1", "done": false,
                      "meta": { "labels": ["a"] }, "blob": "00ff" } ] },
        { "name": "task_list",
          "columns": [ { "name": "name", "kind": "text" } ],
          "rows": [ { "id": "l1", "name": "Inbox" } ] }
      ]
    }"#;

    #[test]
    fn a_fixture_parses_into_a_claim() {
        let f = Fixture::from_json(FIXTURE).unwrap();
        assert_eq!(f.source(), "content");
        let tables = f.tables().unwrap();
        assert_eq!(tables.len(), 2);
        let task = &tables[0];
        assert!(matches!(task.access, Access::ReadWrite));
        assert_eq!(task.columns[1].references.as_deref(), Some("task_list"));
        assert!(matches!(
            task.columns[2].default,
            Some(Value::Boolean(false))
        ));
        assert!(task.columns[2].required);
    }

    #[test]
    fn parents_load_first() {
        let f = Fixture::from_json(FIXTURE).unwrap();
        assert_eq!(load_order(&f.tables), vec![1, 0], "task_list before task");
    }

    #[test]
    fn values_take_the_columns_kind() {
        use serde_json::json;
        assert!(
            matches!(value_of(&json!(12.5), Kind::Decimal).unwrap(), Value::Decimal(s) if s == "12.5")
        );
        assert!(matches!(
            value_of(&json!("7"), Kind::Integer).unwrap(),
            Value::Integer(7)
        ));
        assert!(
            matches!(value_of(&json!({"a": [1]}), Kind::Json).unwrap(), Value::Json(s) if s == r#"{"a":[1]}"#)
        );
        assert!(
            matches!(value_of(&json!("00ff"), Kind::Bytes).unwrap(), Value::Bytes(b) if b == vec![0, 255])
        );
        assert!(matches!(
            value_of(&json!(null), Kind::Text).unwrap(),
            Value::Null
        ));
        assert!(value_of(&json!("yes"), Kind::Boolean).is_err());
        assert!(value_of(&json!(1.5), Kind::Integer).is_err());
    }

    #[test]
    fn a_fixture_is_checked_on_parse() {
        for bad in [
            r#"{"tables":[{"name":"t","columns":[{"name":"c","kind":"geo"}]}]}"#,
            r#"{"tables":[{"name":"t","columns":[{"name":"c","kind":"text","required":true}]}]}"#,
            r#"{"tables":[{"name":"t","columns":[{"name":"c","kind":"text"}],"rows":[{"other":1}]}]}"#,
            r#"{"tables":[{"name":"t","access":"admin","columns":[]}]}"#,
            r#"{"tables":[{"name":"t","columns":[],"extra":1}]}"#,
        ] {
            assert!(Fixture::from_json(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fixtures_merge_into_one_claim() {
        let a = Fixture::from_json(FIXTURE).unwrap();
        let b = Fixture::from_json(
            r#"{"tables":[{"name":"task","access":"read","columns":[{"name":"owner","kind":"text"}]}]}"#,
        )
        .unwrap();
        let claim = Fixture::merged_claim("urn:meshx:workspace", &[&a, &b]).unwrap();
        assert_eq!(claim.version, None);
        let task = claim.tables.iter().find(|t| t.name == "task").unwrap();
        assert!(matches!(task.access, Access::ReadWrite), "read-write wins");
        assert_eq!(task.columns.len(), 6, "the union of both fixtures' columns");
    }
}
