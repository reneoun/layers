//! The Storage page and size history, on SQLite always and on PostgreSQL and
//! MySQL when LAYERS_TEST_PG / LAYERS_TEST_MYSQL are set (see integration.rs).

mod common;

use axum::http::StatusCode;
use common::Client;
use layers::config::{ConnConfig, Engine};
use layers::db::{Pool, Scope};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "layers-storage-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn conn_from_env(var: &str, engine: Engine) -> Option<ConnConfig> {
    let v = std::env::var(var).ok()?;
    let (creds, rest) = v.rsplit_once('@')?;
    let (user, password) = creds.split_once(':')?;
    let (hostport, db) = rest.split_once('/')?;
    let (host, port) = hostport.rsplit_once(':')?;
    let mut cfg = ConnConfig::sqlite("t", "/nonexistent");
    cfg.engine = engine;
    cfg.path = None;
    cfg.host = host.into();
    cfg.port = Some(port.parse().ok()?);
    cfg.user = user.into();
    cfg.password = password.into();
    cfg.database = Some(db.into());
    Some(cfg)
}

/// An app whose history lives in `dir`, with or without the machine panel.
async fn client(cfg: &ConnConfig, dir: &TempDir, host_info: bool) -> Client {
    let extras = layers::Extras {
        history: Some(layers::history::Store::new(
            dir.0.join("hist").join("history.sqlite"),
        )),
        sample_every: None,
        host_info,
    };
    let state = layers::AppState::with_extras(
        vec![cfg.clone()],
        None,
        Some(layers::loopback_hosts()),
        extras,
    );
    let mut c = Client::new(layers::app(state));
    c.get("/").await;
    c
}

async fn run(pool: &Pool, db: Option<&str>, sql: &str) {
    let scope = Scope {
        db: db.map(str::to_string),
        ..Scope::default()
    };
    let out = pool.script(&scope, sql.into(), 10).await;
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

/// The growth story every engine must tell: no history, a snapshot, more
/// rows, a second snapshot, and the table shows up as growing.
async fn growth(c: &mut Client, page: &str, dir: &TempDir, grow: impl AsyncFnOnce(), table: &str) {
    let r = c.get(page).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("No size history yet"), "{}", r.body);
    assert!(r.body.contains("Record a snapshot now"));
    let hist = dir.0.join("hist").join("history.sqlite");
    assert!(!hist.exists(), "reading the page creates no file");

    let snap = format!("{}/snapshot", page.split('?').next().unwrap());
    // CSRF is required.
    let r = c.post(&snap, &[], false).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(!hist.exists());

    let r = c.post(&snap, &[], true).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = c.get(page).await;
    assert!(r.body.contains("Snapshot recorded"), "{}", r.body);
    assert!(r.body.contains("One snapshot so far"), "{}", r.body);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&hist), 0o600, "history file mode");
    assert_eq!(mode(hist.parent().unwrap()), 0o700, "history folder mode");

    grow().await;
    let r = c.post(&snap, &[], true).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = c.get(page).await;
    assert!(r.body.contains("class=\"linechart\""), "{}", r.body);
    assert!(r.body.contains("2 snapshots"), "{}", r.body);
    assert!(r.body.contains("Fastest growing tables"), "{}", r.body);
    let growing = r.body.split("Fastest growing tables").nth(1).unwrap();
    assert!(
        growing.contains(&format!(">{table}<")),
        "{table} grew: {growing}"
    );
    assert!(
        r.body.contains("A projection appears once"),
        "two points draw no projection"
    );

    // Snapshots hold names and sizes only: no row values in the file.
    let raw = std::fs::read(&hist).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("secret-row-value"));
}

#[tokio::test]
async fn sqlite_storage_and_history() {
    let dir = TempDir::new();
    let path = dir.0.join("app.db");
    let mut cfg = ConnConfig::sqlite("t", &path);
    cfg.create = true;
    let pool = Pool::new(&cfg, None);
    run(
        &pool,
        None,
        "CREATE TABLE people (id INTEGER PRIMARY KEY, note TEXT); CREATE INDEX people_note ON people (note);
         CREATE TABLE \"<b>odd\" (id INTEGER PRIMARY KEY);
         INSERT INTO people (note) VALUES ('secret-row-value');",
    )
    .await;
    let mut c = client(&cfg, &dir, false).await;
    let page = "/s/t/main";

    let r = c.get(page).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for want in [
        "Volume now",
        "File size",
        "Largest tables",
        "Free space",
        "pages free",
        "Page size",
        "Database server",
        "SQLite 3.",
    ] {
        assert!(r.body.contains(want), "{want}: {}", r.body);
    }
    assert!(
        r.body.contains(r#"href="/c/t/main/main/people/data""#),
        "bars link to the table"
    );
    assert!(
        r.body.contains("&lt;b&gt;odd") && !r.body.contains("<b>odd"),
        "names are escaped"
    );
    assert!(
        !r.body.contains("Size per database"),
        "one file, one database"
    );
    assert!(
        !r.body.contains("This machine"),
        "machine panel is off here"
    );
    // Counted rows on a small file are exact, not "estimated".
    let top = r.body.split("Largest tables").nth(1).unwrap();
    assert!(
        !top.split("</table>").next().unwrap().contains("estimated"),
        "{top}"
    );

    // Side panel and table list link to the page.
    let r = c.get("/c/t/main/main").await;
    assert!(
        r.body.matches(r#"href="/s/t/main""#).count() >= 2,
        "{}",
        r.body
    );

    let pool2 = pool.clone();
    growth(
        &mut c,
        page,
        &dir,
        async move || {
            run(
                &pool2,
                None,
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
                INSERT INTO people (note) SELECT printf('%0200d', i) FROM n;",
            )
            .await
        },
        "people",
    )
    .await;

    // With the machine panel on: OS, memory, disks, and the file's disk.
    let dir2 = TempDir::new();
    let mut c = client(&cfg, &dir2, true).await;
    let r = c.get(page).await;
    assert!(
        r.body.contains("This machine") && r.body.contains("Memory"),
        "{}",
        r.body
    );
    assert!(r.body.contains("Disk holding the file"), "{}", r.body);
}

#[tokio::test]
async fn session_connections_have_no_history() {
    let dir = TempDir::new();
    let cfg = ConnConfig::sqlite("t", dir.0.join("x.db"));
    let mut c = client(&cfg, &dir, false).await;
    let r = c.post("/s/~nope/main/snapshot", &[], true).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = c.get("/s/missing/main").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn postgres_storage() {
    let Some(cfg) = conn_from_env("LAYERS_TEST_PG", Engine::Postgres) else {
        eprintln!("LAYERS_TEST_PG not set; skipping");
        return;
    };
    let db = cfg.database.clone().unwrap();
    let pool = Pool::new(&cfg, Some(&db));
    run(
        &pool,
        None,
        "DROP SCHEMA IF EXISTS st_growth CASCADE; CREATE SCHEMA st_growth;
         CREATE TABLE st_growth.events (id serial PRIMARY KEY, body text);
         INSERT INTO st_growth.events (body) VALUES ('secret-row-value');",
    )
    .await;
    let dir = TempDir::new();
    let mut c = client(&cfg, &dir, false).await;
    let page = format!("/s/t/{db}?schema=st_growth");
    let r = c.get(&page).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for want in [
        "Database size",
        "TOAST",
        "Size per database",
        "Reclaimable (estimate)",
        "Server disk free: unknown",
        "PostgreSQL",
    ] {
        assert!(r.body.contains(want), "{want}: {}", r.body);
    }
    assert!(
        r.body
            .contains(&format!("href=\"/c/t/{db}/st_growth/events/data\"")),
        "{}",
        r.body
    );
    let pool2 = pool.clone();
    growth(
        &mut c,
        &page,
        &dir,
        async move || {
            run(&pool2, None, "INSERT INTO st_growth.events (body) SELECT repeat('x', 300) FROM generate_series(1, 5000); ANALYZE st_growth.events;").await
        },
        "events",
    )
    .await;
    run(&pool, None, "DROP SCHEMA st_growth CASCADE").await;
}

/// A login without superuser rights, and one system view it may not read:
/// the page still loads and marks what is missing.
#[tokio::test]
async fn postgres_limited_user() {
    let Some(admin) = conn_from_env("LAYERS_TEST_PG", Engine::Postgres) else {
        eprintln!("LAYERS_TEST_PG not set; skipping");
        return;
    };
    let db = admin.database.clone().unwrap();
    let apool = Pool::new(&admin, Some(&db));
    run(
        &apool,
        None,
        "DROP ROLE IF EXISTS layers_limited; CREATE ROLE layers_limited LOGIN PASSWORD 'limited-pw';
         REVOKE SELECT ON pg_catalog.pg_stat_all_tables FROM PUBLIC;",
    )
    .await;
    let mut cfg = admin.clone();
    cfg.user = "layers_limited".into();
    cfg.password = "limited-pw".into();
    let dir = TempDir::new();
    let mut c = client(&cfg, &dir, false).await;
    let r = c.get(&format!("/s/t/{db}")).await;
    run(
        &apool,
        None,
        "GRANT SELECT ON pg_catalog.pg_stat_all_tables TO PUBLIC",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        r.body.contains("Not available (permission)"),
        "volume panel: {}",
        r.body
    );
    assert!(
        r.body.contains("not available (permission)"),
        "data directory: {}",
        r.body
    );
    assert!(r.body.contains("Database server") && r.body.contains("PostgreSQL"));
    drop(c);
    // The role may still hold a pooled connection; ignore a failed drop.
    let _ = apool
        .script(
            &Scope::default(),
            "DROP ROLE IF EXISTS layers_limited".into(),
            1,
        )
        .await;
}

#[tokio::test]
async fn mysql_storage() {
    let Some(cfg) = conn_from_env("LAYERS_TEST_MYSQL", Engine::Mysql) else {
        eprintln!("LAYERS_TEST_MYSQL not set; skipping");
        return;
    };
    let db = cfg.database.clone().unwrap();
    let pool = Pool::new(&cfg, Some(&db));
    run(
        &pool,
        Some(&db),
        "DROP TABLE IF EXISTS st_events; CREATE TABLE st_events (id int AUTO_INCREMENT PRIMARY KEY, body text);
         INSERT INTO st_events (body) VALUES ('secret-row-value'); ANALYZE TABLE st_events;",
    )
    .await;
    let dir = TempDir::new();
    let mut c = client(&cfg, &dir, false).await;
    let page = format!("/s/t/{db}");
    let r = c.get(&page).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    for want in [
        "Schema size",
        "Size per schema (database)",
        "DATA_FREE",
        "Server disk free: unknown",
        "Data directory",
    ] {
        assert!(r.body.contains(want), "{want}: {}", r.body);
    }
    assert!(!r.body.contains(">TOAST<"), "no TOAST on MySQL");
    let pool2 = pool.clone();
    let db2 = db.clone();
    growth(
        &mut c,
        &page,
        &dir,
        async move || {
            run(
                &pool2,
                Some(&db2),
                "INSERT INTO st_events (body) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) \
                 SELECT REPEAT('x', 3000) FROM n; ANALYZE TABLE st_events;",
            )
            .await
        },
        "st_events",
    )
    .await;
    run(&pool, Some(&db), "DROP TABLE st_events").await;
}
