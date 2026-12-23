//! End-to-end tests against a throwaway SQLite file. They need no server, so
//! they always run.

mod common;

use axum::http::StatusCode;
use common::{Client, app_for};
use layers::config::ConnConfig;
use layers::db::{Pool, Scope};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A private temporary directory, removed afterwards.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "layers-sqlite-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SEED: &str = r#"
CREATE TABLE people (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    qty INTEGER,
    score REAL,
    note TEXT,
    data BLOB
);
CREATE INDEX people_name_idx ON people (name);
INSERT INTO people (name, qty, score, note, data) VALUES
    ('alpha', 1, 1.5, NULL, NULL),
    ('O''Neil <b>', 2, 2.25, 'line1
line2', X'DEADBEEF'),
    ('zulu_%', NULL, NULL, 'x', NULL),
    ('50% off', 4, 0.5, 'back\slash', NULL);
CREATE TABLE "we""ird" (k TEXT PRIMARY KEY, v INTEGER);
INSERT INTO "we""ird" VALUES ('a', 1);
CREATE TABLE nopk (v INTEGER, label TEXT);
INSERT INTO nopk VALUES (7, 'seven'), (8, 'eight'), (9, 'nine');
CREATE TABLE pair (a INTEGER NOT NULL, b TEXT NOT NULL, v INTEGER, PRIMARY KEY (b, a));
INSERT INTO pair VALUES (1,'x',1), (1,'y',2), (2,'x',3), (3,'z',4);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    person_id INTEGER NOT NULL REFERENCES people,
    total REAL
);
INSERT INTO orders VALUES (1, 1, 9.99), (2, 2, 20);
CREATE TABLE counted (id INTEGER PRIMARY KEY AUTOINCREMENT, n INTEGER);
CREATE VIEW people_names AS SELECT id, name FROM people;
CREATE TRIGGER orders_ai AFTER INSERT ON orders BEGIN SELECT 1; END;
"#;

async fn open(path: &Path, create: bool, read_only: bool) -> (ConnConfig, Pool) {
    let mut cfg = ConnConfig::sqlite("t", path);
    cfg.create = create;
    cfg.read_only = read_only;
    let pool = Pool::new(&cfg, None);
    (cfg, pool)
}

async fn run(pool: &Pool, sql: &str) {
    let out = pool.script(&Scope::default(), sql.into(), 10).await;
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

async fn scalar(pool: &Pool, sql: &str) -> Option<String> {
    let q = format!("SELECT CAST(({sql}) AS TEXT)");
    pool.rows(q, vec![]).await.unwrap()[0][0].clone()
}

/// A seeded database file and a client for it.
async fn fixture(dir: &TempDir) -> (Client, Pool) {
    let path = dir.file("app.db");
    let (cfg, pool) = open(&path, true, false).await;
    run(&pool, SEED).await;
    let mut c = Client::new(app_for(&cfg, None));
    c.get("/").await;
    (c, pool)
}

const BASE: &str = "/c/t/main/main";

#[tokio::test]
async fn browse_structure_and_data() {
    let dir = TempDir::new();
    let (mut c, _pool) = fixture(&dir).await;

    // The connection opens straight at the one database.
    let r = c.get("/c/t").await;
    assert_eq!(r.location.as_deref(), Some(BASE));
    let r = c.get("/c/t/main").await;
    assert_eq!(r.location.as_deref(), Some(BASE));

    // Tables and views; SQLite's own tables stay out.
    let r = c.get(BASE).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for name in ["people", "nopk", "pair", "orders", "people_names"] {
        assert!(r.body.contains(&format!("data-name=\"{name}\"")), "{name}");
    }
    assert!(!r.body.contains("data-name=\"sqlite_"), "{}", r.body);
    // Each table row has a star toggle and room for Starred and Recently visited.
    assert!(r.body.contains(r#"<div id="side-pins">"#), "{}", r.body);
    assert!(
        r.body
            .contains(r#"data-star="people" aria-pressed="false" aria-label="Star people""#)
    );
    assert!(r.body.contains("orders_ai"), "triggers are listed");
    let r = c.get(&format!("{BASE}/people/data")).await;
    assert!(
        r.body.contains(r#"class="star big" data-star="people""#),
        "{}",
        r.body
    );

    // Structure: keys, types, indexes, foreign keys.
    let r = c.get(&format!("{BASE}/people")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("people_name_idx"), "{}", r.body);
    assert!(r.body.contains("auto_increment (rowid alias)"));
    let r = c.get(&format!("{BASE}/orders")).await;
    assert!(
        r.body.contains("people") && r.body.contains("(id)"),
        "{}",
        r.body
    );
    assert!(r.body.contains("class=\"badge fk\""), "{}", r.body);
    let r = c.get(&format!("{BASE}/nopk")).await;
    assert!(r.body.contains("hidden"), "rowid is explained: {}", r.body);

    // Data: numbers as text, NULL, a blob as hex.
    let r = c.get(&format!("{BASE}/people/data")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("0xdeadbeef"), "{}", r.body);
    assert!(r.body.contains("2.25"));
    assert!(r.body.contains("<td class=\"null\">NULL</td>"));
    assert!(r.body.contains("1–4 of 4 rows"), "{}", r.body);
    assert!(r.body.contains("O'Neil &lt;b&gt;"), "escaped: {}", r.body);

    // The query behind the grid is plain SQLite SQL.
    assert!(
        r.body
            .contains("SELECT * FROM &quot;main&quot;.&quot;people&quot;"),
        "{}",
        r.body
    );

    // Sort, filter and paging rewrite the SQL.
    let r = c
        .get(&format!("{BASE}/people/data?sort=name&dir=desc&limit=2"))
        .await;
    assert!(
        r.body
            .contains("ORDER BY &quot;name&quot; DESC, &quot;id&quot;")
    );
    assert!(r.body.contains("LIMIT 2"));
    assert!(r.body.contains("1–2 of 4 rows"));
    let r = c.get(&format!("{BASE}/people/data?limit=2&page=2")).await;
    assert!(r.body.contains("3–4 of 4 rows"), "{}", r.body);
    assert!(r.body.contains("LIMIT 2 OFFSET 2"));

    // "contains" matches % and _ and \ literally.
    for (needle, expect) in [("%25", 2), ("_", 1), ("%5C", 1), ("ALPHA", 1), ("zzz", 0)] {
        let r = c
            .get(&format!("{BASE}/people/data?fc=&fo=contains&fv={needle}"))
            .await;
        let want = if expect == 0 {
            "No rows match".to_string()
        } else {
            format!("1–{expect} of {expect} row")
        };
        assert!(r.body.contains(&want), "{needle}: {}", r.body);
    }
    let r = c
        .get(&format!("{BASE}/people/data?fc=qty&fo=gt&fv=1"))
        .await;
    assert!(
        r.body.contains("of 2 rows"),
        "numeric comparison: {}",
        r.body
    );
    let r = c.get(&format!("{BASE}/people/data?fc=note&fo=null")).await;
    assert!(r.body.contains("of 1 row"), "{}", r.body);

    // An identifier with a quote character in it.
    let r = c.get(&format!("{BASE}/we%22ird/data")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("of 1 row ·"));

    // A view can be browsed but its rows cannot be edited.
    let r = c.get(&format!("{BASE}/people_names/data")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("alpha"));
    assert!(!r.body.contains("/edit?k="), "{}", r.body);
    let r = c.get(&format!("{BASE}/missing/data")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn edit_insert_delete_by_primary_key() {
    let dir = TempDir::new();
    let (mut c, pool) = fixture(&dir).await;
    let t = format!("{BASE}/people");

    let r = c.get(&format!("{t}/data")).await;
    assert!(
        r.body.contains(r#"data-key="[&quot;1&quot;]""#),
        "{}",
        r.body
    );
    let r = c.get(&format!("{t}/edit?k=2")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("Edit row") && r.body.contains("Binary column"),
        "{}",
        r.body
    );

    // Only changed fields are written: the blob keeps its bytes.
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("k", "2"),
                ("m.1", "value"),
                ("v.1", "Neil's"),
                ("o.1", "O%27Neil%20%3Cb%3E"),
                ("m.2", "value"),
                ("v.2", "20"),
                ("o.2", "2"),
                ("m.3", "null"),
                ("v.3", ""),
                ("o.3", "2.25"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT name FROM people WHERE id = 2").await,
        Some("Neil's".into())
    );
    // Text bound into an INTEGER column keeps its column affinity.
    assert_eq!(
        scalar(&pool, "SELECT typeof(qty) FROM people WHERE id = 2").await,
        Some("integer".into())
    );
    assert_eq!(
        scalar(&pool, "SELECT score FROM people WHERE id = 2").await,
        None
    );
    assert_eq!(
        scalar(&pool, "SELECT hex(data) FROM people WHERE id = 2").await,
        Some("DEADBEEF".into())
    );

    // A constraint error is shown and nothing changes.
    let r = c
        .post(
            &format!("{t}/save"),
            &[("k", "1"), ("m.1", "null"), ("v.1", ""), ("o.1", "alpha")],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(r.body.contains("NOT NULL"), "{}", r.body);

    // Insert, letting the rowid alias pick the number.
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("_new", "1"),
                ("m.0", "default"),
                ("m.1", "value"),
                ("v.1", "inserted"),
                ("m.2", "value"),
                ("v.2", "42"),
                ("m.3", "default"),
                ("m.4", "null"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT id FROM people WHERE name = 'inserted'").await,
        Some("5".into())
    );

    // Delete asks first, then deletes exactly that row.
    let del = format!("{t}/rows/delete");
    let r = c.post(&del, &[("row", r#"["5"]"#)], true).await;
    assert!(r.body.contains("Delete 1 row from people?"), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("5".into())
    );
    let r = c
        .post(&del, &[("row", r#"["5"]"#), ("confirmed", "1")], true)
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("4".into())
    );

    // A missing row rolls the whole selection back.
    let r = c
        .post(
            &del,
            &[
                ("row", r#"["1"]"#),
                ("row", r#"["99"]"#),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Nothing was changed"));
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("4".into())
    );

    // Every row that matches a filter, only if that is still the same count.
    let all = |n| {
        [
            ("all", "1"),
            ("ret", "fc=name&fo=eq&fv=zulu_%25"),
            ("expect", n),
            ("confirmed", "1"),
        ]
    };
    let r = c.post(&del, &all("2"), true).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let r = c.post(&del, &all("1"), true).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("3".into())
    );

    // CSRF is required.
    let r = c
        .post(&del, &[("row", r#"["1"]"#), ("confirmed", "1")], false)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn composite_keys_and_rowid_tables() {
    let dir = TempDir::new();
    let (mut c, pool) = fixture(&dir).await;

    // Keys follow the key's column order, not the table's.
    let pair = format!("{BASE}/pair");
    let r = c.get(&format!("{pair}/data")).await;
    assert!(
        r.body
            .contains(r#"data-key="[&quot;x&quot;,&quot;1&quot;]""#),
        "{}",
        r.body
    );
    let r = c
        .post(
            &format!("{pair}/rows/delete"),
            &[
                ("row", r#"["x","1"]"#),
                ("row", r#"["y","1"]"#),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM pair").await,
        Some("2".into())
    );

    // No primary key: rows are addressed by rowid, and the grid says so.
    let nopk = format!("{BASE}/nopk");
    let r = c.get(&format!("{nopk}/data")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.body.contains("SELECT &quot;rowid&quot;, * FROM"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains(r#"data-key="[&quot;2&quot;]""#),
        "{}",
        r.body
    );
    let r = c.get(&format!("{nopk}/edit?k=2")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("eight"), "{}", r.body);
    let r = c
        .post(
            &format!("{nopk}/save"),
            &[
                ("k", "2"),
                ("m.1", "value"),
                ("v.1", "EIGHT"),
                ("o.1", "eight"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT label FROM nopk WHERE v = 8").await,
        Some("EIGHT".into())
    );
    let r = c
        .post(
            &format!("{nopk}/rows/delete"),
            &[("row", r#"["1"]"#), ("confirmed", "1")],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM nopk").await,
        Some("2".into())
    );
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM nopk WHERE v = 7").await,
        Some("0".into())
    );

    // The table export does not include the hidden key.
    let r = c.get(&format!("{nopk}/export.csv")).await;
    assert_eq!(r.body, "v,label\n8,EIGHT\n9,nine\n", "{}", r.body);

    // A column called rowid hides the first name, so another one is used.
    run(
        &pool,
        "CREATE TABLE odd (rowid TEXT, x INTEGER); INSERT INTO odd VALUES ('r', 1)",
    )
    .await;
    let r = c.get(&format!("{BASE}/odd/data")).await;
    assert!(
        r.body.contains("SELECT &quot;_rowid_&quot;, * FROM"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn sql_console_mapping_and_export() {
    let dir = TempDir::new();
    let (mut c, pool) = fixture(&dir).await;
    let q = "/q/t/main";
    c.get(q).await;

    let r = c
        .post(
            q,
            &[("sql", "SELECT name AS who FROM people ORDER BY id; UPDATE people SET qty = 9 WHERE id = 1")],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("data-col=\"who\">who</th>"), "{}", r.body);
    assert!(r.body.contains("1 rows affected"), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT qty FROM people WHERE id = 1").await,
        Some("9".into())
    );

    // Read-only refuses writes, and does not leak into the next run.
    let r = c
        .post(
            q,
            &[
                ("sql", "UPDATE people SET qty = 0 WHERE id = 1"),
                ("read_only", "1"),
            ],
            true,
        )
        .await;
    assert!(r.body.contains("class=\"error\""), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT qty FROM people WHERE id = 1").await,
        Some("9".into())
    );
    let r = c
        .post(
            q,
            &[("sql", "UPDATE people SET qty = 8 WHERE id = 1")],
            true,
        )
        .await;
    assert!(!r.body.contains("class=\"error\""), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT qty FROM people WHERE id = 1").await,
        Some("8".into())
    );

    // Errors are shown; EXPLAIN gives the query plan.
    let r = c.post(q, &[("sql", "SELECT * FROM nope")], true).await;
    assert!(r.body.contains("no such table"), "{}", r.body);
    let r = c
        .post(
            q,
            &[
                ("sql", "SELECT * FROM people WHERE id = 1"),
                ("explain", "1"),
            ],
            true,
        )
        .await;
    assert!(r.body.contains("SEARCH"), "{}", r.body);

    // Rows of a plain SELECT can be edited; anything else cannot.
    let r = c
        .post(
            q,
            &[("sql", "select name, id from People where qty > 0")],
            true,
        )
        .await;
    assert!(
        r.body.contains("data-base=\"/c/t/main/main/people\""),
        "{}",
        r.body
    );
    assert!(r.body.contains("data-key="));
    for (sql, why) in [
        ("SELECT name FROM people", "key column id"),
        (
            "SELECT p.id FROM people p JOIN orders o ON o.person_id = p.id",
            "joins",
        ),
        ("SELECT id, name FROM people_names", "through a view"),
        (
            "SELECT id + 0 AS id FROM people",
            "no column comes straight",
        ),
    ] {
        let r = c.post(q, &[("sql", sql)], true).await;
        assert!(r.body.contains("data-reason="), "{sql}");
        assert!(r.body.contains(why), "{sql}: {}", r.body);
        assert!(!r.body.contains("data-key="), "{sql}");
    }
    // Through the hidden rowid.
    let r = c
        .post(q, &[("sql", "SELECT rowid, label FROM nopk")], true)
        .await;
    assert!(r.body.contains("data-key="), "{}", r.body);
    assert!(
        r.body.contains("data-base=\"/c/t/main/main/nopk\""),
        "{}",
        r.body
    );
    let r = c.post(q, &[("sql", "SELECT label FROM nopk")], true).await;
    assert!(!r.body.contains("data-key="), "{}", r.body);

    // CSV export of a query and of picked rows. Blobs are hex, NULL is empty.
    let r = c
        .post(
            &format!("{q}/export.csv"),
            &[(
                "sql",
                "SELECT id, note, data FROM people WHERE id IN (2, 3) ORDER BY id",
            )],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.body, "id,note,data\n2,\"line1\nline2\",0xdeadbeef\n3,x,\n",
        "{}",
        r.body
    );
    let r = c
        .post(
            &format!("{BASE}/people/rows/export.csv"),
            &[("row", r#"["3"]"#), ("row", r#"["1"]"#)],
            true,
        )
        .await;
    assert!(
        r.body.starts_with("id,name,qty,score,note,data\n1,alpha,"),
        "{}",
        r.body
    );
    assert_eq!(r.body.lines().count(), 3, "{}", r.body);
    let r = c
        .get(&format!(
            "{BASE}/people/export.csv?fc=name&fo=eq&fv=zulu_%25"
        ))
        .await;
    assert_eq!(
        r.body, "id,name,qty,score,note,data\n3,zulu_%,,,x,\n",
        "{}",
        r.body
    );
}

#[tokio::test]
async fn table_actions() {
    let dir = TempDir::new();
    let (mut c, pool) = fixture(&dir).await;
    let url = "/t/t/main/main";
    c.get(BASE).await;

    // Maintenance runs; the destructive actions ask first.
    let r = c
        .post(
            url,
            &[
                ("action", "analyze"),
                ("table", "people"),
                ("table", "orders"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = c
        .post(url, &[("action", "truncate"), ("table", "orders")], true)
        .await;
    assert!(r.body.contains("Empty 1 table?"), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM orders").await,
        Some("2".into())
    );
    let r = c
        .post(
            url,
            &[
                ("action", "truncate"),
                ("table", "orders"),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM orders").await,
        Some("0".into())
    );

    // Views are not emptied, and a drop takes views first.
    let r = c
        .post(
            url,
            &[
                ("action", "truncate"),
                ("table", "people_names"),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = c
        .post(
            url,
            &[
                ("action", "drop"),
                ("table", "people_names"),
                ("table", "orders"),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(
            &pool,
            "SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('people_names', 'orders')"
        )
        .await,
        Some("0".into())
    );
    // A made-up name never reaches the SQL.
    let r = c
        .post(
            url,
            &[
                ("action", "drop"),
                ("table", "x\"; DROP TABLE people; --"),
                ("confirmed", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("4".into())
    );
}

#[tokio::test]
async fn read_only_connection() {
    let dir = TempDir::new();
    let path = dir.file("ro.db");
    let (_, rw) = open(&path, true, false).await;
    run(&rw, SEED).await;
    let before = std::fs::read(&path).unwrap();

    let (cfg, pool) = open(&path, false, true).await;
    let mut c = Client::new(app_for(&cfg, None));
    c.get("/").await;
    let t = format!("{BASE}/people");

    // Reading works and the page says it is read-only.
    let r = c.get(&format!("{t}/data")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("read-only"), "{}", r.body);
    assert!(r.body.contains("alpha"));

    // Every way of writing is refused, with a message that says why.
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("k", "1"),
                ("m.1", "value"),
                ("v.1", "changed"),
                ("o.1", "alpha"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert!(r.body.contains("read-only"), "{}", r.body);
    let r = c
        .post(
            &format!("{t}/rows/delete"),
            &[("row", r#"["1"]"#), ("confirmed", "1")],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let r = c
        .post("/q/t/main", &[("sql", "DELETE FROM people")], true)
        .await;
    assert!(r.body.contains("class=\"error\""), "{}", r.body);
    let r = c
        .post(
            "/q/t/main",
            &[(
                "sql",
                "ATTACH DATABASE ':memory:' AS m; CREATE TABLE m.x (a); CREATE TABLE y (a)",
            )],
            true,
        )
        .await;
    assert!(
        r.body.contains("readonly") || r.body.contains("read-only"),
        "{}",
        r.body
    );
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM people").await,
        Some("4".into())
    );
    drop(pool);
    drop(rw);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is untouched"
    );
}

#[tokio::test]
async fn files_are_not_created_by_accident() {
    let dir = TempDir::new();
    let missing = dir.file("typo.db");

    // The config parser refuses a path that does not exist...
    let text = format!(
        "[[connection]]\nname = 'a'\nengine = 'sqlite'\npath = '{}'\n",
        missing.display()
    );
    let e = layers::config::parse(&text).unwrap_err();
    assert!(
        e.contains("does not exist") && e.contains("create = true"),
        "{e}"
    );
    assert!(!missing.exists());

    // ...and a pool built by hand does not create it either.
    let (cfg, pool) = open(&missing, false, false).await;
    let e = pool.rows("SELECT 1", vec![]).await.unwrap_err();
    assert!(e.contains("unable to open"), "{e}");
    assert!(!missing.exists());

    // With create = true it is made, and opens afterwards without it.
    let text = format!("{text}create = true\n");
    let conns = layers::config::parse(&text).unwrap();
    let pool = Pool::new(&conns[0], None);
    pool.rows("SELECT 1", vec![]).await.unwrap();
    assert!(missing.exists());
    drop((cfg, pool));
    let text = format!(
        "[[connection]]\nname = 'a'\nengine = 'sqlite'\npath = '{}'\n",
        missing.display()
    );
    assert!(layers::config::parse(&text).is_ok());
}

#[tokio::test]
async fn manual_connection_form_does_not_open_files() {
    let dir = TempDir::new();
    let (mut c, _pool) = fixture(&dir).await;
    let r = c
        .post(
            "/connect",
            &[
                ("engine", "sqlite"),
                ("host", "x"),
                ("user", "x"),
                ("database", "/etc/passwd"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("config file"), "{}", r.body);
    let r = c.get("/").await;
    assert!(
        r.body.contains(&dir.file("app.db").display().to_string()),
        "home lists the file"
    );
}

#[tokio::test]
async fn connect_panel_is_not_offered() {
    let dir = TempDir::new();
    let (mut c, _pool) = fixture(&dir).await;
    let r = c.get(&format!("{BASE}/people/data")).await;
    assert!(
        !r.body.contains("id=\"connect\""),
        "a file has no host or password"
    );
    assert!(!r.body.contains("connect-open"));
}
