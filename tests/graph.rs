//! The relation graph, on SQLite always and on PostgreSQL and MySQL when
//! LAYERS_TEST_PG / LAYERS_TEST_MYSQL are set (see integration.rs).

mod common;

use axum::http::StatusCode;
use common::{Client, app_for};
use layers::config::{ConnConfig, Engine};
use layers::db::{Pool, Scope};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn conn_from_env(var: &str, engine: Engine) -> Option<ConnConfig> {
    let Ok(v) = std::env::var(var) else {
        eprintln!("{var} not set; skipping");
        return None;
    };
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

async fn run(pool: &Pool, db: Option<&str>, sql: &str) {
    let scope = Scope {
        db: db.map(str::to_string),
        ..Scope::default()
    };
    let out = pool.script(&scope, sql.into(), 10).await;
    assert!(out.error.is_none(), "{:?}", out.error);
}

/// The labels of the drawn lines, in order.
fn lines(body: &str) -> Vec<String> {
    body.split("data-tip=\"")
        .skip(1)
        .map(|s| s.split('"').next().unwrap().to_string())
        .collect()
}

/// The keys of the drawn boxes, sorted.
fn boxes(body: &str) -> Vec<String> {
    let mut out: Vec<String> = body
        .split("data-box=\"")
        .skip(1)
        .map(|s| {
            let s = s.split_once("data-key=\"").unwrap().1;
            s.split('"').next().unwrap().to_string()
        })
        .collect();
    out.sort();
    out
}

async fn page(c: &mut Client, uri: &str) -> String {
    let r = c.get(uri).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
    let csp = r.header("content-security-policy").unwrap();
    assert!(!csp.contains("unsafe"), "{csp}");
    assert!(!r.body.contains(" style=\""), "{uri}: inline style");
    r.body
}

/// The same tables for each engine, with one row that must never show up.
const SHOP: &str = "
CREATE TABLE gr_people (id int PRIMARY KEY, boss_id int, FOREIGN KEY (boss_id) REFERENCES gr_people (id));
CREATE TABLE gr_orders (id int PRIMARY KEY, buyer int, payer int, body varchar(40),
  FOREIGN KEY (buyer) REFERENCES gr_people (id), FOREIGN KEY (payer) REFERENCES gr_people (id));
CREATE TABLE gr_lines (order_id int, line int, PRIMARY KEY (order_id, line),
  FOREIGN KEY (order_id) REFERENCES gr_orders (id));
CREATE TABLE gr_returns (id int PRIMARY KEY, o int, l int,
  FOREIGN KEY (o, l) REFERENCES gr_lines (order_id, line));
CREATE TABLE gr_hints (id int PRIMARY KEY, gr_order_id int);
INSERT INTO gr_people VALUES (1, NULL);
INSERT INTO gr_orders VALUES (1, 1, 1, 'secret-row-value');
";

/// What every engine must show for SHOP. `base` ends with `?` or `&`.
async fn shop(c: &mut Client, base: &str, s: &str) {
    let key = |t: &str| format!("{s}.{t}");
    let b = page(c, &format!("{base}table=gr_orders")).await;
    assert_eq!(
        boxes(&b),
        [key("gr_lines"), key("gr_orders"), key("gr_people")]
    );
    let mut found = lines(&b);
    found.sort();
    assert_eq!(
        found,
        [
            "gr_lines.order_id → gr_orders.id",
            "gr_orders.buyer → gr_people.id",
            "gr_orders.payer → gr_people.id",
            "gr_people.boss_id → gr_people.id",
        ]
    );
    assert!(b.contains("3 tables and 4 foreign keys drawn."), "{b}");
    assert!(b.contains("1 more table is connected at a greater depth."));
    assert!(b.contains("<b>1</b> of 2"));
    assert!(!b.contains("secret-row-value"));

    let b = page(c, &format!("{base}table=gr_orders&depth=2")).await;
    assert_eq!(boxes(&b).len(), 4);
    let composite = "gr_returns (o, l) → gr_lines (order_id, line)".to_string();
    assert!(lines(&b).contains(&composite), "{:?}", lines(&b));
    let b = page(c, &format!("{base}table=gr_orders&x={s}.gr_lines")).await;
    assert!(boxes(&b).contains(&key("gr_returns")));
    assert!(b.contains(">Collapse<"));

    // Guesses are off by default and never counted as foreign keys.
    let b = page(c, &format!("{base}table=gr_hints")).await;
    assert!(b.contains("has no foreign keys") && b.contains("Show guessed links"));
    assert!(lines(&b).is_empty());
    let b = page(c, &format!("{base}table=gr_hints&guess=1")).await;
    assert_eq!(lines(&b), ["gr_hints.gr_order_id → gr_orders.id (guess)"]);
    assert!(b.contains("0 foreign keys drawn, plus 1 guessed link."));

    // The whole schema.
    let b = page(c, base).await;
    let alone = b.split_once("id=\"graph-alone\"").unwrap().1;
    assert!(alone.contains("gr_hints"));
    assert!(!boxes(&b).contains(&key("gr_hints")));

    let r = c.get(&format!("{base}table=nope")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = c.get(&format!("{base}table=gr_orders&svg=1")).await;
    assert_eq!(r.header("content-type"), Some("image/svg+xml"));
    assert!(
        r.header("content-disposition")
            .unwrap()
            .contains("gr-orders-graph.svg")
    );
    assert!(r.body.contains("gr_people") && r.body.trim_end().ends_with("</svg>"));
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn sqlite_graph() {
    let name = format!("layers-graph-test-{}.db", std::process::id());
    let file = TempFile(std::env::temp_dir().join(name));
    let _ = std::fs::remove_file(&file.0);
    std::fs::write(&file.0, b"").unwrap();
    let cfg = ConnConfig::sqlite("t", file.0.to_str().unwrap());
    let pool = Pool::new(&cfg, None);
    run(&pool, None, SHOP).await;
    let mut c = Client::new(app_for(&cfg, None));
    shop(&mut c, "/g/t/main?", "main").await;

    // What only SQLite allows: a key without a column list, a key to a table
    // that does not exist, another case, and a view that no longer works.
    run(
        &pool,
        None,
        "CREATE TABLE short (id INTEGER PRIMARY KEY, p int REFERENCES GR_People);
         CREATE TABLE lost (id INTEGER PRIMARY KEY, g int REFERENCES gone (id));
         CREATE TABLE base (id int); CREATE VIEW broken AS SELECT id FROM base; DROP TABLE base;",
    )
    .await;
    let b = page(&mut c, "/g/t/main?table=short").await;
    assert!(lines(&b).contains(&"short.p → gr_people.id".to_string()));
    let b = page(&mut c, "/g/t/main?table=lost").await;
    assert!(b.contains("not found") && b.contains("does not exist or is not visible"));
    let b = page(&mut c, "/g/t/main").await;
    assert!(b.contains("broken"));
}

#[tokio::test]
async fn postgres_graph() {
    let Some(admin) = conn_from_env("LAYERS_TEST_PG", Engine::Postgres) else {
        return;
    };
    // A database of its own: this test takes away a right on the catalog.
    let apool = Pool::new(&admin, admin.database.as_deref());
    run(&apool, None, "DROP DATABASE IF EXISTS layers_graph").await;
    run(&apool, None, "CREATE DATABASE layers_graph").await;
    let mut cfg = admin.clone();
    cfg.database = Some("layers_graph".into());
    let pool = Pool::new(&cfg, Some("layers_graph"));
    run(&pool, None, SHOP).await;
    let mut c = Client::new(app_for(&cfg, None));
    shop(&mut c, "/g/t/layers_graph?schema=public&", "public").await;

    // Other schemas, in both directions, and one more step beyond.
    run(
        &pool,
        None,
        "CREATE SCHEMA \"o.x\";
         CREATE TABLE \"o.x\".ledger (id int PRIMARY KEY, order_id int REFERENCES public.gr_orders (id));
         CREATE TABLE \"o.x\".payout (id int PRIMARY KEY, ledger_id int REFERENCES \"o.x\".ledger (id));
         CREATE TABLE \"o.x\".gr_orders (id int PRIMARY KEY);",
    )
    .await;
    let base = "/g/t/layers_graph";
    let b = page(&mut c, &format!("{base}?schema=public&table=gr_orders")).await;
    assert!(
        boxes(&b).contains(&"o%2Ex.ledger".to_string()),
        "{:?}",
        boxes(&b)
    );
    assert!(lines(&b).contains(&"o.x.ledger.order_id → gr_orders.id".to_string()));
    let expand = format!("{base}?schema=public&table=gr_orders&x=o%252Ex.ledger");
    let b = page(&mut c, &expand).await;
    assert!(boxes(&b).contains(&"o%2Ex.payout".to_string()));
    let b = page(&mut c, &format!("{base}?schema=public")).await;
    assert!(boxes(&b).contains(&"o%2Ex.ledger".to_string()));
    assert!(!boxes(&b).contains(&"o%2Ex.payout".to_string()));
    let b = page(&mut c, &format!("{base}?schema=o.x")).await;
    assert!(boxes(&b).contains(&"public.gr_orders".to_string()));

    // Partitions are part of their table, not tables of their own.
    run(
        &pool,
        None,
        "CREATE SCHEMA parts; SET search_path = parts;
         CREATE TABLE sites (id int PRIMARY KEY);
         CREATE TABLE hits (id int, site_id int REFERENCES sites (id)) PARTITION BY RANGE (id);
         CREATE TABLE hits_1 PARTITION OF hits FOR VALUES FROM (0) TO (10);
         CREATE TABLE hits_2 PARTITION OF hits FOR VALUES FROM (10) TO (20);",
    )
    .await;
    let b = page(&mut c, &format!("{base}?schema=parts")).await;
    assert_eq!(boxes(&b), ["parts.hits", "parts.sites"]);
    assert_eq!(lines(&b), ["hits.site_id → sites.id"]);

    // 500 tables: a small number of queries, and a page in good time.
    let big = "CREATE SCHEMA big;
        DO $$ BEGIN
          CREATE TABLE big.hub (id int PRIMARY KEY);
          FOR i IN 1..499 LOOP
            EXECUTE format('CREATE TABLE big.%I (id int PRIMARY KEY, a int, b int, c text)', 'g' || i % 40 || '_t' || i);
            EXECUTE format('ALTER TABLE big.%I ADD FOREIGN KEY (a) REFERENCES big.hub', 'g' || i % 40 || '_t' || i);
            IF i > 40 THEN
              EXECUTE format('ALTER TABLE big.%I ADD FOREIGN KEY (b) REFERENCES big.%I',
                'g' || i % 40 || '_t' || i, 'g' || i % 40 || '_t' || i - 40);
            END IF;
          END LOOP;
        END $$;";
    run(&pool, None, big).await;
    for (what, full) in [("grouped", ""), ("all", "&full=1")] {
        let start = Instant::now();
        let b = page(&mut c, &format!("{base}?schema=big{full}")).await;
        let took = start.elapsed();
        eprintln!("500 tables, {what}: {took:?}, {} KiB", b.len() / 1024);
        assert!(took < Duration::from_secs(5), "{what}: {took:?}");
        if full.is_empty() {
            assert!(b.contains("500 related tables are too many to read at once."));
            assert!(b.contains("draw all 500 tables"));
            assert!(boxes(&b).len() < 80);
        } else {
            assert_eq!(boxes(&b).len(), 500);
            assert_eq!(lines(&b).len(), 499 + 459);
        }
    }
    let b = page(&mut c, &format!("{base}?schema=big&table=hub")).await;
    assert!(b.contains("Only the nearest 150 of 500 tables at this depth are drawn."));

    // No right to read foreign keys: a message, not an error page.
    run(
        &pool,
        None,
        "DROP ROLE IF EXISTS layers_graph_limited; CREATE ROLE layers_graph_limited LOGIN PASSWORD 'limited-pw';
         REVOKE SELECT ON pg_catalog.pg_constraint FROM PUBLIC;",
    )
    .await;
    let mut limited = cfg.clone();
    limited.user = "layers_graph_limited".into();
    limited.password = "limited-pw".into();
    let mut l = Client::new(app_for(&limited, None));
    let b = page(&mut l, &format!("{base}?schema=public")).await;
    assert!(b.contains("may not read the catalog"), "{b}");

    drop((l, c, pool));
    let _ = apool
        .script(
            &Scope::default(),
            "DROP DATABASE IF EXISTS layers_graph WITH (FORCE)".into(),
            1,
        )
        .await;
    let _ = apool
        .script(
            &Scope::default(),
            "DROP ROLE IF EXISTS layers_graph_limited".into(),
            1,
        )
        .await;
}

#[tokio::test]
async fn mysql_graph() {
    let Some(cfg) = conn_from_env("LAYERS_TEST_MYSQL", Engine::Mysql) else {
        return;
    };
    let db = cfg.database.clone().unwrap();
    let pool = Pool::new(&cfg, Some(&db));
    let clean = "DROP TABLE IF EXISTS gr_hints, gr_returns, gr_lines, gr_orders, gr_people";
    run(&pool, Some(&db), clean).await;
    run(&pool, Some(&db), SHOP).await;
    let mut c = Client::new(app_for(&cfg, None));
    shop(&mut c, &format!("/g/t/{db}?"), &db).await;
    run(&pool, Some(&db), clean).await;
}
