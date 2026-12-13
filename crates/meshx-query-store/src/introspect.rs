//! The live-schema model the reconciler works against (the live
//! database is the source of truth; every pass starts by reading it).
//!
//! This module is **backend-neutral**: it owns the shape (`Schema`, `Table`,
//! `Column`, `Index`, `ForeignKey`) and the pure classification that both
//! profiles share. Reading a real database is `Connection::introspect`, whose
//! two implementations query `pg_catalog` and `information_schema` respectively
//! and build these same types.
//!
//! The model, the default-kind classification, the comments-as-metadata
//! convention and the relationship inference come from `meshx-org/fiber`
//! `crates/schema-provider` (commit 4a5f326, Apache-2.0), extended with the two
//! things fiber did not read — **indexes** (needed to know whether a claimed
//! `index`/`unique` is already satisfied) and **foreign keys** (composite-safe).

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How a column default was produced, from fiber's `fetch_tables` heuristics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultKind {
    /// `nextval(...)` — a sequence / serial column.
    Nextval,
    /// `gen_random_uuid()` or `uuid_generate_v4()`.
    Uuid,
    /// `now()` / `CURRENT_TIMESTAMP`.
    Now,
    /// Anything else, as Postgres prints it (e.g. `'pending'::text`, `0`).
    Literal(String),
}

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    /// `pg_type.typname`: `int4`, `int8`, `text`, `numeric`, `timestamptz`, …
    pub udt: String,
    /// `format_type(...)`: `integer`, `numeric(12,2)`, `character varying(80)`, …
    pub sql_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub default_kind: Option<DefaultKind>,
    /// `key=value;` pairs parsed from the column comment (fiber convention).
    pub metadata: HashMap<String, String>,
}

/// What kind of relation this is, which is what decides its materialization.
/// Discovered from the catalog, not declared: a view is a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableKind {
    /// An ordinary table. Its bytes are in the source.
    #[default]
    Base,
    /// A view. The engine resolves it, so it is engine-virtual.
    View,
    /// A foreign table (FDW). Also engine-virtual: one SQL statement still.
    Foreign,
}

impl TableKind {
    /// A materialized view is `Base`: it is derived, but it has its own bytes.
    pub fn is_virtual(self) -> bool {
        matches!(self, Self::View | Self::Foreign)
    }
}

#[derive(Debug, Clone)]
pub struct Index {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// `false` for an index left behind by a failed `CREATE INDEX CONCURRENTLY`.
    pub valid: bool,
    pub definition: String,
}

#[derive(Debug, Clone)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Table {
    pub name: String,
    pub kind: TableKind,
    pub columns: BTreeMap<String, Column>,
    pub primary_key: Vec<String>,
    /// Column sets covered by a unique index or constraint.
    pub unique_sets: Vec<Vec<String>>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    /// `key=value;` pairs parsed from the table comment.
    pub metadata: HashMap<String, String>,
}

impl Table {
    /// Is there an index (unique or not) whose leading column is `column`?
    pub fn has_index_on(&self, column: &str) -> bool {
        self.indexes
            .iter()
            .any(|i| i.valid && i.columns.first().is_some_and(|c| c == column))
    }

    /// Is `column` alone covered by a unique index or the primary key?
    pub fn has_unique_on(&self, column: &str) -> bool {
        self.unique_sets
            .iter()
            .any(|s| s.len() == 1 && s[0] == column)
            || (self.primary_key.len() == 1 && self.primary_key[0] == column)
    }

    pub fn foreign_key_from(&self, column: &str) -> Option<&ForeignKey> {
        self.foreign_keys
            .iter()
            .find(|f| f.columns.len() == 1 && f.columns[0] == column)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelationshipKind {
    OneToOne,
    OneToMany,
    ManyToMany,
}

/// fiber's inferred relationship model, kept for `describe` / UI consumers.
#[derive(Debug, Clone)]
pub struct Relationship {
    pub kind: RelationshipKind,
    pub from_table: String,
    pub from_columns: Vec<String>,
    pub to_table: String,
    pub to_columns: Vec<String>,
    /// The join table for a many-to-many.
    pub via_table: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub tables: BTreeMap<String, Table>,
    pub relationships: Vec<Relationship>,
}

/// Tables whose name starts with this prefix are the ledger and are invisible here.
pub const LEDGER_PREFIX: &str = "_meshx";

/// fiber's default classification.
/// Covers both profiles' spellings: Postgres prints `nextval(...)`,
/// `gen_random_uuid()` and `now()`; MySQL prints `uuid()` and
/// `CURRENT_TIMESTAMP(6)`. A MySQL serial key is `extra = 'auto_increment'`
/// rather than a default, so that one is classified by the reader.
pub fn classify_default(default: &str) -> DefaultKind {
    let lower = default.to_ascii_lowercase();
    if lower.starts_with("nextval(") {
        DefaultKind::Nextval
    } else if lower.contains("uuid(") {
        DefaultKind::Uuid
    } else if lower.contains("now()") || lower.contains("current_timestamp") {
        DefaultKind::Now
    } else {
        DefaultKind::Literal(default.to_string())
    }
}

/// fiber's comment convention: `display_name=Users;format=email`.
pub fn parse_metadata(comment: &str) -> HashMap<String, String> {
    comment
        .split(';')
        .filter_map(|part| {
            let mut it = part.splitn(2, '=');
            let key = it.next()?.trim();
            let value = it.next()?.trim();
            (!key.is_empty()).then(|| (key.to_string(), value.to_string()))
        })
        .collect()
}

/// fiber's relationship inference: one-to-one when the FK columns are unique or
/// the PK, many-to-many through a join table (exactly two referenced tables and
/// the PK equals the FK columns, or the table is nothing but FK columns),
/// one-to-many otherwise.
pub fn infer_relationships(tables: &BTreeMap<String, Table>) -> Vec<Relationship> {
    let mut join_tables: BTreeSet<&str> = BTreeSet::new();
    for t in tables.values() {
        let referenced: BTreeSet<&str> = t
            .foreign_keys
            .iter()
            .map(|f| f.ref_table.as_str())
            .collect();
        if referenced.len() != 2 {
            continue;
        }
        let fk_cols: BTreeSet<&str> = t
            .foreign_keys
            .iter()
            .flat_map(|f| f.columns.iter().map(String::as_str))
            .collect();
        let pk: BTreeSet<&str> = t.primary_key.iter().map(String::as_str).collect();
        let only_fk_columns = t.columns.keys().all(|c| fk_cols.contains(c.as_str()));
        if (!pk.is_empty() && pk == fk_cols) || (only_fk_columns && fk_cols.len() == 2) {
            join_tables.insert(&t.name);
        }
    }

    let mut out = Vec::new();
    for t in tables.values() {
        if join_tables.contains(t.name.as_str()) {
            let refs: Vec<&ForeignKey> = t.foreign_keys.iter().collect();
            if refs.len() == 2 {
                out.push(Relationship {
                    kind: RelationshipKind::ManyToMany,
                    from_table: refs[0].ref_table.clone(),
                    from_columns: refs[0].columns.clone(),
                    to_table: refs[1].ref_table.clone(),
                    to_columns: refs[1].columns.clone(),
                    via_table: Some(t.name.clone()),
                });
            }
            continue;
        }
        for fk in &t.foreign_keys {
            let from: BTreeSet<&str> = fk.columns.iter().map(String::as_str).collect();
            let unique = t
                .unique_sets
                .iter()
                .any(|s| s.iter().map(String::as_str).collect::<BTreeSet<_>>() == from)
                || (!t.primary_key.is_empty()
                    && t.primary_key
                        .iter()
                        .map(String::as_str)
                        .collect::<BTreeSet<_>>()
                        == from);
            out.push(Relationship {
                kind: if unique {
                    RelationshipKind::OneToOne
                } else {
                    RelationshipKind::OneToMany
                },
                from_table: t.name.clone(),
                from_columns: fk.columns.clone(),
                to_table: fk.ref_table.clone(),
                to_columns: fk.ref_columns.clone(),
                via_table: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_parses_fiber_convention() {
        let m = parse_metadata("display_name=E-Mail;format=email; empty=;=novalue");
        assert_eq!(m.get("display_name").map(String::as_str), Some("E-Mail"));
        assert_eq!(m.get("format").map(String::as_str), Some("email"));
        assert_eq!(m.get("empty").map(String::as_str), Some(""));
        assert!(!m.contains_key(""));
    }

    #[test]
    fn default_kinds() {
        assert_eq!(
            classify_default("nextval('t_id_seq'::regclass)"),
            DefaultKind::Nextval
        );
        assert_eq!(classify_default("gen_random_uuid()"), DefaultKind::Uuid);
        assert_eq!(classify_default("now()"), DefaultKind::Now);
        // The MySQL profile's spellings reach the same classification.
        assert_eq!(classify_default("uuid()"), DefaultKind::Uuid);
        assert_eq!(classify_default("CURRENT_TIMESTAMP(6)"), DefaultKind::Now);
        assert_eq!(
            classify_default("'pending'::text"),
            DefaultKind::Literal("'pending'::text".into())
        );
    }

    #[test]
    fn join_table_is_many_to_many() {
        let mut tables = BTreeMap::new();
        let fk = |name: &str, col: &str, to: &str| ForeignKey {
            name: name.into(),
            columns: vec![col.into()],
            ref_table: to.into(),
            ref_columns: vec!["id".into()],
        };
        tables.insert(
            "a".into(),
            Table {
                name: "a".into(),
                primary_key: vec!["id".into()],
                ..Default::default()
            },
        );
        tables.insert(
            "b".into(),
            Table {
                name: "b".into(),
                primary_key: vec!["id".into()],
                ..Default::default()
            },
        );
        let mut ab = Table {
            name: "ab".into(),
            primary_key: vec!["a_id".into(), "b_id".into()],
            ..Default::default()
        };
        for c in ["a_id", "b_id"] {
            ab.columns.insert(
                c.into(),
                Column {
                    name: c.into(),
                    udt: "text".into(),
                    sql_type: "text".into(),
                    nullable: false,
                    default: None,
                    default_kind: None,
                    metadata: HashMap::new(),
                },
            );
        }
        ab.foreign_keys = vec![fk("ab_a", "a_id", "a"), fk("ab_b", "b_id", "b")];
        tables.insert("ab".into(), ab);
        let rels = infer_relationships(&tables);
        assert_eq!(rels.len(), 1);
        assert_eq!(rels[0].kind, RelationshipKind::ManyToMany);
        assert_eq!(rels[0].via_table.as_deref(), Some("ab"));
    }
}
