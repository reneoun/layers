//! Request handlers.

use crate::AppState;
use crate::catalog::{TableInfo, table_action_sql, table_actions};
use crate::config::{ConnConfig, Engine};
use crate::db::{Cell, Pool, Scope, ScriptOutcome};
use crate::graph::Graph;
use crate::graph_page::{self, Ask, Ready, Scene};
use crate::parse;
use crate::session::{Session, Sid, eq_secret, random_token, set_cookie_header};
use crate::sql::{self, Cond, Grid, Op};
use crate::storage;
use crate::views::{self, Field, Frame, Here, RowForm, TableGrid, Workbench};
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use std::sync::Arc;
use std::time::Instant;

type St = State<Arc<AppState>>;
type Ext = Extension<Sid>;

/// Rows shown for free SQL.
const CONSOLE_MAX_ROWS: usize = 1000;
/// Rows shown for a table with "All" rows per page.
const ALL_MAX_ROWS: usize = 100_000;

// ---- forms and query strings ------------------------------------------

/// URL-encoded key/value pairs; keys may repeat.
pub struct Form(Vec<(String, String)>);

impl Form {
    pub fn parse(bytes: &[u8]) -> Form {
        Form(form_urlencoded::parse(bytes).into_owned().collect())
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    pub fn all(&self, key: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .collect()
    }
}

fn query(raw: Option<String>) -> Form {
    Form::parse(raw.unwrap_or_default().as_bytes())
}

// ---- per-request context ------------------------------------------------

struct Ctx {
    state: Arc<AppState>,
    sid: String,
    csrf: String,
}

impl Ctx {
    fn new(state: Arc<AppState>, sid: Sid) -> Ctx {
        let csrf = state
            .sessions
            .lock()
            .unwrap()
            .get(&sid.0)
            .map(|s| s.csrf.clone())
            .unwrap_or_default();
        Ctx {
            state,
            sid: sid.0,
            csrf,
        }
    }

    /// The page around the content. Takes the pending message with it.
    fn frame(&self, title: &str, here: Option<Here>) -> Frame {
        let mut conns: Vec<(String, String)> = self
            .state
            .connections
            .iter()
            .map(|c| (c.name.clone(), c.name.clone()))
            .collect();
        let mut flash = None;
        if let Some(s) = self.state.sessions.lock().unwrap().get_mut(&self.sid) {
            flash = s.flash.take();
            conns.extend(
                s.manual
                    .iter()
                    .map(|(id, c)| (format!("~{id}"), c.name.clone())),
            );
        }
        Frame {
            title: title.into(),
            csrf: self.csrf.clone(),
            token_gate: self.state.token.is_some(),
            flash,
            conns,
            here,
        }
    }

    fn manual(&self) -> Vec<(String, ConnConfig)> {
        self.state
            .sessions
            .lock()
            .unwrap()
            .get(&self.sid)
            .map(|s| s.manual.clone())
            .unwrap_or_default()
    }

    /// Show a message on the next page.
    fn flash(&self, ok: bool, text: impl Into<String>) {
        if let Some(s) = self.state.sessions.lock().unwrap().get_mut(&self.sid) {
            s.flash = Some((ok, text.into()));
        }
    }

    fn fail(&self, status: StatusCode, msg: &str) -> Response {
        let f = self.frame("Error", None);
        (status, html(views::error_page(&f, msg))).into_response()
    }

    /// Every POST must carry the session's CSRF token.
    fn check_csrf(&self, form: &Form) -> Result<(), Response> {
        match form.get("_csrf") {
            Some(t) if !self.csrf.is_empty() && eq_secret(t, &self.csrf) => Ok(()),
            _ => Err(self.fail(
                StatusCode::FORBIDDEN,
                "The form expired or came from another site. Reload the page and try again.",
            )),
        }
    }

    /// Look up a saved connection by name, or a session connection by `~id`.
    fn target(&self, id: &str) -> Result<Target, Response> {
        let found = if let Some(manual) = id.strip_prefix('~') {
            self.manual()
                .into_iter()
                .find(|(mid, _)| mid == manual)
                .map(|(mid, cfg)| Target {
                    id: id.to_string(),
                    cfg,
                    pool_key: format!("s:{}:{mid}", self.sid),
                })
        } else {
            self.state
                .connections
                .iter()
                .find(|c| c.name == id)
                .map(|c| Target {
                    id: id.to_string(),
                    cfg: c.clone(),
                    pool_key: format!("c:{}", c.name),
                })
        };
        found.ok_or_else(|| {
            self.fail(
                StatusCode::NOT_FOUND,
                "Unknown connection. Session connections are forgotten when the server restarts.",
            )
        })
    }

    fn pool(&self, t: &Target, db: Option<&str>) -> Pool {
        self.state.pool(&t.pool_key, &t.cfg, db)
    }

    /// Load what the sidebar shows for this place.
    async fn here(
        &self,
        t: &Target,
        db: Option<&str>,
        schema: Option<&str>,
        table: Option<&str>,
    ) -> Result<Here, Response> {
        let pool = self.pool(t, db);
        let postgres = t.cfg.engine == Engine::Postgres;
        // MySQL calls a schema a database.
        let schema = if postgres { schema } else { db };
        let load = async {
            let (version, dbs, schemas, tables) = tokio::try_join!(
                pool.version(),
                pool.databases(),
                async {
                    if postgres && db.is_some() {
                        pool.schemas().await
                    } else {
                        Ok(vec![])
                    }
                },
                async {
                    match schema {
                        Some(s) => pool.table_names(s).await,
                        None => Ok(vec![]),
                    }
                },
            )?;
            Ok::<_, String>(Here {
                id: t.id.clone(),
                cfg: t.cfg.clone(),
                version,
                dbs,
                db: db.map(str::to_string),
                schemas,
                schema: schema.map(str::to_string),
                tables,
                table: table.map(str::to_string),
            })
        };
        load.await.map_err(|e| {
            self.fail(
                StatusCode::BAD_GATEWAY,
                &format!("Cannot read from {}: {e}", t.cfg.name),
            )
        })
    }
}

struct Target {
    id: String,
    cfg: ConnConfig,
    pool_key: String,
}

impl Target {
    /// Where a script runs: unqualified names resolve to the open schema.
    fn scope(&self, db: &str, schema: Option<&str>, read_only: bool) -> Scope {
        Scope {
            db: Some(db.to_string()),
            schema: schema.filter(|s| !s.is_empty()).map(str::to_string),
            read_only,
        }
    }
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(resp) => return resp,
        }
    };
}

fn html(m: maud::Html) -> Html<String> {
    Html(m.into_string())
}

// ---- static assets --------------------------------------------------------

/// Name, content type and body.
pub const ASSETS: [(&str, &str, &str); 6] = [
    ("app.css", "text/css", include_str!("../assets/app.css")),
    (
        "boot.js",
        "text/javascript",
        include_str!("../assets/boot.js"),
    ),
    (
        "app.js",
        "text/javascript",
        include_str!("../assets/app.js"),
    ),
    (
        "library.js",
        "text/javascript",
        include_str!("../assets/library.js"),
    ),
    (
        "connect.js",
        "text/javascript",
        include_str!("../assets/connect.js"),
    ),
    (
        "graph.js",
        "text/javascript",
        include_str!("../assets/graph.js"),
    ),
];

pub async fn asset(Path(name): Path<String>) -> Response {
    match ASSETS.iter().find(|(n, _, _)| *n == name) {
        Some((_, kind, body)) => (
            [
                (header::CONTENT_TYPE, format!("{kind}; charset=utf-8")),
                // The URL changes with the content.
                (header::CACHE_CONTROL, "public, max-age=31536000".into()),
            ],
            *body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A picture named by a cell, from a folder the connection allows. Every
/// failure is the same bare 404, so the response never says why or echoes the path.
pub async fn image(
    State(state): St,
    Path(conn): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "Not found").into_response();
    // Saved connections only: a session connection has no image_roots.
    let Some(cfg) = state.connections.iter().find(|c| c.name == conn) else {
        return not_found();
    };
    if cfg.image_roots.is_empty() {
        return not_found();
    }
    let Some(value) = query(raw).get("path").map(str::to_string) else {
        return not_found();
    };
    let roots = cfg.image_roots.clone();
    let loaded = tokio::task::spawn_blocking(move || crate::images::load(&roots, &value))
        .await
        .ok()
        .flatten();
    let Some((kind, body)) = loaded else {
        return not_found();
    };
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
            (header::CACHE_CONTROL, "private, max-age=60"),
            (
                HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        body,
    )
        .into_response()
}

// ---- home, login, manual connections -------------------------------------

pub async fn home(State(state): St, Extension(sid): Ext) -> Response {
    let ctx = Ctx::new(state, sid);
    let f = ctx.frame("Connections", None);
    html(views::home(&f, &ctx.state.connections, &ctx.manual(), None)).into_response()
}

pub async fn login_get(State(state): St, Extension(sid): Ext) -> Response {
    let ctx = Ctx::new(state, sid);
    if ctx.state.token.is_none() {
        return Redirect::to("/").into_response();
    }
    html(views::login(&ctx.frame("Log in", None), None)).into_response()
}

pub async fn login_post(State(state): St, Extension(sid): Ext, body: Bytes) -> Response {
    let ctx = Ctx::new(state, sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let Some(token) = ctx.state.token.clone() else {
        return Redirect::to("/").into_response();
    };
    if !eq_secret(form.get("token").unwrap_or(""), &token) {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let page = views::login(&ctx.frame("Log in", None), Some("Wrong token."));
        return (StatusCode::UNAUTHORIZED, html(page)).into_response();
    }
    // New session id and CSRF token after login.
    let new_sid = random_token();
    {
        let mut sessions = ctx.state.sessions.lock().unwrap();
        let mut s = sessions.remove(&ctx.sid).unwrap_or_else(Session::new);
        s.authed = true;
        s.csrf = random_token();
        sessions.insert(new_sid.clone(), s);
    }
    let mut resp = Redirect::to("/").into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, set_cookie_header(&new_sid));
    resp
}

pub async fn logout(State(state): St, Extension(sid): Ext, body: Bytes) -> Response {
    let ctx = Ctx::new(state, sid);
    tri!(ctx.check_csrf(&Form::parse(&body)));
    ctx.state.sessions.lock().unwrap().remove(&ctx.sid);
    let mut resp = Redirect::to("/login").into_response();
    resp.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("layers_sid=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    resp
}

pub async fn connect(State(state): St, Extension(sid): Extension<Sid>, body: Bytes) -> Response {
    let ctx = Ctx::new(state, sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let fail = |msg: &str| {
        let manual = ctx.manual();
        let f = ctx.frame("Connections", None);
        let page = views::home(&f, &ctx.state.connections, &manual, Some(msg));
        (StatusCode::BAD_REQUEST, html(page)).into_response()
    };
    let Some(engine) = Engine::parse(form.get("engine").unwrap_or("")) else {
        return fail("Choose an engine.");
    };
    if engine == Engine::Sqlite {
        // A file path typed into a web page would let anyone who reaches the
        // page open any file. SQLite files are listed in the config file.
        return fail(
            "SQLite files are added in the config file (engine = \"sqlite\", path = ...).",
        );
    }
    let port = match form.get("port").map(str::trim).unwrap_or("") {
        "" => None,
        p => match p.parse::<u16>() {
            Ok(n) => Some(n),
            Err(_) => return fail("The port must be a number from 1 to 65535."),
        },
    };
    let host = form.get("host").unwrap_or("").trim().to_string();
    let user = form.get("user").unwrap_or("").trim().to_string();
    if host.is_empty() || user.is_empty() {
        return fail("Host and user are required.");
    }
    let database = form
        .get("database")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut cfg = ConnConfig {
        name: String::new(),
        engine,
        host,
        port,
        user,
        password: form.get("password").unwrap_or("").to_string(),
        database,
        path: None,
        create: false,
        read_only: false,
        image_roots: Vec::new(),
        show_remote_images: false,
    };
    cfg.name = format!("{}@{}:{}", cfg.user, cfg.host(), cfg.port());
    // Try it before keeping it.
    let probe = Pool::new(
        &cfg,
        cfg.database.as_deref().or(match engine {
            Engine::Postgres => Some("postgres"),
            Engine::Mysql | Engine::Sqlite => None,
        }),
    );
    if let Err(e) = probe.databases().await {
        return fail(&format!("Could not connect: {e}"));
    }
    let id: String = random_token()[..12].to_string();
    {
        let mut sessions = ctx.state.sessions.lock().unwrap();
        if let Some(s) = sessions.get_mut(&ctx.sid) {
            s.manual.push((id.clone(), cfg));
        }
    }
    Redirect::to(&views::conn_path(&format!("~{id}"))).into_response()
}

pub async fn disconnect(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    tri!(ctx.check_csrf(&Form::parse(&body)));
    {
        let mut sessions = ctx.state.sessions.lock().unwrap();
        if let Some(s) = sessions.get_mut(&ctx.sid) {
            s.manual.retain(|(mid, _)| *mid != id);
        }
    }
    let prefix = format!("s:{}:{id}\u{0}", ctx.sid);
    ctx.state
        .pools
        .lock()
        .unwrap()
        .retain(|k, _| !k.starts_with(&prefix));
    Redirect::to("/").into_response()
}

// ---- browsing -------------------------------------------------------------

pub async fn conn_root(
    State(state): St,
    Extension(sid): Ext,
    Path(conn): Path<String>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    if t.cfg.engine == Engine::Sqlite {
        return Redirect::to(&views::schema_path(&t.id, "main", "main")).into_response();
    }
    if let Some(db) = &t.cfg.database {
        return Redirect::to(&views::db_path(&t.id, db)).into_response();
    }
    let here = tri!(ctx.here(&t, None, None, None).await);
    let items: Vec<(String, String)> = here
        .dbs
        .iter()
        .map(|d| (d.clone(), views::db_path(&t.id, d)))
        .collect();
    let f = ctx.frame(&t.cfg.name, Some(here));
    html(views::list_page(&f, "Databases", &items)).into_response()
}

pub async fn db_root(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    if t.cfg.engine != Engine::Postgres {
        return Redirect::to(&views::schema_path(&t.id, &db, &db)).into_response();
    }
    let here = tri!(ctx.here(&t, Some(&db), None, None).await);
    // `public` sorts first when it exists.
    if let Some(s) = here.schemas.first()
        && (s == "public" || here.schemas.len() == 1)
    {
        return Redirect::to(&views::schema_path(&t.id, &db, s)).into_response();
    }
    let items: Vec<(String, String)> = here
        .schemas
        .iter()
        .map(|s| (s.clone(), views::schema_path(&t.id, &db, s)))
        .collect();
    let f = ctx.frame(&db, Some(here));
    html(views::list_page(&f, "Schemas", &items)).into_response()
}

pub async fn schema_root(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db, schema)): Path<(String, String, String)>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let here = tri!(ctx.here(&t, Some(&db), Some(&schema), None).await);
    let pool = ctx.pool(&t, Some(&db));
    let (tables, objects) = match tokio::try_join!(pool.tables(&schema), pool.objects(&schema)) {
        Ok(v) => v,
        Err(e) => return ctx.fail(StatusCode::BAD_GATEWAY, &e),
    };
    let f = ctx.frame(&schema, Some(here.clone()));
    html(views::tables(&f, &here, &tables, &objects)).into_response()
}

/// Maintenance on whole tables: analyze, truncate, drop and so on.
pub async fn tables_action(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db, schema)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let pool = ctx.pool(&t, Some(&db));
    let back = views::schema_path(&t.id, &db, &schema);
    let action = form.get("action").unwrap_or("").to_string();
    let wanted = form.all("table");
    // Only names that really exist get into the SQL, with their real kind.
    let known = match pool.table_names(&schema).await {
        Ok(v) => v,
        Err(e) => return ctx.fail(StatusCode::BAD_GATEWAY, &e),
    };
    let picked: Vec<(String, String)> = known
        .into_iter()
        .filter(|(n, _)| wanted.contains(n))
        .collect();
    if let Some(missing) = wanted.iter().find(|w| !picked.iter().any(|(n, _)| n == *w)) {
        return ctx.fail(
            StatusCode::NOT_FOUND,
            &format!("{missing} does not exist any more. Nothing was changed."),
        );
    }
    let statements = match table_action_sql(t.cfg.engine, &action, &schema, &picked) {
        Ok(v) => v,
        Err(e) => return ctx.fail(StatusCode::BAD_REQUEST, &e),
    };
    let (_, label, destructive) = table_actions(t.cfg.engine)
        .iter()
        .find(|(k, _, _)| *k == action)
        .copied()
        .expect("checked by table_action_sql");
    let names: Vec<String> = picked.iter().map(|(n, _)| n.clone()).collect();
    let count = match names.len() {
        1 => "1 table".to_string(),
        n => format!("{n} tables"),
    };
    if destructive && form.get("confirmed") != Some("1") {
        let f = ctx.frame("Confirm", None);
        let mut fields = vec![
            ("_csrf".to_string(), ctx.csrf.clone()),
            ("action".into(), action),
        ];
        fields.extend(names.iter().map(|n| ("table".to_string(), n.clone())));
        let url = format!("/t/{}", back.trim_start_matches("/c/"));
        let page = views::confirm_page(
            &f,
            &format!("{label} {count}?"),
            &names,
            &url,
            &fields,
            &back,
        );
        return html(page).into_response();
    }
    let total = statements.len();
    let out = pool
        .script(&t.scope(&db, None, false), statements.join(";\n"), 1000)
        .await;
    match out.error {
        // PostgreSQL runs the statements as one transaction, MySQL does not.
        Some(e) if t.cfg.engine == Engine::Mysql && total > 1 => ctx.flash(
            false,
            format!(
                "{label} stopped after {} of {total} steps: {e}",
                out.sets.len()
            ),
        ),
        Some(e) => ctx.flash(false, format!("{label} failed, nothing was changed: {e}")),
        None => {
            // MySQL reports maintenance problems as rows: Table, Op, Msg_type, Msg_text.
            let problems: Vec<String> = out
                .sets
                .iter()
                .flat_map(|s| &s.rows)
                .filter(|r| {
                    r.len() == 4
                        && r[2].as_deref().is_some_and(|k| {
                            k.eq_ignore_ascii_case("error") || k.eq_ignore_ascii_case("warning")
                        })
                })
                .map(|r| {
                    format!(
                        "{}: {}",
                        r[0].as_deref().unwrap_or(""),
                        r[3].as_deref().unwrap_or("")
                    )
                })
                .collect();
            if problems.is_empty() {
                ctx.flash(true, format!("{label}: {count} done."));
            } else {
                ctx.flash(false, problems.join("\n"));
            }
        }
    }
    Redirect::to(&back).into_response()
}

// ---- one table --------------------------------------------------------------

type TablePath = Path<(String, String, String, String)>;

/// Shared setup for table pages.
struct TableCtx {
    ctx: Ctx,
    t: Target,
    pool: Pool,
    db: String,
    schema: String,
    table: String,
    info: TableInfo,
}

impl TableCtx {
    async fn load(
        state: Arc<AppState>,
        sid: Sid,
        (conn, db, schema, table): (String, String, String, String),
    ) -> Result<TableCtx, Response> {
        let ctx = Ctx::new(state, sid);
        let t = ctx.target(&conn)?;
        let pool = ctx.pool(&t, Some(&db));
        let info = match pool.table_info(&schema, &table).await {
            Ok(i) if i.columns.is_empty() => {
                return Err(ctx.fail(StatusCode::NOT_FOUND, "Table not found."));
            }
            Ok(i) => i,
            Err(e) => return Err(ctx.fail(StatusCode::BAD_GATEWAY, &e)),
        };
        Ok(TableCtx {
            ctx,
            t,
            pool,
            db,
            schema,
            table,
            info,
        })
    }

    fn engine(&self) -> Engine {
        self.t.cfg.engine
    }

    async fn here(&self) -> Result<Here, Response> {
        self.ctx
            .here(
                &self.t,
                Some(&self.db),
                Some(&self.schema),
                Some(&self.table),
            )
            .await
    }

    fn scope(&self, read_only: bool) -> Scope {
        self.t.scope(&self.db, Some(&self.schema), read_only)
    }

    /// Back to the grid, in the state the user left it.
    fn grid_url(&self, ret: &str) -> String {
        let base = views::table_path(&self.t.id, &self.db, &self.schema, &self.table);
        let q = views::grid_query(&grid_from(&Form::parse(ret.as_bytes()), &self.info));
        if q.is_empty() {
            format!("{base}/data")
        } else {
            format!("{base}/data?{q}")
        }
    }

    fn select(&self, g: &Grid) -> String {
        sql::grid_select(
            self.engine(),
            &self.schema,
            &self.table,
            &self.info.typed_columns(),
            &self.info.primary_key,
            g,
            true,
        )
    }

    async fn count(&self, conds: &[Cond]) -> Result<u64, String> {
        let (sql, params) = sql::count(
            self.engine(),
            &self.schema,
            &self.table,
            &self.info.typed_columns(),
            conds,
        );
        let rows = self.pool.rows(sql, params).await?;
        Ok(rows
            .first()
            .and_then(|r| r[0].as_deref())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0))
    }

    /// Row keys from the form: JSON arrays with one text per key column.
    fn row_keys(&self, form: &Form) -> Result<Vec<Vec<String>>, String> {
        if let Some(reason) = self.info.no_row_key() {
            return Err(format!("Rows cannot be picked one by one: {reason}."));
        }
        let mut keys: Vec<Vec<String>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for r in form.all("row") {
            let key: Vec<String> =
                serde_json::from_str(&r).map_err(|_| "A row key is malformed.".to_string())?;
            if key.len() != self.info.primary_key.len() {
                return Err("A row key does not match the table's primary key.".into());
            }
            if seen.insert(key.clone()) {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return Err("Select at least one row.".into());
        }
        Ok(keys)
    }

    /// Read one row as text.
    async fn read_row(&self, key: &[String]) -> Result<Vec<Cell>, Response> {
        if self.info.no_row_key().is_some() || key.len() != self.info.primary_key.len() {
            return Err(self.ctx.fail(
                StatusCode::BAD_REQUEST,
                "Rows can only be edited in tables with a primary key.",
            ));
        }
        let sql = sql::select_rows(
            self.engine(),
            &self.schema,
            &self.table,
            &self.info.primary_key,
            &[key.to_vec()],
        );
        let mut out = self.pool.script(&self.scope(true), sql, 2).await;
        if let Some(e) = out.error {
            return Err(self.ctx.fail(StatusCode::BAD_GATEWAY, &e));
        }
        let rows = out.sets.pop().map(|s| s.rows).unwrap_or_default();
        let [row] = &rows[..] else {
            return Err(self.ctx.fail(StatusCode::NOT_FOUND, "Row not found."));
        };
        Ok(row.clone())
    }
}

/// Grid state from a query string, checked against the real columns.
fn grid_from(q: &Form, info: &TableInfo) -> Grid {
    let (ops, values) = (q.all("fo"), q.all("fv"));
    let conds = q
        .all("fc")
        .into_iter()
        .enumerate()
        .filter_map(|(i, col)| {
            let op = if col.is_empty() {
                Op::Contains
            } else {
                Op::parse(ops.get(i).map_or("", String::as_str))
            };
            let value = values.get(i).cloned().unwrap_or_default();
            // An empty "contains" matches everything; an unknown column is stale.
            let useful = op != Op::Contains || !value.is_empty();
            (useful && (col.is_empty() || info.column(&col).is_some())).then(|| Cond {
                col,
                value: if op.needs_value() {
                    value
                } else {
                    String::new()
                },
                op,
            })
        })
        .collect();
    Grid {
        conds,
        sort: q
            .get("sort")
            .filter(|s| info.column(s).is_some())
            .map(|s| (s.to_string(), q.get("dir") == Some("desc"))),
        page: q
            .get("page")
            .and_then(|s| s.parse().ok())
            .filter(|n| *n >= 1)
            .unwrap_or(1),
        limit: match q.get("limit") {
            Some("all") => None,
            Some(n) => Some(
                n.parse()
                    .ok()
                    .filter(|n| (1..=1000).contains(n))
                    .unwrap_or(views::DEFAULT_LIMIT),
            ),
            None => Some(views::DEFAULT_LIMIT),
        },
    }
}

pub async fn structure(State(state): St, Extension(sid): Ext, Path(p): TablePath) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let here = tri!(tc.here().await);
    let f = tc.ctx.frame(&tc.table, Some(here.clone()));
    html(views::structure(&f, &here, &tc.info)).into_response()
}

/// A table's data: runs the query that the grid controls describe, read-only.
pub async fn data(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let here = tri!(tc.here().await);
    let mut g = grid_from(&query(raw), &tc.info);
    let started = Instant::now();
    let total = tc.count(&g.conds).await;
    if let (Ok(n), Some(limit)) = (&total, g.limit) {
        g.page = g.page.min(n.div_ceil(limit).max(1));
    }
    let sql = tc.select(&g);
    let max_rows = g.limit.map_or(ALL_MAX_ROWS, |l| l as usize);
    let out = match &total {
        Ok(_) => tc.pool.script(&tc.scope(true), sql.clone(), max_rows).await,
        Err(e) => ScriptOutcome {
            error: Some(e.clone()),
            ..ScriptOutcome::default()
        },
    };
    let elapsed_ms = started.elapsed().as_millis();
    let mapped = match &out.sets[..] {
        [set] if !set.rows.is_empty() => tc.pool.map_result(&sql, set).await,
        _ => Err("there are no rows".into()),
    };
    let f = tc.ctx.frame(&tc.table, Some(here.clone()));
    html(views::workbench(
        &f,
        &here,
        &Workbench {
            sql: &sql,
            read_only: false,
            table: Some(TableGrid {
                info: &tc.info,
                grid: &g,
                total: total.unwrap_or(0),
            }),
            custom: false,
            outcome: Some(&out),
            mapped,
            explain: false,
            is_query: true,
            max_rows,
            elapsed_ms,
        },
    ))
    .into_response()
}

/// SQL typed on a table page.
pub async fn data_post(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db, schema, table)): TablePath,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    run_sql(&ctx, &conn, &db, Some(&schema), Some(&table), &form).await
}

/// Run what is in the editor and show the result below it.
async fn run_sql(
    ctx: &Ctx,
    conn: &str,
    db: &str,
    schema: Option<&str>,
    table: Option<&str>,
    form: &Form,
) -> Response {
    let t = tri!(ctx.target(conn));
    let engine = t.cfg.engine;
    let schema = schema.filter(|s| !s.is_empty());
    let pool = ctx.pool(&t, Some(db));
    let typed = form.get("sql").unwrap_or("").replace("\r\n", "\n");
    let read_only = form.get("read_only").is_some();
    let explain = form.get("explain").is_some();
    let started = Instant::now();
    let run = |sql: String, read_only: bool| {
        let (pool, scope) = (pool.clone(), t.scope(db, schema, read_only));
        async move { pool.script(&scope, sql, CONSOLE_MAX_ROWS).await }
    };
    let failed = |error: String| ScriptOutcome {
        error: Some(error),
        ..ScriptOutcome::default()
    };
    let out = if typed.trim().is_empty() {
        None
    } else if explain {
        // EXPLAIN covers only the first statement; a second one would run.
        Some(match parse::single_statement(&typed, engine) {
            Ok(()) => run(format!("{}{typed}", sql::explain_prefix(engine)), true).await,
            Err(why) => failed(format!("Cannot explain this query: {why}.")),
        })
    } else {
        Some(run(typed.clone(), read_only).await)
    };
    let elapsed_ms = started.elapsed().as_millis();
    let mapped = match out.as_ref().map(|o| (&o.error, &o.sets[..])) {
        Some((None, [set])) if !explain && !set.rows.is_empty() => {
            pool.map_result(&typed, set).await
        }
        Some((None, [_])) if explain => Err("this is a query plan".into()),
        Some((None, [_, _, ..])) => Err("it has more than one statement".into()),
        _ => Err("there are no rows".into()),
    };
    // After the run, so new and dropped tables show up in the sidebar.
    let here = tri!(ctx.here(&t, Some(db), schema, table).await);
    let f = ctx.frame(table.unwrap_or("SQL"), Some(here.clone()));
    html(views::workbench(
        &f,
        &here,
        &Workbench {
            sql: &typed,
            read_only,
            table: None,
            custom: true,
            outcome: out.as_ref(),
            mapped,
            explain,
            is_query: explain || parse::is_query(&typed, engine),
            max_rows: CONSOLE_MAX_ROWS,
            elapsed_ms,
        },
    ))
    .into_response()
}

// ---- row form -----------------------------------------------------------------

/// Insert when `keys` is empty, else edit.
async fn show_form(
    tc: &TableCtx,
    heading: &'static str,
    fields: Vec<Field<'_>>,
    keys: &[String],
    ret: &str,
    error: Option<&str>,
) -> Response {
    let here = tri!(tc.here().await);
    let f = tc.ctx.frame(&tc.table, Some(here.clone()));
    let page = views::row_form(
        &f,
        &here,
        &RowForm {
            heading,
            fields,
            keys,
            ret,
            error,
        },
    );
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    (status, html(page)).into_response()
}

pub async fn edit_get(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let q = query(raw);
    let keys = q.all("k");
    let ret = q.get("ret").unwrap_or("").to_string();
    let clone = q.get("clone").is_some();
    let row = if keys.is_empty() {
        None
    } else {
        Some(tri!(tc.read_row(&keys).await))
    };
    let editing = row.is_some() && !clone;
    let fields = tc
        .info
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let stored = row.as_ref().map(|r| r.get(i).cloned().flatten());
            // The server fills these in: auto-increment, identity, generated.
            let automatic = c.extra.contains("auto_increment")
                || c.extra.to_lowercase().contains("generated")
                || c.extra == "identity"
                || (c.default.is_some() && tc.info.primary_key.contains(&c.name));
            let mode = match &stored {
                Some(_) if clone && automatic => "default",
                Some(None) => "null",
                Some(Some(_)) => "value",
                None if automatic || c.default.is_some() => "default",
                None if c.nullable => "null",
                None => "value",
            };
            Field {
                column: c,
                mode,
                value: stored.clone().flatten().unwrap_or_default(),
                original: stored.filter(|_| editing),
            }
        })
        .collect();
    let heading = match (&row, clone) {
        (None, _) => "New row",
        (_, true) => "Clone row",
        _ => "Edit row",
    };
    show_form(
        &tc,
        heading,
        fields,
        if editing { &keys } else { &[] },
        &ret,
        None,
    )
    .await
}

/// Browsers send textarea line breaks as CRLF. Keep LF when the original had no CR.
fn normalize_newlines(new: String, original: Option<&str>) -> String {
    if new.contains("\r\n") && !original.is_some_and(|o| o.contains('\r')) {
        new.replace("\r\n", "\n")
    } else {
        new
    }
}

pub async fn save(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    body: Bytes,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let form = Form::parse(&body);
    tri!(tc.ctx.check_csrf(&form));
    let is_new = form.get("_new").is_some();
    let keys = form.all("k");
    let ret = form.get("ret").unwrap_or("").to_string();
    if !is_new && (tc.info.no_row_key().is_some() || keys.len() != tc.info.primary_key.len()) {
        return tc.ctx.fail(
            StatusCode::BAD_REQUEST,
            "Rows can only be edited in tables with a primary key.",
        );
    }

    let mut cols = Vec::new();
    let mut params: Vec<Cell> = Vec::new();
    let mut fields = Vec::new();
    for (i, c) in tc.info.columns.iter().enumerate() {
        let mode = form.get(&format!("m.{i}"));
        let typed = form.get(&format!("v.{i}"));
        // The original value travels percent-encoded so the browser cannot rewrite it.
        let original: Option<Cell> = if form.get(&format!("on.{i}")).is_some() {
            Some(None)
        } else {
            form.get(&format!("o.{i}")).map(|o| {
                Some(
                    percent_encoding::percent_decode_str(o)
                        .decode_utf8_lossy()
                        .into_owned(),
                )
            })
        };
        let value = normalize_newlines(
            typed.unwrap_or("").to_string(),
            original.as_ref().and_then(|o| o.as_deref()),
        );
        let mode = match mode {
            Some("default") if is_new => "default",
            Some("null") => "null",
            _ => "value",
        };
        let new: Option<Cell> = match mode {
            "default" => None,
            "null" => Some(None),
            _ => Some(Some(value.clone())),
        };
        // Columns missing from the form, binary ones and unchanged ones stay as they are.
        let absent = typed.is_none() && form.get(&format!("m.{i}")).is_none();
        if let Some(new) = new
            && !absent
            && !c.is_binary()
            && (is_new || original.as_ref() != Some(&new))
        {
            cols.push(tc.info.typed(&c.name));
            params.push(new);
        }
        fields.push(Field {
            column: c,
            mode,
            value,
            original,
        });
    }

    let e = tc.engine();
    let result = if is_new {
        let sql = sql::insert(e, &tc.schema, &tc.table, &cols);
        tc.pool
            .write(sql, params, 1, 1)
            .await
            .map(|_| "Row inserted.")
    } else if cols.is_empty() {
        Ok("Nothing changed.")
    } else {
        let sql = sql::update(e, &tc.schema, &tc.table, &cols, &tc.info.typed_pk());
        params.extend(keys.iter().cloned().map(Some));
        // MySQL can count only rows whose values really changed, so 0 is fine there.
        let min = if e == Engine::Mysql { 0 } else { 1 };
        tc.pool
            .write(sql, params, min, 1)
            .await
            .map(|_| "Row saved.")
    };
    match result {
        Ok(msg) => {
            tc.ctx.flash(true, msg);
            Redirect::to(&tc.grid_url(&ret)).into_response()
        }
        Err(err) => {
            let heading = if is_new { "New row" } else { "Edit row" };
            show_form(&tc, heading, fields, &keys, &ret, Some(&err)).await
        }
    }
}

// ---- row actions ----------------------------------------------------------------

/// Delete the picked rows (`row`), or with `all=1` every row that matches the
/// grid state in `ret`, provided that is still exactly `expect` rows.
pub async fn rows_delete(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let form = Form::parse(&body);
    tri!(tc.ctx.check_csrf(&form));
    let ret = form.get("ret").unwrap_or("").to_string();
    let back = tc.grid_url(&ret);
    // The page's script wants the outcome as text; a plain form gets pages.
    let scripted = headers.contains_key("x-layers");
    let refuse = |msg: &str| {
        if scripted {
            (StatusCode::UNPROCESSABLE_ENTITY, msg.to_string()).into_response()
        } else {
            tc.ctx.fail(StatusCode::UNPROCESSABLE_ENTITY, msg)
        }
    };
    let all = form.get("all") == Some("1");
    let keys = if all {
        vec![]
    } else {
        match tc.row_keys(&form) {
            Ok(k) => k,
            Err(e) => return refuse(&e),
        }
    };
    let expect: Option<u64> = form.get("expect").and_then(|s| s.parse().ok());
    if form.get("confirmed") != Some("1") {
        let f = tc.ctx.frame("Confirm", None);
        let n = if all {
            expect.unwrap_or(0)
        } else {
            keys.len() as u64
        };
        let question = match n {
            1 => format!("Delete 1 row from {}?", tc.table),
            n => format!("Delete {} rows from {}?", views::thousands(n), tc.table),
        };
        let shown: Vec<String> = keys
            .iter()
            .take(20)
            .map(|k| {
                let parts: Vec<String> = tc
                    .info
                    .primary_key
                    .iter()
                    .zip(k)
                    .map(|(c, v)| format!("{c} = {v}"))
                    .collect();
                parts.join(", ")
            })
            .collect();
        let url = format!(
            "{}/rows/delete",
            views::table_path(&tc.t.id, &tc.db, &tc.schema, &tc.table)
        );
        return html(views::confirm_page(
            &f, &question, &shown, &url, &form.0, &back,
        ))
        .into_response();
    }
    let result = if all {
        let Some(expect) = expect else {
            return refuse("The number of rows to delete is missing.");
        };
        let g = grid_from(&Form::parse(ret.as_bytes()), &tc.info);
        let (sql, params) = sql::delete_matching(
            tc.engine(),
            &tc.schema,
            &tc.table,
            &tc.info.typed_columns(),
            &g.conds,
        );
        tc.pool.write(sql, params, expect, expect).await
    } else {
        let sql = sql::delete(tc.engine(), &tc.schema, &tc.table, &tc.info.typed_pk());
        let keys = keys
            .into_iter()
            .map(|k| k.into_iter().map(Some).collect())
            .collect();
        tc.pool.write_each(&sql, keys).await
    };
    match result {
        Ok(n) => {
            let msg = match n {
                1 => "1 row deleted.".to_string(),
                n => format!("{} rows deleted.", views::thousands(n)),
            };
            if scripted {
                return msg.into_response();
            }
            tc.ctx.flash(true, msg);
            Redirect::to(&back).into_response()
        }
        Err(e) => refuse(&e),
    }
}

fn csv_response(
    name: &str,
    rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
) -> Response {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let disposition = format!("attachment; filename=\"{safe}.csv\"");
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

fn stream_csv(name: &str, pool: Pool, scope: Scope, sql: String, header: Vec<String>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move { pool.script_csv(scope, sql, header, tx).await });
    csv_response(name, rx)
}

fn header_of(info: &TableInfo) -> Vec<String> {
    info.columns.iter().map(|c| c.name.clone()).collect()
}

/// The picked rows as CSV.
pub async fn rows_export(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    body: Bytes,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let form = Form::parse(&body);
    tri!(tc.ctx.check_csrf(&form));
    let keys = match tc.row_keys(&form) {
        Ok(k) => k,
        Err(e) => return tc.ctx.fail(StatusCode::UNPROCESSABLE_ENTITY, &e),
    };
    let sql = sql::select_rows(
        tc.engine(),
        &tc.schema,
        &tc.table,
        &tc.info.primary_key,
        &keys,
    );
    stream_csv(
        &tc.table,
        tc.pool.clone(),
        tc.scope(true),
        sql,
        header_of(&tc.info),
    )
}

/// Every row that matches the grid's filter, in the grid's order.
pub async fn export_table(
    State(state): St,
    Extension(sid): Ext,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let g = Grid {
        page: 1,
        limit: None,
        ..grid_from(&query(raw), &tc.info)
    };
    // The file's own columns only, not the hidden key the grid shows.
    let sql = sql::grid_select(
        tc.engine(),
        &tc.schema,
        &tc.table,
        &tc.info.typed_columns(),
        &tc.info.primary_key,
        &g,
        false,
    );
    stream_csv(
        &tc.table,
        tc.pool.clone(),
        tc.scope(true),
        sql,
        header_of(&tc.info),
    )
}

// ---- free SQL ---------------------------------------------------------------

pub async fn sql_get(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let q = query(raw);
    run_sql(
        &ctx,
        &conn,
        &db,
        q.get("schema").or(Some("public")),
        None,
        &Form(vec![]),
    )
    .await
}

pub async fn sql_post(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    run_sql(&ctx, &conn, &db, form.get("schema"), None, &form).await
}

pub async fn sql_export(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let typed = form.get("sql").unwrap_or("").to_string();
    if typed.trim().is_empty() {
        return ctx.fail(StatusCode::BAD_REQUEST, "No SQL to export.");
    }
    let scope = t.scope(&db, form.get("schema"), true);
    stream_csv("query", ctx.pool(&t, Some(&db)), scope, typed, vec![])
}

// ---- storage ----------------------------------------------------------------

/// Sizes, growth, free space and server facts for one database.
pub async fn storage(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let ctx = Ctx::new(state.clone(), sid);
    let t = tri!(ctx.target(&conn));
    let q = query(raw);
    let schema = match t.cfg.engine {
        Engine::Postgres => q.get("schema").unwrap_or("public").to_string(),
        Engine::Mysql => db.clone(),
        Engine::Sqlite => "main".into(),
    };
    let here = tri!(ctx.here(&t, Some(&db), Some(&schema), None).await);
    let pool = ctx.pool(&t, Some(&db));
    let engine = t.cfg.engine;
    let saved = !t.id.starts_with('~');
    let show_host = state.extras.host_info;
    let path = t.cfg.path.clone();

    let volume = async {
        let tables = pool.table_sizes(&db, path.as_deref()).await?;
        let total = pool.database_size(&db).await?;
        Ok::<_, String>(storage::Volume::from_tables(
            tables,
            total,
            engine == Engine::Postgres,
        ))
    };
    let dbs = async {
        match engine {
            Engine::Sqlite => storage::Panel::Missing("one file holds one database".into()),
            _ => storage::Panel::from_result(pool.database_sizes().await),
        }
    };
    let pages = async {
        match engine {
            Engine::Sqlite => pool.sqlite_pages().await.ok(),
            _ => None,
        }
    };
    let history = async {
        match (&state.extras.history, saved) {
            (Some(store), true) => {
                let series = store.series(&t.cfg.name, &db).await;
                let ends = store.ends(&t.cfg.name, &db).await;
                Some((series, ends))
            }
            _ => None,
        }
    };
    let host = async {
        if !show_host {
            return (None, None);
        }
        let p = path.clone();
        tokio::task::spawn_blocking(move || {
            (
                Some(storage::host()),
                p.as_deref().and_then(storage::disk_of),
            )
        })
        .await
        .unwrap_or((None, None))
    };
    let (volume, dbs, pages, facts, history, (host, file_disk)) =
        tokio::join!(volume, dbs, pages, pool.server_facts(&t.cfg), history, host);
    let volume = storage::Panel::from_result(volume);
    let free = storage::free_space(engine, volume.ready(), pages, file_disk);
    let history = history.map(|(series, ends)| views::History {
        series: series.unwrap_or_default(),
        ends: ends.ok().flatten(),
    });
    let f = ctx.frame("Storage", Some(here.clone()));
    html(views::storage(
        &f,
        &here,
        &views::StoragePage {
            volume,
            dbs,
            free,
            facts,
            history,
            history_ready: state.extras.history.is_some() && saved,
            sampling: state.extras.sample_every,
            host,
            schema,
        },
    ))
    .into_response()
}

/// Tables and their foreign keys as a drawing. Reads the catalog only.
pub async fn graph(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let q = query(raw);
    let schema = match t.cfg.engine {
        Engine::Postgres => q.get("schema").unwrap_or("public").to_string(),
        Engine::Mysql => db.clone(),
        Engine::Sqlite => "main".into(),
    };
    let ask = Ask::parse(&q, schema.clone());
    let here = ctx.here(&t, Some(&db), Some(&schema), ask.table.as_deref());
    let pool = ctx.pool(&t, Some(&db));
    let (here, relations) = tokio::join!(here, pool.relations(&schema));
    let here = tri!(here);
    let ready = match storage::Panel::from_result(relations) {
        storage::Panel::Ready(r) => {
            let graph = Graph::build(r, ask.guess);
            let Some(scene) = Scene::build(&graph, &ask) else {
                return ctx.fail(StatusCode::NOT_FOUND, "Table not found.");
            };
            storage::Panel::Ready(Ready { graph, scene })
        }
        storage::Panel::Denied => storage::Panel::Denied,
        storage::Panel::Missing(e) => storage::Panel::Missing(e),
    };
    if let (Some("1"), Some(r)) = (q.get("svg"), ready.ready()) {
        let name = ask.table.as_deref().unwrap_or(&schema);
        let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
        let name: String = name.chars().map(safe).collect();
        return (
            [
                (header::CONTENT_TYPE, "image/svg+xml".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}-graph.svg\""),
                ),
            ],
            graph_page::svg_file(&r.graph, &r.scene, &ask),
        )
            .into_response();
    }
    let f = ctx.frame("Graph", Some(here.clone()));
    html(graph_page::graph(&f, &here, &ask, &ready)).into_response()
}

/// Record one size snapshot now. Reads the catalog; writes only the history file.
pub async fn snapshot(
    State(state): St,
    Extension(sid): Ext,
    Path((conn, db)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state.clone(), sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let t = tri!(ctx.target(&conn));
    let back = views::storage_path(
        &t.id,
        &db,
        form.get("schema")
            .filter(|_| t.cfg.engine == Engine::Postgres),
    );
    if t.id.starts_with('~') {
        ctx.flash(
            false,
            "Size history is kept for connections in the config file only.",
        );
    } else {
        match crate::record_snapshot(&state, &t.cfg, &db).await {
            Ok(()) => ctx.flash(true, "Snapshot recorded."),
            Err(e) => ctx.flash(false, format!("No snapshot: {e}")),
        }
    }
    Redirect::to(&back).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repeated_keys() {
        let f = Form::parse(b"k=1&k=a%20b&_csrf=x&v.0=%3Cb%3E");
        assert_eq!(f.all("k"), vec!["1", "a b"]);
        assert_eq!(f.get("v.0"), Some("<b>"));
        assert_eq!(f.get("missing"), None);
    }

    #[test]
    fn normalizes_textarea_newlines() {
        assert_eq!(normalize_newlines("a\r\nb".into(), Some("a\nb")), "a\nb");
        assert_eq!(normalize_newlines("a\r\nb".into(), None), "a\nb");
        assert_eq!(
            normalize_newlines("a\r\nb".into(), Some("x\r\ny")),
            "a\r\nb"
        );
    }
}
