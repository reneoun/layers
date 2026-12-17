//! End-to-end tests against real databases.
//!
//! Set one or both of these, then run `cargo test`:
//!   LAYERS_TEST_PG=user:password@host:port/database
//!   LAYERS_TEST_MYSQL=user:password@host:port/database
//! The tests create and drop their own tables (prefix `layers_t`). Use a
//! throwaway database. Without the variables the tests skip.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use layers::config::{ConnConfig, Engine};
use layers::db::{Pool, Scope};
use tower::ServiceExt;

fn conn_from_env(var: &str, engine: Engine) -> Option<ConnConfig> {
    let v = std::env::var(var).ok()?;
    let (creds, rest) = v.rsplit_once('@')?;
    let (user, password) = creds.split_once(':')?;
    let (hostport, db) = rest.split_once('/')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnConfig {
        name: "t".into(),
        engine,
        host: host.into(),
        port: Some(port.parse().ok()?),
        user: user.into(),
        password: password.into(),
        database: Some(db.into()),
    })
}

struct Client {
    app: axum::Router,
    cookie: Option<String>,
    csrf: String,
}

struct Resp {
    status: StatusCode,
    location: Option<String>,
    body: String,
}

impl Client {
    fn new(app: axum::Router) -> Client {
        Client {
            app,
            cookie: None,
            csrf: String::new(),
        }
    }

    async fn send(&mut self, req: Request<Body>) -> Resp {
        let resp = self.app.clone().oneshot(req).await.unwrap();
        if let Some(c) = resp.headers().get(header::SET_COOKIE) {
            let c = c.to_str().unwrap();
            let kv = c.split(';').next().unwrap().to_string();
            self.cookie = Some(kv);
        }
        let status = resp.status();
        let location = resp
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&bytes).into_owned();
        if let Some(c) = regex::Regex::new(r#"name="_csrf" value="([0-9a-f]+)""#)
            .unwrap()
            .captures(&body)
        {
            self.csrf = c[1].to_string();
        }
        Resp {
            status,
            location,
            body,
        }
    }

    fn req(&self, method: &str, uri: &str) -> axum::http::request::Builder {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "localhost:7290");
        if let Some(c) = &self.cookie {
            b = b.header(header::COOKIE, c);
        }
        b
    }

    async fn get(&mut self, uri: &str) -> Resp {
        let r = self.req("GET", uri).body(Body::empty()).unwrap();
        self.send(r).await
    }

    /// POST a form; the CSRF token is added unless `with_csrf` is false.
    async fn post(&mut self, uri: &str, pairs: &[(&str, &str)], with_csrf: bool) -> Resp {
        let mut s = form_urlencoded::Serializer::new(String::new());
        if with_csrf {
            s.append_pair("_csrf", &self.csrf.clone());
        }
        for (k, v) in pairs {
            s.append_pair(k, v);
        }
        let r = self
            .req("POST", uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(s.finish()))
            .unwrap();
        self.send(r).await
    }
}

fn app_for(cfg: &ConnConfig, token: Option<&str>) -> axum::Router {
    let state = layers::AppState::new(
        vec![cfg.clone()],
        token.map(str::to_string),
        Some(layers::loopback_hosts()),
    );
    layers::app(state)
}

async fn setup(pool: &Pool, e: Engine) {
    let script = match e {
        Engine::Postgres => {
            r#"
            DROP TABLE IF EXISTS layers_t, "layers_t we""ird", layers_t_nopk;
            CREATE TABLE layers_t (
                id serial PRIMARY KEY,
                name text NOT NULL,
                qty integer,
                note text,
                created timestamptz NOT NULL DEFAULT now()
            );
            CREATE INDEX layers_t_name_idx ON layers_t (name);
            INSERT INTO layers_t (name, qty, note) VALUES
                ('alpha', 1, NULL), ('O''Neil <b>', 2, 'line1
line2'), ('zulu', NULL, 'x');
            CREATE TABLE "layers_t we""ird" (k text PRIMARY KEY, v integer);
            INSERT INTO "layers_t we""ird" VALUES ('a', 1);
            CREATE TABLE layers_t_nopk (v integer);
            INSERT INTO layers_t_nopk VALUES (7);
            "#
        }
        Engine::Mysql => {
            r#"
            DROP TABLE IF EXISTS layers_t, `layers_t we``ird`, layers_t_nopk;
            CREATE TABLE layers_t (
                id int AUTO_INCREMENT PRIMARY KEY,
                name varchar(100) NOT NULL,
                qty int NULL,
                note text NULL,
                created timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
                KEY layers_t_name_idx (name)
            );
            INSERT INTO layers_t (name, qty, note) VALUES
                ('alpha', 1, NULL), ('O''Neil <b>', 2, 'line1
line2'), ('zulu', NULL, 'x');
            CREATE TABLE `layers_t we``ird` (k varchar(10) PRIMARY KEY, v int);
            INSERT INTO `layers_t we``ird` VALUES ('a', 1);
            CREATE TABLE layers_t_nopk (v int);
            INSERT INTO layers_t_nopk VALUES (7);
            "#
        }
    };
    let out = pool.script(&Scope::default(), script.to_string(), 10).await;
    assert!(out.error.is_none(), "setup failed: {:?}", out.error);
}

async fn scalar(pool: &Pool, sql: &str) -> Option<String> {
    let e = pool.engine();
    let cast = match e {
        Engine::Postgres => format!("SELECT CAST(({sql}) AS text)"),
        Engine::Mysql => format!("SELECT CAST(({sql}) AS CHAR)"),
    };
    pool.rows(cast, vec![]).await.unwrap()[0][0].clone()
}

async fn count(pool: &Pool, table: &str) -> u64 {
    let n = scalar(pool, &format!("SELECT COUNT(*) FROM {table}")).await;
    n.unwrap().parse().unwrap()
}

async fn run(pool: &Pool, sql: &str) {
    let out = pool.script(&Scope::default(), sql.into(), 10).await;
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

/// Deleting and exporting picked rows, with a composite primary key.
async fn rows(c: &mut Client, pool: &Pool, base: &str, e: Engine) {
    let seed = "DROP TABLE IF EXISTS layers_t_pair; \
        CREATE TABLE layers_t_pair (a int NOT NULL, b varchar(20) NOT NULL, v int, PRIMARY KEY (b, a)); \
        INSERT INTO layers_t_pair VALUES (1,'x',1), (1,'y',2), (2,'x',3), (2,'q\"''\\,',4), (3,'z',5), (4,'z',6)";
    // A backslash needs escaping in MySQL only.
    let seed = match e {
        Engine::Postgres => seed.to_string(),
        Engine::Mysql => seed.replace('\\', "\\\\"),
    };
    run(pool, &seed).await;
    let t = format!("{base}/layers_t_pair");
    let (del, export) = (format!("{t}/rows/delete"), format!("{t}/rows/export.csv"));
    let ok = ("confirmed", "1");

    // Keys follow the key's column order, not the table's.
    let r = c.get(&format!("{t}/data")).await;
    assert!(
        r.body
            .contains(r#"data-key="[&quot;x&quot;,&quot;1&quot;]""#),
        "{}",
        r.body
    );

    let odd = r#"["q\"'\\,","2"]"#;
    let r = c
        .post(&export, &[("row", r#"["x","1"]"#), ("row", odd)], true)
        .await;
    assert_eq!(
        r.body, "a,b,v\n2,\"q\"\"'\\,\",4\n1,x,1\n",
        "only the picked rows"
    );
    let r = c.post(&export, &[("row", r#"["none","1"]"#)], true).await;
    assert_eq!(r.body, "a,b,v\n", "headers without rows");

    // Refused: no token, wrong key size, not JSON, nothing picked.
    let r = c.post(&del, &[("row", r#"["x","1"]"#), ok], false).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    for bad in [r#"["x"]"#, r#"["x","1","2"]"#, "x", r#"[null,"1"]"#] {
        let r = c.post(&del, &[("row", bad), ok], true).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let r = c.post(&del, &[ok], true).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(count(pool, "layers_t_pair").await, 6);

    // One missing row rolls back the whole selection.
    let r = c
        .post(
            &del,
            &[("row", r#"["x","1"]"#), ("row", r#"["x","9"]"#), ok],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Nothing was changed"), "{}", r.body);
    assert_eq!(count(pool, "layers_t_pair").await, 6);

    // Composite keys delete exactly the picked rows; a repeated key counts once.
    let r = c
        .post(
            &del,
            &[("row", r#"["x","1"]"#), ("row", odd), ("row", odd), ok],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(count(pool, "layers_t_pair").await, 4);
    assert_eq!(
        count(pool, "layers_t_pair WHERE a = 1 AND b = 'x'").await,
        0
    );
    assert_eq!(
        count(pool, "layers_t_pair WHERE a = 2 AND b = 'x'").await,
        1
    );

    // All rows that match the filter, but only if it is still that many.
    let all = |n| [("all", "1"), ("ret", "fc=b&fo=eq&fv=z"), ("expect", n), ok];
    let r = c.post(&del, &all("1"), true).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(count(pool, "layers_t_pair").await, 4);
    let r = c.post(&del, &all("2"), true).await;
    assert_eq!(r.location, Some(format!("{t}/data?fc=b&fo=eq&fv=z")));
    assert_eq!(count(pool, "layers_t_pair").await, 2);
    let r = c.post(&del, &[("all", "1"), ok], true).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "needs a count");

    // Cloning starts from the row's values but makes a new row.
    let r = c.get(&format!("{t}/edit?k=x&k=2&clone=1")).await;
    assert!(
        r.body.contains("Clone row") && r.body.contains("name=\"_new\""),
        "{}",
        r.body
    );

    // A value that does not fit is an error, never cut off silently.
    let long = "much longer than twenty characters";
    let new = [
        ("_new", "1"),
        ("m.0", "value"),
        ("v.0", "8"),
        ("m.1", "value"),
        ("v.1", long),
        ("m.2", "null"),
    ];
    let r = c.post(&format!("{t}/save"), &new, true).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(count(pool, "layers_t_pair").await, 2);
}

/// Custom SQL gets row actions only when its rows are provably table rows.
async fn mapping(c: &mut Client, base: &str) {
    let t = format!("{base}/layers_t/data");
    let pair = format!("data-base=\"{base}/layers_t_pair\"");
    let accepted = [
        "SELECT * FROM layers_t_pair",
        "select v, b as renamed, a from layers_t_pair p where v > 0 order by v limit 5",
        "SELECT a, b, v * 2 AS twice FROM layers_t_pair;",
    ];
    for sql in accepted {
        let r = c.post(&t, &[("sql", sql)], true).await;
        // The mapped table counts, not the page the SQL was typed on.
        assert!(r.body.contains(&pair), "{sql}: {}", r.body);
        assert!(r.body.contains("data-key="), "{sql}");
    }
    let refused = [
        ("SELECT a, v FROM layers_t_pair", "key column b"),
        (
            "SELECT a, b, a AS b2, b AS a2 FROM layers_t_pair",
            "more than once",
        ),
        ("SELECT a + 0 AS a, b FROM layers_t_pair", "key column a"),
        (
            "SELECT p.* FROM layers_t_pair p JOIN layers_t l ON true",
            "",
        ),
        ("SELECT p.* FROM layers_t_pair p, layers_t l", ""),
        ("SELECT * FROM (SELECT * FROM layers_t_pair) s", ""),
        (
            "SELECT * FROM layers_t_pair UNION SELECT * FROM layers_t_pair",
            "",
        ),
        ("SELECT DISTINCT a, b FROM layers_t_pair", ""),
        ("SELECT a, b FROM layers_t_pair GROUP BY a, b", ""),
        (
            "WITH s AS (SELECT * FROM layers_t_pair) SELECT * FROM s",
            "",
        ),
        ("SELECT * FROM layers_t_view", ""),
        ("SELECT * FROM layers_t_nopk", "no primary key"),
        ("SELECT 1 AS a, 'x' AS b", ""),
        (
            "SELECT * FROM layers_t_pair; SELECT * FROM layers_t_pair",
            "more than one statement",
        ),
    ];
    let q = t.replace("/c/t/", "/q/t/");
    let q = q.rsplitn(4, '/').last().unwrap();
    let view = "CREATE VIEW layers_t_view AS SELECT * FROM layers_t_pair";
    let r = c.post(q, &[("sql", view)], true).await;
    assert!(!r.body.contains("class=\"error\""), "{}", r.body);
    for (sql, why) in refused {
        let r = c.post(&t, &[("sql", sql)], true).await;
        assert!(!r.body.contains("class=\"error\""), "{sql}: {}", r.body);
        assert!(!r.body.contains("data-key="), "{sql}");
        let (_, rest) = r.body.split_once("data-reason=\"").expect(sql);
        let reason = rest.split('"').next().unwrap();
        assert!(reason.contains(why), "{sql}: {reason}");
    }
    // A view over one table is still not that table.
    let r = c.get(&format!("{base}/layers_t_view/data")).await;
    assert!(r.body.contains("data-reason=") && !r.body.contains("data-key="));

    // Explain never runs a second statement.
    let sql = "SELECT 1; DELETE FROM layers_t_pair";
    let r = c.post(&t, &[("sql", sql), ("explain", "1")], true).await;
    assert!(r.body.contains("Cannot explain"), "{}", r.body);
    let r = c
        .post(
            &t,
            &[("sql", "SELECT * FROM layers_t_pair"), ("explain", "1")],
            true,
        )
        .await;
    assert!(r.body.contains("data-explain") && !r.body.contains("data-key="));
    let r = c
        .post(
            &t,
            &[("sql", "SELECT * FROM layers_t_pair WHERE a = 99")],
            true,
        )
        .await;
    assert!(r.body.contains("No rows"), "{}", r.body);
    let r = c
        .post(
            &t,
            &[("sql", "DELETE FROM layers_t_pair WHERE a = 99")],
            true,
        )
        .await;
    assert!(r.body.contains("0 rows affected"), "{}", r.body);
}

/// Actions on whole tables.
async fn tables(c: &mut Client, pool: &Pool, base: &str, e: Engine) {
    let act = base.replacen("/c/", "/t/", 1);
    let ok = ("confirmed", "1");
    run(pool, "CREATE TABLE layers_t_bulk (id int PRIMARY KEY, pair_a int, pair_b varchar(20), FOREIGN KEY (pair_b, pair_a) REFERENCES layers_t_pair (b, a)); \
               INSERT INTO layers_t_bulk VALUES (1, 2, 'x')").await;

    // A composite foreign key links to the row it references.
    let r = c.get(&format!("{base}/layers_t_bulk/data")).await;
    let link = "layers_t_pair/data?fc=b&amp;fo=eq&amp;fv=x&amp;fc=a&amp;fo=eq&amp;fv=2";
    assert!(r.body.contains(link), "{}", r.body);

    let r = c
        .post(
            &act,
            &[("action", "analyze"), ("table", "layers_t_bulk")],
            false,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let maintain: &[&str] = match e {
        Engine::Postgres => &["analyze", "vacuum"],
        Engine::Mysql => &["analyze", "optimize", "check"],
    };
    for a in maintain {
        let r = c
            .post(
                &act,
                &[
                    ("action", a),
                    ("table", "layers_t_bulk"),
                    ("table", "layers_t_pair"),
                ],
                true,
            )
            .await;
        assert_eq!(r.location.as_deref(), Some(base), "{a}: {}", r.body);
        let r = c.get(base).await;
        assert!(r.body.contains("2 tables done."), "{a}: {}", r.body);
    }

    // Destructive actions name the tables first.
    let r = c
        .post(
            &act,
            &[("action", "truncate"), ("table", "layers_t_bulk")],
            true,
        )
        .await;
    assert!(r.body.contains("Truncate 1 table?") && r.body.contains("<li>layers_t_bulk</li>"));
    assert_eq!(count(pool, "layers_t_bulk").await, 1);
    let r = c
        .post(
            &act,
            &[("action", "truncate"), ("table", "layers_t_view"), ok],
            true,
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "views have no rows of their own"
    );
    let r = c
        .post(
            &act,
            &[
                ("action", "drop"),
                ("table", "layers_t_bulk"),
                ("table", "no_such"),
                ok,
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = c
        .post(
            &act,
            &[("action", "grant"), ("table", "layers_t_bulk"), ok],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Another table depends on this one: nothing happens, and it says so.
    let r = c
        .post(
            &act,
            &[("action", "drop"), ("table", "layers_t_pair"), ok],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = c.get(base).await;
    assert!(
        r.body.contains("toast bad") && r.body.contains("failed"),
        "{}",
        r.body
    );
    assert_eq!(count(pool, "layers_t_pair").await, 2);

    c.post(
        &act,
        &[("action", "truncate"), ("table", "layers_t_bulk"), ok],
        true,
    )
    .await;
    assert_eq!(count(pool, "layers_t_bulk").await, 0);
    let names = ["layers_t_bulk", "layers_t_pair", "layers_t_view"].map(|t| ("table", t));
    c.post(
        &act,
        &[names[0], names[1], names[2], ("action", "drop"), ok],
        true,
    )
    .await;
    let r = c.get(base).await;
    assert!(r.body.contains("3 tables done."), "{}", r.body);
    assert!(!r.body.contains("layers_t_pair"));

    // Routines and the like are listed with SQL to inspect them.
    run(pool, match e {
        Engine::Postgres => "DROP FUNCTION IF EXISTS layers_t_fn; DROP SEQUENCE IF EXISTS layers_t_seq; DROP TYPE IF EXISTS layers_t_type; \
            CREATE FUNCTION layers_t_fn(x int) RETURNS int LANGUAGE sql AS 'SELECT x'; CREATE SEQUENCE layers_t_seq; CREATE TYPE layers_t_type AS ENUM ('a')",
        Engine::Mysql => "DROP PROCEDURE IF EXISTS layers_t_fn; CREATE PROCEDURE layers_t_fn() SELECT 1",
    }).await;
    let r = c.get(base).await;
    assert!(r.body.contains("layers_t_fn"), "{}", r.body);
    if e == Engine::Postgres {
        assert!(r.body.contains("layers_t_seq") && r.body.contains("layers_t_type"));
        assert!(r.body.contains("pg_get_functiondef("));
        run(
            pool,
            "DROP FUNCTION layers_t_fn; DROP SEQUENCE layers_t_seq; DROP TYPE layers_t_type",
        )
        .await;
    } else {
        assert!(r.body.contains("SHOW CREATE PROCEDURE"));
        run(pool, "DROP PROCEDURE layers_t_fn").await;
    }
}

async fn suite(cfg: ConnConfig) {
    let e = cfg.engine;
    let db = cfg.database.clone().unwrap();
    let pool = Pool::new(&cfg, Some(&db));
    setup(&pool, e).await;

    let mut c = Client::new(app_for(&cfg, None));

    // Home and navigation.
    let r = c.get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains(">t<"), "home lists the connection");
    assert!(c.cookie.is_some(), "session cookie set");

    // The configured database opens directly, and `public` inside it.
    let r = c.get("/c/t").await;
    assert_eq!(r.location, Some(format!("/c/t/{db}")));
    let schema = match e {
        Engine::Postgres => "public".to_string(),
        Engine::Mysql => db.clone(),
    };
    let r = c.get(&format!("/c/t/{db}")).await;
    assert_eq!(r.location, Some(format!("/c/t/{db}/{schema}")));
    let base = format!("/c/t/{db}/{schema}");
    let r = c.get(&base).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("layers_t"));
    assert!(
        r.body.contains("<td class=\"num\">3</td>"),
        "exact row count shown: {}",
        r.body
    );

    // Structure.
    let t = format!("{base}/layers_t");
    let r = c.get(&t).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("qty"));
    assert!(r.body.contains("layers_t_name_idx"));
    assert!(r.body.contains("PK"));

    // Data grid: escaping, filter, sort, paging info.
    let r = c.get(&format!("{t}/data")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("O'Neil &lt;b&gt;"), "value escaped");
    assert!(!r.body.contains("O'Neil <b>"));
    assert!(r.body.contains("1–3 of 3 rows"));
    assert!(
        r.body.contains("data-name=\"layers_t\""),
        "sidebar lists tables"
    );
    let order = match e {
        Engine::Postgres => "ORDER BY &quot;id&quot;",
        Engine::Mysql => "ORDER BY `id`",
    };
    assert!(r.body.contains(order), "editor holds the query: {}", r.body);
    assert!(r.body.contains("class=\"null\""), "NULL rendered");

    let r = c.get(&format!("{t}/data?fc=&fo=contains&fv=neil")).await;
    assert!(
        r.body.contains("of 1 row ·"),
        "filter any column: {}",
        r.body
    );
    let r = c.get(&format!("{t}/data?fc=name&fo=contains&fv=%25")).await;
    assert!(r.body.contains("0 rows"), "LIKE wildcard escaped");
    let r = c.get(&format!("{t}/data?sort=name&dir=desc")).await;
    let z = r.body.find("zulu").unwrap();
    let a = r.body.find("alpha").unwrap();
    assert!(z < a, "sorted descending");
    // Numbers sort as numbers, not as their text form.
    let r = c.get(&format!("{t}/data?sort=id&dir=desc")).await;
    assert!(r.body.find(">3<").unwrap() < r.body.find(">1<").unwrap());
    pool.write(
        "UPDATE layers_t SET qty = 10 WHERE id = 3".into(),
        vec![],
        1,
        1,
    )
    .await
    .unwrap();
    let r = c.get(&format!("{t}/data?sort=qty&dir=desc")).await;
    assert!(
        r.body.find("zulu").unwrap() < r.body.find("O'Neil").unwrap(),
        "10 sorts above 2"
    );
    pool.write(
        "UPDATE layers_t SET qty = NULL WHERE id = 3".into(),
        vec![],
        1,
        1,
    )
    .await
    .unwrap();
    let r = c.get(&format!("{t}/data?sort=bogus%22col")).await;
    assert_eq!(r.status, StatusCode::OK, "unknown sort column ignored");

    // Edit form.
    let r = c.get(&format!("{t}/edit?k=1")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("value=\"alpha\""));

    // CSRF is required.
    let r = c
        .post(
            &format!("{t}/save"),
            &[("k", "1"), ("m.1", "value"), ("v.1", "x")],
            false,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        scalar(&pool, "SELECT name FROM layers_t WHERE id = 1").await,
        Some("alpha".into())
    );

    // Update one column; untouched columns are not written.
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("k", "1"),
                ("m.0", "value"),
                ("v.0", "1"),
                ("o.0", "1"),
                ("m.1", "value"),
                ("v.1", "alpha'2"),
                ("o.1", "alpha"),
                ("m.2", "null"),
                ("v.2", ""),
                ("o.2", "1"),
                ("m.3", "null"),
                ("v.3", ""),
                ("o.3", ""),
                ("on.3", "1"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(r.location.unwrap().ends_with("/data"));
    let r = c.get(&format!("{t}/data")).await;
    assert!(r.body.contains("Row saved."), "message on the next page");
    let r = c.get(&format!("{t}/data")).await;
    assert!(!r.body.contains("Row saved."), "and only there");
    assert_eq!(
        scalar(&pool, "SELECT name FROM layers_t WHERE id = 1").await,
        Some("alpha'2".into())
    );
    assert_eq!(
        scalar(&pool, "SELECT qty FROM layers_t WHERE id = 1").await,
        None
    );

    // Multi-line value keeps LF line breaks when the browser sends CRLF.
    let orig = "line1%0Aline2";
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("k", "2"),
                ("m.3", "value"),
                ("v.3", "line1\r\nline2\r\nline3"),
                ("o.3", orig),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT note FROM layers_t WHERE id = 2").await,
        Some("line1\nline2\nline3".into())
    );

    // A bad value shows the database error and changes nothing.
    let r = c
        .post(
            &format!("{t}/save"),
            &[
                ("k", "3"),
                ("m.2", "value"),
                ("v.2", "not a number"),
                ("o.2", ""),
            ],
            true,
        )
        .await;
    if e == Engine::Postgres {
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(r.body.contains("class=\"error\""));
    }

    // Insert with defaults.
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
                ("m.3", "null"),
                ("m.4", "default"),
            ],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        scalar(
            &pool,
            "SELECT COUNT(*) FROM layers_t WHERE name = 'inserted' AND qty = 42"
        )
        .await,
        Some("1".into())
    );

    // Delete.
    let id = scalar(&pool, "SELECT id FROM layers_t WHERE name = 'inserted'")
        .await
        .unwrap();
    let key = format!("[\"{id}\"]");
    let del = format!("{t}/rows/delete");
    let r = c.post(&del, &[("row", &key)], true).await;
    assert!(r.body.contains("Delete 1 row from layers_t?"), "asks first");
    assert!(r.body.contains(&format!("id = {id}")));
    assert_eq!(count(&pool, "layers_t").await, 4);
    let r = c
        .post(&del, &[("row", &key), ("confirmed", "1")], true)
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(count(&pool, "layers_t").await, 3);

    rows(&mut c, &pool, &base, e).await;
    mapping(&mut c, &base).await;
    tables(&mut c, &pool, &base, e).await;

    // Table without a primary key is read-only.
    let r = c.get(&format!("{base}/layers_t_nopk/data")).await;
    assert!(r.body.contains("no primary key"));
    assert!(!r.body.contains("/edit?k="));
    assert!(!r.body.contains("data-key="));

    // Identifier with the engine's quote character.
    let weird = match e {
        Engine::Postgres => "layers_t%20we%22ird",
        Engine::Mysql => "layers_t%20we%60ird",
    };
    let r = c.get(&format!("{base}/{weird}/data")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("of 1 row ·"));

    // CSV export of a table, filtered.
    let r = c
        .get(&format!("{t}/export.csv?fc=name&fo=eq&fv=zulu"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.starts_with("id,name,qty,note,created\n"),
        "{}",
        r.body
    );
    assert_eq!(r.body.lines().count(), 2, "{}", r.body);
    assert!(r.body.contains("zulu"));

    // SQL console: multiple statements, results and affected rows.
    let q = format!("/q/t/{db}");
    c.get(&q).await;
    let r = c
        .post(
            &q,
            &[(
                "sql",
                "SELECT name AS who FROM layers_t ORDER BY id; UPDATE layers_t SET qty = 5 WHERE id = 3",
            )],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("data-col=\"who\">who</th>"), "{}", r.body);
    assert!(r.body.contains("1 rows affected"), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT qty FROM layers_t WHERE id = 3").await,
        Some("5".into())
    );

    // Read-only transaction refuses writes.
    let r = c
        .post(
            &q,
            &[
                ("sql", "UPDATE layers_t SET qty = 6 WHERE id = 3"),
                ("read_only", "1"),
            ],
            true,
        )
        .await;
    assert!(r.body.contains("class=\"error\""), "{}", r.body);
    assert_eq!(
        scalar(&pool, "SELECT qty FROM layers_t WHERE id = 3").await,
        Some("5".into())
    );

    // SQL errors are shown.
    let r = c
        .post(&q, &[("sql", "SELECT * FROM no_such_table")], true)
        .await;
    assert!(r.body.contains("class=\"error\""));

    // Query export is read-only too.
    let r = c
        .post(
            &format!("{q}/export.csv"),
            &[("sql", "SELECT id, name FROM layers_t WHERE id = 3")],
            true,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, "id,name\n3,zulu\n");

    // DNS-rebinding guard.
    let req = Request::builder()
        .uri("/")
        .header(header::HOST, "evil.example")
        .body(Body::empty())
        .unwrap();
    let resp = c.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Security headers.
    let req = c.req("GET", "/").body(Body::empty()).unwrap();
    let resp = c.app.clone().oneshot(req).await.unwrap();
    let csp = resp.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));

    let out = pool
        .script(
            &Scope::default(),
            match e {
                Engine::Postgres => "DROP TABLE layers_t, \"layers_t we\"\"ird\", layers_t_nopk",
                Engine::Mysql => "DROP TABLE layers_t, `layers_t we``ird`, layers_t_nopk",
            }
            .to_string(),
            1,
        )
        .await;
    assert!(out.error.is_none(), "{:?}", out.error);
}

async fn token_gate(cfg: ConnConfig) {
    let mut c = Client::new(app_for(&cfg, Some("s3cret-token")));
    let r = c.get("/").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location.as_deref(), Some("/login"));
    let r = c.get("/c/t").await;
    assert_eq!(r.location.as_deref(), Some("/login"));
    c.get("/login").await;
    let r = c.post("/login", &[("token", "wrong")], true).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let before = c.cookie.clone();
    let r = c.post("/login", &[("token", "s3cret-token")], true).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_ne!(before, c.cookie, "session id rotated on login");
    let r = c.get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Log out"));
}

#[tokio::test]
async fn postgres() {
    let Some(cfg) = conn_from_env("LAYERS_TEST_PG", Engine::Postgres) else {
        eprintln!("LAYERS_TEST_PG not set; skipping");
        return;
    };
    suite(cfg.clone()).await;
    token_gate(cfg).await;
}

#[tokio::test]
async fn mysql() {
    let Some(cfg) = conn_from_env("LAYERS_TEST_MYSQL", Engine::Mysql) else {
        eprintln!("LAYERS_TEST_MYSQL not set; skipping");
        return;
    };
    suite(cfg.clone()).await;
    token_gate(cfg).await;
}
