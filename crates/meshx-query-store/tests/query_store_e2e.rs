//! Conformance for the query store against real databases.
//!
//! Every test runs **on both engines**, because the point of the backend
//! profiles is that a claim means the same thing whichever engine a
//! source is bound to. Where the engines genuinely differ, the difference must
//! show up as a *capability* a guest can feature-detect — never as the
//! engine's name and never as a different answer to the same query.
//!
//! Needs Docker; skips gracefully without it.

mod common;

use common::*;
use meshx_query_store::backend::Engine;
use meshx_query_store::bindings::meshx::query::schema::{
    Column, ColumnCapability, Kind, State, Table, Value,
};
use meshx_query_store::bindings::meshx::query::store::{AggregateFn, CompareOp, StoreError};
use meshx_query_store::{QueryStore, SourceBinding};

/// `order` + `audit_log`: the shape the demo guest declares at v1.
fn orders_v1() -> Vec<meshx_query_store::bindings::meshx::query::schema::Table> {
    vec![
        table(
            "order",
            vec![
                required(indexed(column("customer", Kind::Text)), text("")),
                required(column("total", Kind::Float), Value::Float(0.0)),
                required(indexed(column("status", Kind::Text)), text("open")),
                column("notes", Kind::Text),
            ],
        ),
        read_only(table("audit_log", vec![column("message", Kind::Text)])),
    ]
}

#[tokio::test]
async fn a_declaration_creates_its_tables() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap_or_else(|e| panic!("{}: declare failed: {e:#}", engine_name(engine)));

        assert!(
            matches!(store.state_of("orders-api").await, Some(State::Satisfied)),
            "{}: declaration should be satisfied",
            engine_name(engine)
        );

        let d = store.describe("orders-api", SOURCE).await.unwrap();
        let mut names: Vec<&str> = d.tables.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["audit_log", "order"],
            "{}: describe should list exactly the claimed tables",
            engine_name(engine)
        );

        let order = d.tables.iter().find(|t| t.name == "order").unwrap();
        assert_eq!(
            order.primary_key,
            ["id"],
            "{}: a platform table gets the platform key",
            engine_name(engine)
        );
        assert!(
            format!("{:?}", order.capabilities).contains("PlatformOwned"),
            "{}: we created it, and the capability says so",
            engine_name(engine)
        );
        // Every claimed column is described.
        let mut described: Vec<&str> = order.columns.iter().map(|c| c.name.as_str()).collect();
        described.sort_unstable();
        assert_eq!(
            described,
            ["customer", "notes", "status", "total"],
            "{}: describe lists every claimed column",
            engine_name(engine)
        );
    }
}

#[tokio::test]
async fn a_second_version_adds_only_what_is_missing() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();
        store
            .mutate(
                "orders-api",
                SOURCE,
                vec![insert(
                    "order",
                    vec![("customer", text("ada")), ("status", text("urgent"))],
                )],
            )
            .await
            .unwrap();

        // v2 adds `priority` and stops claiming `notes`.
        let mut v2 = orders_v1();
        v2[0].columns.retain(|c| c.name != "notes");
        v2[0].columns.push(required(
            indexed(column("priority", Kind::Integer)),
            Value::Integer(0),
        ));
        store
            .declare("orders-api", SOURCE, claim("orders-api", 2, v2))
            .await
            .unwrap_or_else(|e| panic!("{}: v2 failed: {e:#}", engine_name(engine)));

        // The row written under v1 survives and gets the new column's default.
        let page = store
            .query("orders-api", SOURCE, query("order"))
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 1, "{}: row survived", engine_name(engine));
        assert_eq!(
            field_text(&rows(&page)[0], "priority").as_deref(),
            Some("0"),
            "{}: an added required column backfills its default",
            engine_name(engine)
        );

        // `notes` is no longer claimed, so this handle cannot name it — but it
        // was not dropped either (orphaned, intact).
        let err = store
            .query("orders-api", SOURCE, {
                let mut q = query("order");
                q.select = vec!["notes".into()];
                q
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{}: an unclaimed column is absent, got {err:?}",
            engine_name(engine)
        );
        assert!(
            store.column_exists("order", "notes").await,
            "{}: orphaning must not drop the column",
            engine_name(engine)
        );
    }
}

#[tokio::test]
async fn the_claim_is_the_capability() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();
        let name = engine_name(engine);

        // A table nobody claimed is absent, not forbidden.
        let err = store
            .query("orders-api", SOURCE, query("secret"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{name}: unclaimed table → not-claimed, got {err:?}"
        );

        // Filtering needs `index` on the claimed column.
        let err = store
            .query(
                "orders-api",
                SOURCE,
                filtered(
                    query("order"),
                    compare("total", CompareOp::Gt, Value::Float(1.0)),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotIndexed(_)),
            "{name}: filter on an unindexed column → not-indexed, got {err:?}"
        );

        // `mutate` needs read-write.
        let err = store
            .mutate(
                "orders-api",
                SOURCE,
                vec![insert("audit_log", vec![("message", text("nope"))])],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::ReadOnly(_)),
            "{name}: writing a read claim → read-only, got {err:?}"
        );
    }
}

#[tokio::test]
async fn two_holders_join_on_the_shared_columns() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store.bind("analytics").await;
        let name = engine_name(engine);

        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();

        // `analytics` shares `order` and adds a column of its own.
        let analytics = vec![table(
            "order",
            vec![
                required(indexed(column("customer", Kind::Text)), text("")),
                required(
                    indexed(column("reviewed", Kind::Boolean)),
                    Value::Boolean(false),
                ),
            ],
        )];
        store
            .declare("analytics", SOURCE, claim("analytics", 1, analytics))
            .await
            .unwrap_or_else(|e| panic!("{name}: analytics failed: {e:#}"));

        // One column, two holders: the join added `reviewed` to the same table.
        assert!(
            store.column_exists("order", "reviewed").await,
            "{name}: the join should have added `reviewed`"
        );

        // Each handle sees only its own claim, although both columns exist.
        let err = store
            .query(
                "orders-api",
                SOURCE,
                filtered(
                    query("order"),
                    compare("reviewed", CompareOp::Eq, Value::Boolean(true)),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{name}: orders-api must not see analytics' column, got {err:?}"
        );
        let err = store
            .query(
                "analytics",
                SOURCE,
                filtered(
                    query("order"),
                    compare("status", CompareOp::Eq, text("open")),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{name}: analytics must not see orders-api' column, got {err:?}"
        );
    }
}

#[tokio::test]
async fn a_type_conflict_is_refused_and_applies_nothing() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store.bind("analytics").await;
        let name = engine_name(engine);

        let mut v1 = orders_v1();
        v1[0].columns.push(required(
            indexed(column("priority", Kind::Integer)),
            Value::Integer(0),
        ));
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, v1))
            .await
            .unwrap();

        // The same column claimed as text by another holder cannot be joined.
        let clashing = vec![table(
            "order",
            vec![required(indexed(column("priority", Kind::Text)), text(""))],
        )];
        let err = store
            .declare("analytics", SOURCE, claim("analytics", 1, clashing))
            .await
            .expect_err("a type conflict must fail the deploy");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("priority") && msg.contains("orders-api") && msg.contains("analytics"),
            "{name}: the conflict must name the column and both holders, got: {msg}"
        );

        // Nothing was applied: the refused holder created no table of its own,
        // and the standing holder's claim still works.
        assert!(
            !store.table_exists("report").await,
            "{name}: a refused deploy must apply no DDL"
        );
        store
            .query("orders-api", SOURCE, query("order"))
            .await
            .unwrap_or_else(|e| panic!("{name}: the satisfied holder must be unaffected: {e:?}"));
    }
}

#[tokio::test]
async fn an_external_table_is_adopted_with_its_own_key() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("reporting", engine).await;
        let name = engine_name(engine);

        // Someone else's table: its own key, no platform columns.
        let ddl = match engine {
            Engine::Postgres =>
                "create table {schema}.\"invoice\" (
                   number serial primary key, amount numeric(12,2) not null default 0, note text);
                 insert into {schema}.\"invoice\" (amount, note) values (12.50, 'outside')",
            Engine::MySql =>
                "create table {schema}.`invoice` (
                   number int auto_increment primary key, amount decimal(12,2) not null default 0, note text);
                 insert into {schema}.`invoice` (amount, note) values (12.50, 'outside')",
            Engine::Sqlite =>
                "create table {schema}.\"invoice\" (
                   number integer primary key autoincrement, amount numeric not null default 0, note text);
                 insert into {schema}.\"invoice\" (amount, note) values (12.50, 'outside')",
        };
        store.exec(ddl).await;

        store
            .declare(
                "reporting",
                SOURCE,
                claim(
                    "reporting",
                    1,
                    vec![read_only(table(
                        "invoice",
                        vec![column("note", Kind::Text)],
                    ))],
                ),
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: adopting an external table failed: {e:#}"));

        let d = store.describe("reporting", SOURCE).await.unwrap();
        let invoice = d.tables.iter().find(|t| t.name == "invoice").unwrap();
        assert!(
            !format!("{:?}", invoice.capabilities).contains("PlatformOwned"),
            "{name}: an adopted table is not platform-owned, so GC can never touch it"
        );
        assert_eq!(
            invoice.primary_key,
            ["number"],
            "{name}: an adopted table keeps its own key"
        );

        // Its rows are readable through the claim, using that key as the id.
        let page = store
            .query("reporting", SOURCE, query("invoice"))
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 1, "{name}: the external row is readable");
        assert_eq!(
            field_text(&rows(&page)[0], "id").as_deref(),
            Some("1"),
            "{name}: the row identity is the table's own key"
        );
    }
}

#[tokio::test]
async fn capabilities_differ_but_never_name_the_engine() {
    let Some(env) = boot().await else { return };
    let mut seen: Vec<(Engine, usize)> = Vec::new();
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();
        let d = store.describe("orders-api", SOURCE).await.unwrap();

        // The descriptor is a guest-visible value: it must not leak the engine.
        let rendered = format!("{:?}", d.capabilities).to_lowercase();
        for banned in ["postgres", "mysql", "mariadb", "innodb", "pg_", "sqlite"] {
            assert!(
                !rendered.contains(banned),
                "{}: the source descriptor leaked '{banned}': {rendered}",
                engine_name(engine)
            );
        }
        seen.push((engine, d.capabilities.len()));
    }
    // Postgres has transactional DDL and concurrent index builds; MySQL has
    // neither, so the feature-detection surface genuinely differs.
    let pg = seen.iter().find(|(e, _)| *e == Engine::Postgres).unwrap().1;
    let my = seen.iter().find(|(e, _)| *e == Engine::MySql).unwrap().1;
    assert!(
        pg > my,
        "the two profiles should report different capabilities (postgres {pg}, mysql {my})"
    );
}

#[tokio::test]
async fn the_query_surface_answers_the_same_on_both_engines() {
    let Some(env) = boot().await else { return };
    /// What one engine answered, so the two can be compared field by field.
    struct Answer {
        rows: Vec<String>,
        total: Option<u64>,
        aggregates: Vec<String>,
    }
    let mut answers: Vec<Answer> = Vec::new();
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        let name = engine_name(engine);
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();

        for (customer, status) in [("ada", "open"), ("grace", "urgent"), ("alan", "open")] {
            store
                .mutate(
                    "orders-api",
                    SOURCE,
                    vec![insert(
                        "order",
                        vec![("customer", text(customer)), ("status", text(status))],
                    )],
                )
                .await
                .unwrap_or_else(|e| panic!("{name}: insert failed: {e:?}"));
        }

        // filter + sort + total
        let mut q = filtered(
            query("order"),
            set_test("status", vec![text("open")], false),
        );
        q.sort = vec![sort("customer", false)];
        q.total = true;
        let page = store.query("orders-api", SOURCE, q).await.unwrap();
        let customers: Vec<String> = rows(&page)
            .iter()
            .filter_map(|r| field_text(r, "customer"))
            .collect();

        // whole-result aggregate
        let mut q = query("order");
        q.aggregates = vec![aggregate("n", AggregateFn::Count, "")];
        let agg = store.query("orders-api", SOURCE, q).await.unwrap();
        let aggs: Vec<String> = agg
            .aggregates
            .iter()
            .map(|(k, v)| format!("{k}={}", render(v)))
            .collect();

        answers.push(Answer {
            rows: customers,
            total: page.total,
            aggregates: aggs,
        });
    }

    let (first, second) = (&answers[0], &answers[1]);
    assert_eq!(
        first.rows, second.rows,
        "the same filter+sort must return the same rows on both engines"
    );
    assert_eq!(
        first.total, second.total,
        "`total` must agree across engines"
    );
    assert_eq!(
        first.aggregates, second.aggregates,
        "aggregates must agree across engines"
    );
    assert_eq!(
        first.rows,
        ["ada", "alan"],
        "the filter and sort were actually applied"
    );
}

// ---------------------------------------------------------------------------
// helpers that look at the live database directly
// ---------------------------------------------------------------------------

fn render(v: &Value) -> String {
    match v {
        Value::Text(s)
        | Value::Timestamp(s)
        | Value::Decimal(s)
        | Value::Date(s)
        | Value::Uuid(s)
        | Value::Json(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Bytes(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Null => "null".into(),
    }
}

// ---------------------------------------------------------------------------
// Materialization
// ---------------------------------------------------------------------------

/// Decision 11: a keyless engine-virtual relation (a view) is claimable
/// **read-only and without a row identity** — no `id` in its rows, no anchor
/// paging, no writes — and the reconciler never alters it.
#[tokio::test]
async fn a_keyless_view_is_claimable_read_only_without_a_row_identity() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        let name = engine_name(engine);
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();
        store
            .mutate(
                "orders-api",
                SOURCE,
                vec![
                    insert(
                        "order",
                        vec![("customer", text("ann")), ("status", text("open"))],
                    ),
                    insert(
                        "order",
                        vec![("customer", text("bob")), ("status", text("closed"))],
                    ),
                ],
            )
            .await
            .unwrap();

        // `order` is a reserved word, so the quoting is engine-specific.
        store
            .exec(match engine {
                Engine::Postgres => {
                    "create view {schema}.open_order as select * from {schema}.\"order\""
                }
                Engine::MySql => {
                    "create view {schema}.open_order as select * from {schema}.`order`"
                }
                Engine::Sqlite => {
                    "create view {schema}.open_order as select * from {schema}.\"order\""
                }
            })
            .await;

        // Read-write over a keyless relation is refused: nothing to write by.
        let mut claimed = orders_v1();
        claimed.push(table("open_order", vec![column("customer", Kind::Text)]));
        let e = store
            .declare("orders-api", SOURCE, claim("orders-api", 2, claimed))
            .await
            .expect_err("a keyless virtual relation is read-only");
        assert!(
            format!("{e:#}").contains("read-only"),
            "{name}: the refusal should say read-only, got {e:#}"
        );

        // Read-only is accepted, and the view was not touched either way.
        let mut claimed = orders_v1();
        claimed.push(read_only(table(
            "open_order",
            vec![column("customer", Kind::Text), column("status", Kind::Text)],
        )));
        store
            .declare("orders-api", SOURCE, claim("orders-api", 3, claimed))
            .await
            .unwrap_or_else(|e| panic!("{name}: a read claim over a view is satisfiable: {e:#}"));
        assert!(
            store.table_exists("open_order").await,
            "{name}: the view must survive"
        );

        let page = store
            .query("orders-api", SOURCE, query("open_order"))
            .await
            .unwrap_or_else(|e| panic!("{name}: query the view: {e:?}"));
        assert_eq!(page.rows.len(), 2, "{name}");
        assert!(
            !page.columns.iter().any(|c| c == "id"),
            "{name}: a keyless relation's result has no id column, got {:?}",
            page.columns
        );
        for row in &rows(&page) {
            assert!(
                field(row, "id").is_none(),
                "{name}: a keyless relation's rows carry no id, got {row:?}"
            );
            assert!(field_text(row, "customer").is_some(), "{name}");
        }
        let mut with_total = query("open_order");
        with_total.total = true;
        let page = store.query("orders-api", SOURCE, with_total).await.unwrap();
        assert_eq!(page.total, Some(2), "{name}: totals still work");
        assert_eq!(page.rows.len(), 2, "{name}");

        let mut anchored = query("open_order");
        anchored.anchor = Some("anything".into());
        let e = store
            .query("orders-api", SOURCE, anchored)
            .await
            .unwrap_err();
        assert!(
            matches!(e, StoreError::LimitExceeded(_)),
            "{name}: anchor paging needs a row identity, got {e:?}"
        );

        let d = store.describe("orders-api", SOURCE).await.unwrap();
        let view = d.tables.iter().find(|t| t.name == "open_order").unwrap();
        assert!(view.primary_key.is_empty(), "{name}");
        let caps = format!("{:?}", view.capabilities);
        for absent in ["KeysetPaging", "Writable", "PlatformOwned", "GeneratedId"] {
            assert!(
                !caps.contains(absent),
                "{name}: {absent} must be absent, got {caps}"
            );
        }
        assert!(caps.contains("ExactTotal"), "{name}: {caps}");
    }
}

/// The three capability levels answer, and a virtual relation reports a
/// different set from a stored one without either being named.
#[tokio::test]
async fn capabilities_are_reported_at_three_levels() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("orders-api", engine).await;
        let name = engine_name(engine);
        store
            .declare("orders-api", SOURCE, claim("orders-api", 1, orders_v1()))
            .await
            .unwrap();
        let d = store.describe("orders-api", SOURCE).await.unwrap();

        // Source: both profiles can create schema, join and write in a
        // transaction; only Postgres has transactional DDL.
        let source_caps = format!("{:?}", d.capabilities);
        for expected in ["SchemaMutable", "CrossTableJoin", "TransactionalWrite"] {
            assert!(
                source_caps.contains(expected),
                "{name}: source should report {expected}, got {source_caps}"
            );
        }

        let order = d.tables.iter().find(|t| t.name == "order").unwrap();
        assert!(
            format!("{:?}", order.capabilities).contains("PlatformOwned"),
            "{name}: a platform table says so through its capabilities"
        );
        let table_caps = format!("{:?}", order.capabilities);
        for expected in ["PlatformOwned", "GeneratedId", "KeysetPaging", "Writable"] {
            assert!(
                table_caps.contains(expected),
                "{name}: order should report {expected}, got {table_caps}"
            );
        }

        // A read-only claim is not `Writable`.
        let audit = d.tables.iter().find(|t| t.name == "audit_log").unwrap();
        assert!(
            !format!("{:?}", audit.capabilities).contains("Writable"),
            "{name}: a read claim must not report Writable"
        );

        // Column: `filterable` follows `index`, and carries the operator list.
        let status = order.columns.iter().find(|c| c.name == "status").unwrap();
        let filterable = status.capabilities.iter().find_map(|c| match c {
            ColumnCapability::Filterable(ops) => Some(ops),
            _ => None,
        });
        assert!(
            filterable.is_some_and(|ops| ops.len() == 6),
            "{name}: an indexed column reports every operator it accepts"
        );

        // `total` is not indexed, so it is not filterable — the same rule the
        // query path enforces as `not-indexed`.
        let total = order.columns.iter().find(|c| c.name == "total").unwrap();
        assert!(
            !total
                .capabilities
                .iter()
                .any(|c| matches!(c, ColumnCapability::Filterable(_))),
            "{name}: an unindexed column must not report Filterable"
        );
        // …but it is numeric, so `sum`/`avg` are accepted over it.
        assert!(
            total
                .capabilities
                .iter()
                .any(|c| matches!(c, ColumnCapability::Aggregatable)),
            "{name}: a numeric column reports Aggregatable"
        );
    }
}

/// stored mode: an external system is materialised by a **sync
/// holder** — a durable holder that declares the upstream's shape and writes
/// rows into it. This is the shape Fibery's synchronizer implements, and
/// it needs nothing the dynamic path does not already provide.
///
/// The three things worth proving: the synced tables are ordinary tables, the
/// sync holder's watermark is a column of a table it claims rather than a side
/// channel, and a component holder can claim a *subset* and join the lattice
/// without seeing the sync holder's private bookkeeping.
#[tokio::test]
async fn a_sync_holder_materialises_an_external_system() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("sync:billing", engine).await;
        store.bind("billing-api").await;
        let name = engine_name(engine);

        // The upstream's shape, as the synchroniser sees it, plus its own
        // watermark table. `external_id` is the upstream's key, not ours.
        let synced = vec![
            table(
                "billing_customer",
                vec![
                    required(unique(column("external_id", Kind::Text)), text("")),
                    required(indexed(column("email", Kind::Text)), text("")),
                    required(indexed(column("updated", Kind::Bigint)), Value::Integer(0)),
                ],
            ),
            table(
                "sync_state",
                vec![
                    required(unique(column("upstream", Kind::Text)), text("")),
                    required(column("watermark", Kind::Bigint), Value::Integer(0)),
                ],
            ),
        ];
        store
            .declare("sync:billing", SOURCE, claim("sync:billing", 1, synced))
            .await
            .unwrap_or_else(|e| panic!("{name}: sync holder failed to declare: {e:#}"));

        // One sync pass: two upstream rows plus the watermark it reached.
        for (id, email, updated) in [
            ("cus_1", "ada@example.com", 100),
            ("cus_2", "alan@example.com", 200),
        ] {
            store
                .mutate(
                    "sync:billing",
                    SOURCE,
                    vec![insert(
                        "billing_customer",
                        vec![
                            ("external_id", text(id)),
                            ("email", text(email)),
                            ("updated", Value::Integer(updated)),
                        ],
                    )],
                )
                .await
                .unwrap_or_else(|e| panic!("{name}: sync insert failed: {e:?}"));
        }
        let watermark_id = store
            .mutate(
                "sync:billing",
                SOURCE,
                vec![insert(
                    "sync_state",
                    vec![
                        ("upstream", text("billing")),
                        ("watermark", Value::Integer(200)),
                    ],
                )],
            )
            .await
            .unwrap()
            .remove(0);

        // A component claims a *subset* of the synced shape. It never declares
        // the watermark, and it is a second holder on the same tables.
        let consumer = vec![read_only(table(
            "billing_customer",
            vec![required(indexed(column("email", Kind::Text)), text(""))],
        ))];
        store
            .declare("billing-api", SOURCE, claim("billing-api", 1, consumer))
            .await
            .unwrap_or_else(|e| panic!("{name}: consumer failed to declare: {e:#}"));

        let page = store
            .query("billing-api", SOURCE, query("billing_customer"))
            .await
            .unwrap();
        assert_eq!(
            page.rows.len(),
            2,
            "{name}: the consumer reads what the sync holder wrote"
        );

        // The sync holder's bookkeeping is not part of the consumer's claim.
        let err = store
            .query("billing-api", SOURCE, query("sync_state"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{name}: the watermark table is invisible to the consumer, got {err:?}"
        );
        // Nor are the columns it did not claim, although they exist.
        let err = store
            .query(
                "billing-api",
                SOURCE,
                filtered(
                    query("billing_customer"),
                    compare("external_id", CompareOp::Eq, text("cus_1")),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotClaimed(_)),
            "{name}: the upstream key is not in the consumer's claim, got {err:?}"
        );

        // A second, incremental pass: the watermark advances in place and the
        // new row is visible to the consumer immediately.
        store
            .mutate(
                "sync:billing",
                SOURCE,
                vec![
                    insert(
                        "billing_customer",
                        vec![
                            ("external_id", text("cus_3")),
                            ("email", text("grace@example.com")),
                            ("updated", Value::Integer(300)),
                        ],
                    ),
                    patch(
                        "sync_state",
                        &watermark_id,
                        vec![("watermark", Value::Integer(300))],
                    ),
                ],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: incremental pass failed: {e:?}"));

        let page = store
            .query("billing-api", SOURCE, query("billing_customer"))
            .await
            .unwrap();
        assert_eq!(
            page.rows.len(),
            3,
            "{name}: the consumer sees the incremental row"
        );

        // The watermark is readable by its owner, from an ordinary claimed column.
        let state = store
            .query("sync:billing", SOURCE, query("sync_state"))
            .await
            .unwrap();
        assert_eq!(
            field_text(&rows(&state)[0], "watermark").as_deref(),
            Some("300"),
            "{name}: the watermark advanced in the table the holder claims"
        );
    }
}

// ---------------------------------------------------------------------------
// upsert and stored mode through the dynamic path
// ---------------------------------------------------------------------------

use std::sync::Arc;

use common::http_provider::{HttpProvider, Upstream, charge};
const PROVIDER: &str = "billing";

fn external_ids(rows: &[Vec<(String, Value)>]) -> Vec<String> {
    let mut ids: Vec<String> = rows
        .iter()
        .filter_map(|r| field_text(r, "external_id"))
        .collect();
    ids.sort();
    ids
}

/// `upsert` is insert-or-patch keyed on a column claimed `unique`: the same
/// key twice is one row with the second values and the first id; a different
/// key is a second row; anything else is refused before SQL.
#[tokio::test]
async fn upsert_on_a_claimed_unique_column_is_insert_or_patch() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("crm", engine).await;
        let name = engine_name(engine);
        let crm = vec![
            table(
                "customer",
                vec![
                    unique(column("email", Kind::Text)),
                    column("nick", Kind::Text),
                    required(indexed(column("visits", Kind::Integer)), Value::Integer(0)),
                ],
            ),
            read_only(table("audit_log", vec![column("message", Kind::Text)])),
        ];
        store
            .declare("crm", SOURCE, claim("crm", 1, crm))
            .await
            .unwrap();

        let first = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert(
                    "customer",
                    "email",
                    vec![
                        ("email", text("a@x")),
                        ("nick", text("ann")),
                        ("visits", Value::Integer(1)),
                    ],
                )],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: first upsert inserts: {e:?}"));
        let again = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert(
                    "customer",
                    "email",
                    vec![("email", text("a@x")), ("visits", Value::Integer(2))],
                )],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: second upsert patches: {e:?}"));
        assert_eq!(first, again, "{name}: the existing row keeps its id");
        let other = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert(
                    "customer",
                    "email",
                    vec![("email", text("b@x")), ("nick", text("bob"))],
                )],
            )
            .await
            .unwrap();
        assert_ne!(other[0], first[0], "{name}: a new key is a new row");

        let mut q = query("customer");
        q.total = true;
        q.sort = vec![sort("visits", false)];
        let page = store.query("crm", SOURCE, q).await.unwrap();
        assert_eq!(page.total, Some(2), "{name}");
        let all = rows(&page);
        let ann = all
            .iter()
            .find(|r| field_text(r, "email").as_deref() == Some("a@x"))
            .unwrap();
        assert!(
            matches!(field(ann, "visits"), Some(Value::Integer(2))),
            "{name}: the patched column changed, got {ann:?}"
        );
        assert_eq!(
            field_text(ann, "nick").as_deref(),
            Some("ann"),
            "{name}: a column the patch did not name is kept"
        );

        // Refusals, none of which reach SQL.
        let e = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert("customer", "nick", vec![("nick", text("x"))])],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(e, StoreError::NotClaimed(_)),
            "{name}: a key column not claimed unique → not-claimed, got {e:?}"
        );
        let e = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert("customer", "email", vec![("nick", text("x"))])],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(e, StoreError::NotClaimed(_)),
            "{name}: a missing key value → not-claimed, got {e:?}"
        );
        let e = store
            .mutate(
                "crm",
                SOURCE,
                vec![upsert("audit_log", "message", vec![("message", text("x"))])],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(e, StoreError::ReadOnly(_)),
            "{name}: a read claim → read-only, got {e:?}"
        );

        // A batch is still one transaction: a refused upsert after a good one
        // leaves nothing behind.
        let e = store
            .mutate(
                "crm",
                SOURCE,
                vec![
                    upsert("customer", "email", vec![("email", text("c@x"))]),
                    upsert("customer", "nick", vec![("nick", text("boom"))]),
                ],
            )
            .await
            .unwrap_err();
        assert!(matches!(e, StoreError::NotClaimed(_)), "{name}: {e:?}");
        let mut q = query("customer");
        q.total = true;
        let page = store.query("crm", SOURCE, q).await.unwrap();
        assert_eq!(page.total, Some(2), "{name}: the batch rolled back");
    }
}

/// The claim a consumer writes once, for either mode.
fn charge_claim() -> Vec<Table> {
    vec![read_only(table(
        "charge",
        vec![
            indexed(column("external_id", Kind::Text)),
            column("amount", Kind::Bigint),
            indexed(column("status", Kind::Text)),
            indexed(column("created", Kind::Bigint)),
        ],
    ))]
}

/// What the syncer service claims on the stored source: every provided
/// column plus `external_id unique`.
fn synced_claim() -> Vec<Table> {
    vec![table(
        "charge",
        vec![
            unique(column("external_id", Kind::Text)),
            column("amount", Kind::Bigint),
            indexed(column("status", Kind::Text)),
            indexed(column("created", Kind::Bigint)),
        ],
    )]
}

/// One pass of the syncer service, played through the dynamic path: rows past
/// `max(created)` are read from the adapter (virtual binding) and upserted on
/// `external_id` into the stored source.
async fn sync_pass(store: &QueryStore, holder: &str) -> u64 {
    let mut wm = query("charge");
    wm.aggregates = vec![aggregate("wm", AggregateFn::Max, "created")];
    wm.limit = 1;
    let since = store
        .query(holder, SOURCE, wm)
        .await
        .unwrap()
        .aggregates
        .into_iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("wm", Value::Integer(i)) => Some(i),
            _ => None,
        });
    let mut q = query("charge");
    if let Some(since) = since {
        q = filtered(q, compare("created", CompareOp::Gt, Value::Integer(since)));
    }
    q.sort = vec![sort("created", false)];
    q.limit = 100;
    let fetched = rows(&store.query(holder, PROVIDER, q).await.unwrap());
    let batch: Vec<_> = fetched
        .iter()
        .map(|r| {
            let val = |c: &str| field(r, c).cloned().unwrap_or(Value::Null);
            upsert(
                "charge",
                "external_id",
                vec![
                    ("external_id", val("external_id")),
                    ("amount", val("amount")),
                    ("status", val("status")),
                    ("created", val("created")),
                ],
            )
        })
        .collect();
    if batch.is_empty() {
        return 0;
    }
    store.mutate(holder, SOURCE, batch).await.unwrap().len() as u64
}

/// Same adapter, same claim, two bindings: a consumer bound to the adapter
/// (virtual) and one bound to the source a syncer fills (stored). What differs
/// is the reported capabilities, never a mode name.
#[tokio::test]
async fn one_claim_deploys_against_both_modes_and_only_capabilities_differ() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("billing-report", engine).await;
        let name = engine_name(engine);
        let up = Upstream::start().await;
        store
            .attach_provider(PROVIDER, Arc::new(HttpProvider::new("billing", &up.base)))
            .await
            .unwrap();

        // The syncer: a holder with two sources, the database and the adapter.
        store
            .bind_holder(
                "billing-sync",
                &[SourceBinding {
                    name: SOURCE.into(),
                    database_url: store.database_url().into(),
                    schema: store.schema.clone(),
                    engine,
                    pool_size: None,
                }],
            )
            .await
            .unwrap();
        store
            .bind_holder_to("billing-sync", PROVIDER)
            .await
            .unwrap();
        // One holder, two sources: one claim per source.
        store
            .declare(
                "billing-sync",
                SOURCE,
                claim("billing-sync", 1, synced_claim()),
            )
            .await
            .unwrap();
        store
            .declare(
                "billing-sync",
                PROVIDER,
                claim("billing-sync", 1, charge_claim()),
            )
            .await
            .unwrap();
        assert_eq!(
            sync_pass(&store, "billing-sync").await,
            3,
            "{name}: first pass writes every row"
        );

        // Incremental: only rows past max(created) come back, upserted in place.
        up.update("ch_1", |c| {
            c.amount = 9999;
            c.created = 400;
        });
        up.insert(charge("ch_4", 100, "paid", 500));
        assert_eq!(sync_pass(&store, "billing-sync").await, 2, "{name}");

        // Two consumers of the same claim.
        store
            .bind_holder_to("billing-live", PROVIDER)
            .await
            .unwrap();
        store
            .declare(
                "billing-live",
                PROVIDER,
                claim("billing-live", 1, charge_claim()),
            )
            .await
            .unwrap();
        store
            .declare(
                "billing-report",
                SOURCE,
                claim("billing-report", 1, charge_claim()),
            )
            .await
            .unwrap();

        let stored = store.describe("billing-report", SOURCE).await.unwrap();
        let live = store.describe("billing-live", PROVIDER).await.unwrap();
        let stored_caps = format!("{:?}", stored.tables[0].capabilities);
        let live_caps = format!("{:?}", live.tables[0].capabilities);
        for gained in ["ExactTotal", "Aggregatable"] {
            assert!(
                stored_caps.contains(gained),
                "{name}: stored gains {gained}: {stored_caps}"
            );
            assert!(
                !live_caps.contains(gained),
                "{name}: virtual lacks {gained}: {live_caps}"
            );
        }
        assert!(
            live_caps.contains("KeysetPaging") && stored_caps.contains("KeysetPaging"),
            "{name}"
        );
        assert!(
            !stored.capabilities.is_empty() && live.capabilities.is_empty(),
            "{name}"
        );

        // The same query answers the same rows either way; the stored side
        // also answers totals and aggregates, which the virtual side refuses.
        let mut q = query("charge");
        q.nodes = vec![compare("status", CompareOp::Eq, text("paid"))];
        q.root = Some(0);
        let a = store
            .query("billing-report", SOURCE, q.clone())
            .await
            .unwrap();
        let b = store
            .query("billing-live", PROVIDER, q.clone())
            .await
            .unwrap();
        let (a_rows, b_rows) = (rows(&a), rows(&b));
        assert_eq!(external_ids(&a_rows), external_ids(&b_rows), "{name}");
        assert_eq!(external_ids(&a_rows), ["ch_1", "ch_3", "ch_4"], "{name}");
        let ch_1 = a_rows
            .iter()
            .find(|r| field_text(r, "external_id").as_deref() == Some("ch_1"))
            .unwrap();
        assert!(
            matches!(field(ch_1, "amount"), Some(Value::Integer(9999))),
            "{name}: upserted in place, got {ch_1:?}"
        );
        q.total = true;
        q.aggregates = vec![aggregate("sum", AggregateFn::Sum, "amount")];
        let a = store
            .query("billing-report", SOURCE, q.clone())
            .await
            .unwrap();
        assert_eq!(a.total, Some(3), "{name}");
        assert!(
            store.query("billing-live", PROVIDER, q).await.is_err(),
            "{name}: refused, not emulated"
        );

        // Neither descriptor names an engine, a mode, or the upstream.
        for d in [&stored, &live] {
            let rendered = format!("{d:?}").to_lowercase();
            for banned in [
                "postgres",
                "mysql",
                "http",
                "stripe",
                "stored-mode",
                "virtual-mode",
            ] {
                assert!(
                    !rendered.contains(banned),
                    "{name}: descriptor leaked '{banned}'"
                );
            }
        }
    }
}

/// the join MUST be order-independent. The same two claims, deployed in
/// both orders, must leave the same physical column and satisfy both holders
/// either way.
///
/// The pair is the one the MySQL profile is most exposed to: a plain `text`
/// column, and a second holder that wants an index on it. InnoDB cannot key a
/// `TEXT` column without a prefix length, so the profile creates an indexed
/// `text` claim as `varchar(255)` (`backend/mysql.rs`). Whether it does the
/// same when the column already exists, and whether the column still holds
/// what `text` holds afterwards, is what this checks.
#[tokio::test]
async fn an_index_claim_joins_the_same_whichever_holder_deploys_first() {
    let Some(env) = boot().await else { return };

    // Longer than the MySQL profile's indexed-text width. A column claimed
    // `text` must hold it in either order, or the index claim narrowed
    // somebody else's column — which never happens.
    let long_note = "n".repeat(300);

    let writer = || vec![table("order", vec![column("notes", Kind::Text)])];
    let reader = || {
        vec![read_only(table(
            "order",
            vec![indexed(column("notes", Kind::Text))],
        ))]
    };

    for engine in ENGINES {
        let name = engine_name(engine);
        let mut physical: Vec<(&str, String)> = Vec::new();

        for (order, first, second) in [
            (
                "writer then reader",
                ("writer", writer()),
                ("reader", reader()),
            ),
            (
                "reader then writer",
                ("reader", reader()),
                ("writer", writer()),
            ),
        ] {
            let store = env.case(first.0, engine).await;
            store.bind(second.0).await;

            store
                .declare(first.0, SOURCE, claim(first.0, 1, first.1))
                .await
                .unwrap_or_else(|e| {
                    panic!("{name}, {order}: the first holder must be satisfied: {e:#}")
                });
            store
                .declare(second.0, SOURCE, claim(second.0, 1, second.1))
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "{name}, {order}: the second holder must join — \
                         `text` and `text, index` are compatible: {e:#}"
                    )
                });

            // The writer claimed `text`. Whatever the join did physically, the
            // column must still hold what `text` holds.
            let ids = store
                .mutate(
                    "writer",
                    SOURCE,
                    vec![insert("order", vec![("notes", text(&long_note))])],
                )
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "{name}, {order}: a 300-char value must fit a column claimed `text`, \
                         whoever else claimed an index on it: {e:?}"
                    )
                });

            // The reader claimed the index: the filter must be accepted, and it
            // must find the row on its full value.
            let page = store
                .query(
                    "reader",
                    SOURCE,
                    filtered(
                        query("order"),
                        compare("notes", CompareOp::Eq, text(&long_note)),
                    ),
                )
                .await
                .unwrap_or_else(|e| {
                    panic!("{name}, {order}: the reader claimed `index`, so filtering on it must be accepted: {e:?}")
                });
            let found = rows(&page);
            assert_eq!(
                found.len(),
                1,
                "{name}, {order}: the indexed filter must find the row on its full value"
            );
            assert_eq!(
                field_text(&found[0], "id").as_deref(),
                Some(ids[0].as_str()),
                "{name}, {order}: the row the writer inserted"
            );

            let d = store.describe("writer", SOURCE).await.unwrap();
            let notes = d
                .tables
                .iter()
                .find(|t| t.name == "order")
                .and_then(|t| t.columns.iter().find(|c| c.name == "notes"))
                .unwrap_or_else(|| {
                    panic!("{name}, {order}: the writer's descriptor must carry `order.notes`")
                });
            physical.push((order, format!("{notes:?}")));
        }

        // Same join, same column: what the column physically is must not depend
        // on who deployed first.
        assert_eq!(
            physical[0].1, physical[1].1,
            "{name}: the join is order-independent, but `order.notes` describes as {} after {} and {} after {}",
            physical[0].1, physical[0].0, physical[1].1, physical[1].0
        );
    }
}

/// WIT `value`: every `column-type` has its own variant, so a cell never has
/// to be approximated by a wider one. A decimal comes back as the exact text
/// the engine holds, a uuid canonical, a date as `YYYY-MM-DD`, json as one
/// document, bytes as bytes — on both engines, through a write and a read,
/// and through a filter on the indexed ones.
#[tokio::test]
async fn every_column_kind_round_trips_as_its_own_value() {
    let Some(env) = boot().await else { return };
    let asset_claim = || {
        vec![table(
            "asset",
            vec![
                indexed(column("price", Kind::Decimal)),
                indexed(column("issued", Kind::Date)),
                indexed(column("ref", Kind::Uuid)),
                column("meta", Kind::Json),
                column("blob", Kind::Bytes),
            ],
        )]
    };
    let blob: Vec<u8> = vec![0x00, 0xff, 0x10, 0x7f, 0x80];

    for engine in ENGINES {
        let store = env.case("assets", engine).await;
        let name = engine_name(engine);
        store
            .declare("assets", SOURCE, claim("assets", 1, asset_claim()))
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));

        let ids = store
            .mutate(
                "assets",
                SOURCE,
                vec![insert(
                    "asset",
                    vec![
                        ("price", Value::Decimal("12.50".into())),
                        ("issued", Value::Date("2026-09-09".into())),
                        (
                            "ref",
                            Value::Uuid("6ba7b810-9dad-11d1-80b4-00c04fd430c8".into()),
                        ),
                        ("meta", Value::Json(r#"{"k":[1,2]}"#.into())),
                        ("blob", Value::Bytes(blob.clone())),
                    ],
                )],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: insert of every kind: {e:?}"));

        let page = store.query("assets", SOURCE, query("asset")).await.unwrap();
        let got = rows(&page);
        assert_eq!(got.len(), 1, "{name}");
        let row = &got[0];
        assert_eq!(field_text(row, "id").as_deref(), Some(ids[0].as_str()));

        // The variant is the column's own, and the text is exact.
        match field(row, "price") {
            Some(Value::Decimal(s)) => assert!(
                s.trim_end_matches('0').trim_end_matches('.') == "12.5",
                "{name}: decimal is exact text, got {s}"
            ),
            other => panic!("{name}: price must be a decimal, got {other:?}"),
        }
        assert!(
            matches!(field(row, "issued"), Some(Value::Date(s)) if s == "2026-09-09"),
            "{name}: date, got {:?}",
            field(row, "issued")
        );
        assert!(
            matches!(field(row, "ref"), Some(Value::Uuid(s)) if s == "6ba7b810-9dad-11d1-80b4-00c04fd430c8"),
            "{name}: uuid, got {:?}",
            field(row, "ref")
        );
        match field(row, "meta") {
            Some(Value::Json(s)) => {
                let parsed: serde_json::Value = serde_json::from_str(s).unwrap();
                assert_eq!(parsed["k"][1], 2, "{name}: json is one document, got {s}");
            }
            other => panic!("{name}: meta must be json, got {other:?}"),
        }
        assert!(
            matches!(field(row, "blob"), Some(Value::Bytes(b)) if *b == blob),
            "{name}: bytes come back as bytes, got {:?}",
            field(row, "blob")
        );

        // Filters bind the same variants.
        for (col, value) in [
            ("price", Value::Decimal("12.5".into())),
            ("issued", Value::Date("2026-09-09".into())),
            (
                "ref",
                Value::Uuid("6BA7B810-9DAD-11D1-80B4-00C04FD430C8".to_lowercase()),
            ),
        ] {
            let page = store
                .query(
                    "assets",
                    SOURCE,
                    filtered(query("asset"), compare(col, CompareOp::Eq, value)),
                )
                .await
                .unwrap_or_else(|e| panic!("{name}: filter on {col}: {e:?}"));
            assert_eq!(page.rows.len(), 1, "{name}: eq on {col} finds the row");
        }
        let page = store
            .query(
                "assets",
                SOURCE,
                filtered(
                    query("asset"),
                    compare("price", CompareOp::Gt, Value::Decimal("12.49".into())),
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            page.rows.len(),
            1,
            "{name}: decimal compares numerically, not as text"
        );
    }
}

/// A `bytes` column takes no default (WIT `column-claim.default`), and a
/// default of the wrong variant is refused before any DDL — the claim is
/// unsatisfiable, not silently coerced.
#[tokio::test]
async fn a_default_must_match_its_columns_kind() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let name = engine_name(engine);
        for (label, col) in [
            (
                "bytes default",
                required(column("blob", Kind::Bytes), text("")),
            ),
            (
                "text default on a decimal",
                required(column("price", Kind::Decimal), text("1.5")),
            ),
            (
                "float default on a date",
                required(column("issued", Kind::Date), Value::Float(1.0)),
            ),
        ] {
            let store = env.case("bad", engine).await;
            let err = store
                .declare(
                    "bad",
                    SOURCE,
                    claim("bad", 1, vec![table("asset", vec![col])]),
                )
                .await
                .expect_err(&format!("{name}: {label} must be refused"));
            assert!(
                !store.table_exists("asset").await,
                "{name}: {label}: a refused claim applies no DDL ({err:#})"
            );
        }
    }
}

/// Decision 15: a dynamic claim carries no version of its own, so the ledger
/// numbers it — an unchanged claim keeps its number, a changed one takes the
/// next — and the schema converges exactly as it does for a versioned holder.
#[tokio::test]
async fn a_dynamic_claim_is_numbered_by_the_ledger() {
    let Some(env) = boot().await else { return };
    let field = |extra: Option<Column>| {
        let mut columns = vec![indexed(column("review_status", Kind::Text))];
        columns.extend(extra);
        vec![table("order", columns)]
    };
    for engine in ENGINES {
        let store = env.case("ui-field", engine).await;
        let name = engine_name(engine);

        store
            .declare("ui-field", SOURCE, dynamic_claim("ui-field", field(None)))
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(
            store.ledger_version("ui-field").await,
            Some(1),
            "{name}: first registration is 1"
        );
        assert!(
            store.column_exists("order", "review_status").await,
            "{name}"
        );

        store
            .declare("ui-field", SOURCE, dynamic_claim("ui-field", field(None)))
            .await
            .unwrap();
        assert_eq!(
            store.ledger_version("ui-field").await,
            Some(1),
            "{name}: an unchanged claim keeps its number (the fast path)"
        );

        store
            .declare(
                "ui-field",
                SOURCE,
                dynamic_claim("ui-field", field(Some(column("reviewer", Kind::Text)))),
            )
            .await
            .unwrap();
        assert_eq!(
            store.ledger_version("ui-field").await,
            Some(2),
            "{name}: a changed claim takes the next number"
        );
        assert!(
            store.column_exists("order", "reviewer").await,
            "{name}: and converges"
        );
    }
}

/// A `text` column stays unbounded whatever else is claimed on it, so
/// `unique` on one means uniqueness of the whole value on both engines — not
/// of a prefix, which is what an engine that cannot key unbounded text would
/// give if the index were built naively — and `upsert` keys on that same
/// uniqueness with a long key.
#[tokio::test]
async fn unique_on_text_is_uniqueness_of_the_whole_value() {
    let Some(env) = boot().await else { return };
    let head = "p".repeat(300);
    let first = format!("{head}-one");
    let second = format!("{head}-two");
    for engine in ENGINES {
        let store = env.case("pages", engine).await;
        let name = engine_name(engine);
        store
            .declare(
                "pages",
                SOURCE,
                claim(
                    "pages",
                    1,
                    vec![table(
                        "page",
                        vec![
                            unique(column("slug", Kind::Text)),
                            column("title", Kind::Text),
                        ],
                    )],
                ),
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));

        // Two values that agree on their first 300 characters are two values.
        let ids = store
            .mutate(
                "pages",
                SOURCE,
                vec![
                    insert("page", vec![("slug", text(&first)), ("title", text("a"))]),
                    insert("page", vec![("slug", text(&second)), ("title", text("b"))]),
                ],
            )
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "{name}: two long slugs that differ only past 255 chars must both fit: {e:?}"
                )
            });
        assert_eq!(ids.len(), 2, "{name}");

        // The same value twice is refused, whole-value equality.
        let dup = store
            .mutate(
                "pages",
                SOURCE,
                vec![insert(
                    "page",
                    vec![("slug", text(&first)), ("title", text("c"))],
                )],
            )
            .await;
        assert!(
            dup.is_err(),
            "{name}: a duplicate slug must be refused, got {dup:?}"
        );

        // Upsert keys on the same uniqueness, with a long key, and keeps the id.
        let up = store
            .mutate(
                "pages",
                SOURCE,
                vec![upsert(
                    "page",
                    "slug",
                    vec![("slug", text(&first)), ("title", text("renamed"))],
                )],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: upsert on a long unique text key: {e:?}"));
        assert_eq!(
            up,
            vec![ids[0].clone()],
            "{name}: the existing row was patched, not inserted"
        );
        let page = store
            .query(
                "pages",
                SOURCE,
                filtered(query("page"), compare("slug", CompareOp::Eq, text(&first))),
            )
            .await
            .unwrap();
        let got = rows(&page);
        assert_eq!(got.len(), 1, "{name}");
        assert_eq!(
            field_text(&got[0], "title").as_deref(),
            Some("renamed"),
            "{name}"
        );

        // And `describe` reports the column unique on both engines.
        let d = store.describe("pages", SOURCE).await.unwrap();
        let slug = d.tables[0]
            .columns
            .iter()
            .find(|c| c.name == "slug")
            .unwrap();
        assert!(
            slug.unique,
            "{name}: describe reports the unique the claim asked for"
        );
    }
}

/// A JSON fixture is a mock backend that is a real one (`query_store::seed`):
/// its claim goes through the door, its rows through `mutate`, on every
/// engine; loading it again patches rows by id instead of duplicating them,
/// and a row without an id is inserted fresh each time.
#[tokio::test]
async fn a_json_fixture_seeds_a_source_and_reloads_in_place() {
    let Some(env) = boot().await else { return };
    use meshx_query_store::seed::Fixture;
    let fixture = Fixture::from_json(
        r#"{
          "holder": "urn:meshx:workspace:tasks",
          "tables": [
            { "name": "task",
              "columns": [
                { "name": "title", "kind": "text", "index": true },
                { "name": "list_id", "kind": "text", "index": true, "references": "task_list" },
                { "name": "done", "kind": "boolean", "required": true, "default": false },
                { "name": "meta", "kind": "json" }
              ],
              "rows": [
                { "id": "t1", "title": "Ship it", "list_id": "l1", "done": false, "meta": { "labels": ["urgent"] } },
                { "id": "t2", "title": "Write docs", "list_id": "l1", "done": true },
                { "title": "No id, fresh every load", "list_id": "l1" }
              ] },
            { "name": "task_list",
              "columns": [ { "name": "name", "kind": "text", "index": true } ],
              "rows": [ { "id": "l1", "name": "Inbox" } ] }
          ]
        }"#,
    )
    .unwrap();
    for engine in ENGINES {
        let store = env.case("shell", engine).await;
        let name = engine_name(engine);

        let first = store
            .seed("shell", &fixture)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(
            (first.tables, first.inserted, first.patched),
            (2, 4, 0),
            "{name}"
        );

        let page = store
            .query(
                "shell",
                SOURCE,
                filtered(query("task"), compare("list_id", CompareOp::Eq, text("l1"))),
            )
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 3, "{name}");
        let t1 = store
            .query(
                "shell",
                SOURCE,
                filtered(
                    query("task"),
                    compare("title", CompareOp::Eq, text("Ship it")),
                ),
            )
            .await
            .unwrap();
        let row = &rows(&t1)[0];
        assert_eq!(
            field_text(row, "id").as_deref(),
            Some("t1"),
            "{name}: the fixture's id is the row's"
        );
        assert!(
            matches!(field(row, "meta"), Some(Value::Json(j)) if j.contains("urgent")),
            "{name}"
        );

        // Load again: the two rows with ids are patched, the id-less one is inserted again.
        let again = store.seed("shell", &fixture).await.unwrap();
        assert_eq!((again.inserted, again.patched), (1, 3), "{name}");
        let page = store.query("shell", SOURCE, query("task")).await.unwrap();
        assert_eq!(
            page.rows.len(),
            4,
            "{name}: t1 and t2 were patched, not duplicated"
        );
    }
}

/// `null` written through `mutate` is SQL NULL on every engine, never the
/// empty string: `is-null` finds it, `is-not-null` does not, and reading it
/// back gives `value.null`. (Found by a fixture whose text parts had no name
/// and came back as `""`.)
#[tokio::test]
async fn a_null_value_is_stored_as_null_not_empty() {
    let Some(env) = boot().await else { return };
    for engine in ENGINES {
        let store = env.case("nulls", engine).await;
        let name = engine_name(engine);
        store
            .declare(
                "nulls",
                SOURCE,
                claim(
                    "nulls",
                    1,
                    vec![table(
                        "part",
                        vec![
                            indexed(column("label", Kind::Text)),
                            indexed(column("size", Kind::Integer)),
                        ],
                    )],
                ),
            )
            .await
            .unwrap();
        store
            .mutate(
                "nulls",
                SOURCE,
                vec![
                    insert("part", vec![("label", Value::Null), ("size", Value::Null)]),
                    insert(
                        "part",
                        vec![("label", text("")), ("size", Value::Integer(0))],
                    ),
                    insert(
                        "part",
                        vec![("label", text("named")), ("size", Value::Integer(7))],
                    ),
                ],
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));

        let nulls = store
            .query(
                "nulls",
                SOURCE,
                filtered(query("part"), null_test("label", false, false)),
            )
            .await
            .unwrap();
        assert_eq!(
            nulls.rows.len(),
            1,
            "{name}: exactly one row has a NULL label, not the empty one"
        );
        let row = &rows(&nulls)[0];
        assert!(
            matches!(field(row, "label"), Some(Value::Null)),
            "{name}: reads back as null, got {:?}",
            field(row, "label")
        );
        assert!(
            matches!(field(row, "size"), Some(Value::Null)),
            "{name}: an integer null too, got {:?}",
            field(row, "size")
        );

        let empties = store
            .query(
                "nulls",
                SOURCE,
                filtered(query("part"), compare("label", CompareOp::Eq, text(""))),
            )
            .await
            .unwrap();
        assert_eq!(
            empties.rows.len(),
            1,
            "{name}: the empty string is its own value"
        );
        let present = store
            .query(
                "nulls",
                SOURCE,
                filtered(query("part"), null_test("label", true, false)),
            )
            .await
            .unwrap();
        assert_eq!(
            present.rows.len(),
            2,
            "{name}: is-not-null excludes only the NULL"
        );
    }
}
