//! Request handlers.

use crate::AppState;
use crate::config::{ConnConfig, Engine};
use crate::db::{Cell, GridQuery, Pool, TableInfo};
use crate::session::{Session, Sid, eq_secret, random_token, set_cookie_header};
use crate::sql::{self, Filter};
use crate::views::{self, Crumbs, Page};
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use std::sync::Arc;
use std::time::Instant;

type St = State<Arc<AppState>>;
const PAGE_SIZE: u64 = 50;
const CONSOLE_MAX_ROWS: usize = 1000;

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

    fn page(&self, title: impl Into<String>, crumbs: Crumbs) -> Page<'_> {
        Page {
            title: title.into(),
            crumbs,
            csrf: &self.csrf,
            token_gate: self.state.token.is_some(),
        }
    }

    fn fail(&self, status: StatusCode, crumbs: Crumbs, msg: &str) -> Response {
        let p = self.page("Error", crumbs);
        (status, Html(views::error_page(&p, msg).into_string())).into_response()
    }

    /// Every POST must carry the session's CSRF token.
    fn check_csrf(&self, form: &Form) -> Result<(), Response> {
        match form.get("_csrf") {
            Some(t) if !self.csrf.is_empty() && eq_secret(t, &self.csrf) => Ok(()),
            _ => Err(self.fail(
                StatusCode::FORBIDDEN,
                Crumbs::default(),
                "The form expired or came from another site (CSRF check failed). Reload the page and try again.",
            )),
        }
    }

    /// Look up a saved connection by name, or a session connection by `~id`.
    fn target(&self, id: &str) -> Result<Target, Response> {
        let found = if let Some(manual) = id.strip_prefix('~') {
            let sessions = self.state.sessions.lock().unwrap();
            sessions.get(&self.sid).and_then(|s| {
                s.manual
                    .iter()
                    .find(|(mid, _)| mid == manual)
                    .map(|(mid, c)| Target {
                        id: id.to_string(),
                        cfg: c.clone(),
                        pool_key: format!("s:{}:{mid}", self.sid),
                    })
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
                Crumbs::default(),
                "Unknown connection. Session connections are forgotten when the server restarts.",
            )
        })
    }

    /// Pool for a database. PostgreSQL needs one pool per database; MySQL
    /// shares one pool per server and qualifies names instead.
    fn pool(&self, t: &Target, db: Option<&str>) -> Pool {
        let db = match t.cfg.engine {
            Engine::Postgres => Some(
                db.map(str::to_string)
                    .or_else(|| t.cfg.database.clone())
                    .unwrap_or_else(|| "postgres".into()),
            ),
            Engine::Mysql => t.cfg.database.clone(),
        };
        let key = format!("{}\u{0}{}", t.pool_key, db.as_deref().unwrap_or(""));
        let mut pools = self.state.pools.lock().unwrap();
        pools
            .entry(key)
            .or_insert_with(|| Pool::new(&t.cfg, db.as_deref()))
            .clone()
    }
}

struct Target {
    id: String,
    cfg: ConnConfig,
    pool_key: String,
}

impl Target {
    fn crumbs(&self) -> Crumbs {
        Crumbs {
            conn: Some((self.id.clone(), self.cfg.name.clone())),
            engine: Some(self.cfg.engine),
            ..Crumbs::default()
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

fn html(m: maud::Html) -> Response {
    Html(m.into_string()).into_response()
}

// ---- static assets --------------------------------------------------------

const CSS: &str = include_str!("../assets/app.css");
const JS: &str = include_str!("../assets/app.js");

fn asset(body: &'static str, kind: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

pub async fn css() -> Response {
    asset(CSS, "text/css; charset=utf-8")
}

pub async fn js() -> Response {
    asset(JS, "text/javascript; charset=utf-8")
}

// ---- home, login, manual connections -------------------------------------

pub async fn home(State(state): St, Extension(sid): Extension<Sid>) -> Response {
    let ctx = Ctx::new(state, sid);
    let manual = session_manual(&ctx);
    let p = ctx.page("Connections", Crumbs::default());
    html(views::home(&p, &ctx.state.connections, &manual, None))
}

fn session_manual(ctx: &Ctx) -> Vec<(String, ConnConfig)> {
    ctx.state
        .sessions
        .lock()
        .unwrap()
        .get(&ctx.sid)
        .map(|s| s.manual.clone())
        .unwrap_or_default()
}

pub async fn login_get(State(state): St, Extension(sid): Extension<Sid>) -> Response {
    let ctx = Ctx::new(state, sid);
    if ctx.state.token.is_none() {
        return Redirect::to("/").into_response();
    }
    html(views::login(None, &ctx.csrf))
}

pub async fn login_post(State(state): St, Extension(sid): Extension<Sid>, body: Bytes) -> Response {
    let ctx = Ctx::new(state, sid);
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let Some(token) = ctx.state.token.clone() else {
        return Redirect::to("/").into_response();
    };
    if !eq_secret(form.get("token").unwrap_or(""), &token) {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        return (
            StatusCode::UNAUTHORIZED,
            Html(views::login(Some("Wrong token."), &ctx.csrf).into_string()),
        )
            .into_response();
    }
    // New session id and CSRF token after login.
    let new_sid = random_token();
    {
        let mut sessions = ctx.state.sessions.lock().unwrap();
        let mut s = sessions.remove(&ctx.sid).unwrap_or_else(|| Session {
            csrf: String::new(),
            authed: false,
            manual: Vec::new(),
            last_seen: Instant::now(),
        });
        s.authed = true;
        s.csrf = random_token();
        sessions.insert(new_sid.clone(), s);
    }
    let mut resp = Redirect::to("/").into_response();
    resp.headers_mut()
        .append(header::SET_COOKIE, set_cookie_header(&new_sid));
    resp
}

pub async fn logout(State(state): St, Extension(sid): Extension<Sid>, body: Bytes) -> Response {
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
        let manual = session_manual(&ctx);
        let p = ctx.page("Connections", Crumbs::default());
        (
            StatusCode::BAD_REQUEST,
            Html(views::home(&p, &ctx.state.connections, &manual, Some(msg)).into_string()),
        )
            .into_response()
    };
    let Some(engine) = Engine::parse(form.get("engine").unwrap_or("")) else {
        return fail("Choose an engine.");
    };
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
    };
    cfg.name = format!("{}@{}:{}", cfg.user, cfg.host, cfg.port());
    // Try it before keeping it.
    let probe = Pool::new(
        &cfg,
        cfg.database.as_deref().or(match engine {
            Engine::Postgres => Some("postgres"),
            Engine::Mysql => None,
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
    Extension(sid): Extension<Sid>,
    Path(conn): Path<String>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let pool = ctx.pool(&t, None);
    let dbs = match pool.databases().await {
        Ok(d) => d,
        Err(e) => return ctx.fail(StatusCode::BAD_GATEWAY, t.crumbs(), &e),
    };
    let (heading, items): (&str, Vec<(String, String)>) = match t.cfg.engine {
        Engine::Postgres => (
            "Databases",
            dbs.into_iter()
                .map(|d| {
                    let h = views::db_path(&t.id, &d);
                    (d, h)
                })
                .collect(),
        ),
        Engine::Mysql => (
            "Databases",
            dbs.into_iter()
                .map(|d| {
                    let h = views::schema_path(&t.id, &d, &d);
                    (d, h)
                })
                .collect(),
        ),
    };
    let p = ctx.page(t.cfg.name.clone(), t.crumbs());
    html(views::list_page(&p, heading, &items, None))
}

pub async fn db_root(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path((conn, db)): Path<(String, String)>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    if t.cfg.engine == Engine::Mysql {
        return Redirect::to(&views::schema_path(&t.id, &db, &db)).into_response();
    }
    let mut crumbs = t.crumbs();
    crumbs.db = Some(db.clone());
    let pool = ctx.pool(&t, Some(&db));
    let schemas = match pool.schemas().await {
        Ok(s) => s,
        Err(e) => return ctx.fail(StatusCode::BAD_GATEWAY, crumbs, &e),
    };
    let items: Vec<(String, String)> = schemas
        .into_iter()
        .map(|s| {
            let h = views::schema_path(&t.id, &db, &s);
            (s, h)
        })
        .collect();
    let p = ctx.page(db.clone(), crumbs);
    html(views::list_page(&p, "Schemas", &items, None))
}

pub async fn schema_root(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path((conn, db, schema)): Path<(String, String, String)>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let mut crumbs = t.crumbs();
    crumbs.db = Some(db.clone());
    crumbs.schema = Some(schema.clone());
    let pool = ctx.pool(&t, Some(&db));
    let tables = match pool.tables(&schema).await {
        Ok(v) => v,
        Err(e) => return ctx.fail(StatusCode::BAD_GATEWAY, crumbs, &e),
    };
    let p = ctx.page(schema.clone(), crumbs);
    html(views::tables(
        &p,
        &views::schema_path(&t.id, &db, &schema),
        &tables,
    ))
}

/// Shared setup for table pages.
struct TableCtx {
    ctx: Ctx,
    t: Target,
    pool: Pool,
    db: String,
    schema: String,
    table: String,
    info: TableInfo,
    crumbs: Crumbs,
}

impl TableCtx {
    async fn load(
        state: Arc<AppState>,
        sid: Sid,
        (conn, db, schema, table): (String, String, String, String),
    ) -> Result<TableCtx, Response> {
        let ctx = Ctx::new(state, sid);
        let t = ctx.target(&conn)?;
        let mut crumbs = t.crumbs();
        crumbs.db = Some(db.clone());
        crumbs.schema = Some(schema.clone());
        crumbs.table = Some(table.clone());
        let pool = ctx.pool(&t, Some(&db));
        let info = match pool.table_info(&schema, &table).await {
            Ok(i) if i.columns.is_empty() => {
                return Err(ctx.fail(StatusCode::NOT_FOUND, crumbs, "Table not found."));
            }
            Ok(i) => i,
            Err(e) => return Err(ctx.fail(StatusCode::BAD_GATEWAY, crumbs, &e)),
        };
        Ok(TableCtx {
            ctx,
            t,
            pool,
            db,
            schema,
            table,
            info,
            crumbs,
        })
    }

    fn base(&self) -> String {
        views::table_path(&self.t.id, &self.db, &self.schema, &self.table)
    }

    fn page(&self) -> Page<'_> {
        self.ctx.page(self.table.clone(), self.crumbs.clone())
    }

    fn engine(&self) -> Engine {
        self.t.cfg.engine
    }
}

type TablePath = Path<(String, String, String, String)>;

pub async fn structure(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    html(views::structure(&tc.page(), &tc.base(), &tc.info))
}

/// Sort and filter from the query string, checked against the real columns.
fn grid_params(q: &Form, info: &TableInfo) -> (Option<(String, bool)>, String, String) {
    let sort = q
        .get("sort")
        .filter(|s| info.column(s).is_some())
        .map(|s| (s.to_string(), q.get("dir") == Some("desc")));
    let fcol = q
        .get("fcol")
        .filter(|s| info.column(s).is_some())
        .unwrap_or("")
        .to_string();
    let fval = q.get("fval").unwrap_or("").to_string();
    (sort, fcol, fval)
}

fn filter_of(fcol: &str, fval: &str) -> Option<Filter> {
    if fval.is_empty() {
        None
    } else if fcol.is_empty() {
        Some(Filter::Any)
    } else {
        Some(Filter::Column(fcol.to_string()))
    }
}

pub async fn data(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let q = query(raw);
    let page: u64 = q
        .get("page")
        .and_then(|s| s.parse().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(1);
    let (sort, fcol, fval) = grid_params(&q, &tc.info);
    let columns = tc.info.column_names();
    let gq = GridQuery {
        engine: tc.engine(),
        schema: &tc.schema,
        table: &tc.table,
        columns: &columns,
        filter: filter_of(&fcol, &fval),
        filter_value: (!fval.is_empty()).then(|| fval.clone()),
        sort: sort.as_ref().map(|(s, d)| (s.as_str(), *d)),
        limit: PAGE_SIZE,
        offset: (page - 1).saturating_mul(PAGE_SIZE),
    };
    let (total, rows, error) = match tc.pool.page(&gq).await {
        Ok((t, r)) => (t, r, None),
        Err(e) => (0, vec![], Some(e)),
    };
    let message = match q.get("msg") {
        Some("saved") => Some("Row saved."),
        Some("inserted") => Some("Row inserted."),
        Some("deleted") => Some("Row deleted."),
        Some("nochange") => Some("Nothing changed."),
        _ => None,
    };
    let view = views::GridView {
        base: tc.base(),
        info: &tc.info,
        rows: &rows,
        total,
        page,
        page_size: PAGE_SIZE,
        sort,
        fcol,
        fval,
        message,
        error: error.as_deref(),
    };
    html(views::grid(&tc.page(), &view))
}

pub async fn edit_get(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let keys = query(raw).all("k");
    if keys.is_empty() {
        return html(views::edit(
            &tc.page(),
            &views::EditView {
                base: tc.base(),
                info: &tc.info,
                row: None,
                shown: None,
                keys: &[],
                error: None,
            },
        ));
    }
    if tc.info.primary_key.is_empty() || keys.len() != tc.info.primary_key.len() {
        return tc.ctx.fail(
            StatusCode::BAD_REQUEST,
            tc.crumbs.clone(),
            "This table has no primary key, or the key does not match it.",
        );
    }
    let sql = sql::select_one(
        tc.engine(),
        &tc.schema,
        &tc.table,
        &tc.info.column_names(),
        &tc.info.typed_pk(),
    );
    let row = match tc
        .pool
        .rows(sql, keys.iter().cloned().map(Some).collect())
        .await
    {
        Ok(mut r) if !r.is_empty() => r.swap_remove(0),
        Ok(_) => {
            return tc
                .ctx
                .fail(StatusCode::NOT_FOUND, tc.crumbs.clone(), "Row not found.");
        }
        Err(e) => return tc.ctx.fail(StatusCode::BAD_GATEWAY, tc.crumbs.clone(), &e),
    };
    html(views::edit(
        &tc.page(),
        &views::EditView {
            base: tc.base(),
            info: &tc.info,
            row: Some(&row),
            shown: None,
            keys: &keys,
            error: None,
        },
    ))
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
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
    body: Bytes,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let form = Form::parse(&body);
    tri!(tc.ctx.check_csrf(&form));
    let is_new = form.get("_new").is_some();
    let keys = form.all("k");
    if !is_new && (tc.info.primary_key.is_empty() || keys.len() != tc.info.primary_key.len()) {
        return tc.ctx.fail(
            StatusCode::BAD_REQUEST,
            tc.crumbs.clone(),
            "Rows can only be edited in tables with a primary key.",
        );
    }

    let mut cols = Vec::new();
    let mut params: Vec<Cell> = Vec::new();
    let mut shown: Vec<Cell> = Vec::new();
    let mut originals: Vec<Cell> = Vec::new();
    for (i, c) in tc.info.columns.iter().enumerate() {
        let mode_field = form.get(&format!("m.{i}"));
        let value_field = form.get(&format!("v.{i}"));
        if mode_field.is_none() && value_field.is_none() {
            // Column not in the form: leave it alone.
            shown.push(None);
            originals.push(None);
            continue;
        }
        let mode = mode_field.unwrap_or("value");
        let orig_null = form.get(&format!("on.{i}")).is_some();
        // The original value travels percent-encoded so the browser cannot rewrite it.
        let orig_owned: Option<String> = form.get(&format!("o.{i}")).map(|o| {
            percent_encoding::percent_decode_str(o)
                .decode_utf8_lossy()
                .into_owned()
        });
        let orig = orig_owned.as_deref();
        originals.push(if orig_null {
            None
        } else {
            Some(orig.unwrap_or("").to_string())
        });
        let raw = form.get(&format!("v.{i}")).unwrap_or("").to_string();
        let value = normalize_newlines(raw, orig);
        let new: Option<Cell> = match mode {
            "default" if is_new => None,
            "null" => Some(None),
            _ => Some(Some(value.clone())),
        };
        shown.push(match mode {
            "null" => None,
            _ => Some(value),
        });
        let Some(new) = new else { continue };
        if !is_new {
            let unchanged = match &new {
                None => orig_null,
                Some(v) => !orig_null && Some(v.as_str()) == orig,
            };
            if unchanged {
                continue;
            }
        }
        cols.push(tc.info.typed(&c.name));
        params.push(new);
    }

    let e = tc.engine();
    let result = if is_new {
        let sql = sql::insert(e, &tc.schema, &tc.table, &cols);
        tc.pool.write(sql, params, 1, 1).await.map(|_| "inserted")
    } else {
        if cols.is_empty() {
            return Redirect::to(&format!("{}/data?msg=nochange", tc.base())).into_response();
        }
        let sql = sql::update(e, &tc.schema, &tc.table, &cols, &tc.info.typed_pk());
        params.extend(keys.iter().cloned().map(Some));
        // MySQL counts only rows whose values really changed, so 0 is fine there.
        let min = if e == Engine::Mysql { 0 } else { 1 };
        tc.pool
            .write(sql, params, min, 1)
            .await
            .map(|n| if n == 0 { "nochange" } else { "saved" })
    };
    match result {
        Ok(msg) => Redirect::to(&format!("{}/data?msg={msg}", tc.base())).into_response(),
        Err(err) => {
            let originals_ref: Option<&[Cell]> = (!is_new).then_some(&originals[..]);
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Html(
                    views::edit(
                        &tc.page(),
                        &views::EditView {
                            base: tc.base(),
                            info: &tc.info,
                            row: originals_ref,
                            shown: Some(&shown),
                            keys: &keys,
                            error: Some(&err),
                        },
                    )
                    .into_string(),
                ),
            )
                .into_response()
        }
    }
}

pub async fn delete(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
    body: Bytes,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let form = Form::parse(&body);
    tri!(tc.ctx.check_csrf(&form));
    let keys = form.all("k");
    if tc.info.primary_key.is_empty() || keys.len() != tc.info.primary_key.len() {
        return tc.ctx.fail(
            StatusCode::BAD_REQUEST,
            tc.crumbs.clone(),
            "Rows can only be deleted in tables with a primary key.",
        );
    }
    let sql = sql::delete(tc.engine(), &tc.schema, &tc.table, &tc.info.typed_pk());
    match tc
        .pool
        .write(sql, keys.into_iter().map(Some).collect(), 1, 1)
        .await
    {
        Ok(_) => Redirect::to(&format!("{}/data?msg=deleted", tc.base())).into_response(),
        Err(e) => tc
            .ctx
            .fail(StatusCode::UNPROCESSABLE_ENTITY, tc.crumbs.clone(), &e),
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

pub async fn export_table(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path(p): TablePath,
    RawQuery(raw): RawQuery,
) -> Response {
    let tc = tri!(TableCtx::load(state, sid, p).await);
    let q = query(raw);
    let (sort, fcol, fval) = grid_params(&q, &tc.info);
    let columns = tc.info.column_names();
    let gq = GridQuery {
        engine: tc.engine(),
        schema: &tc.schema,
        table: &tc.table,
        columns: &columns,
        filter: filter_of(&fcol, &fval),
        filter_value: (!fval.is_empty()).then(|| fval.clone()),
        sort: sort.as_ref().map(|(s, d)| (s.as_str(), *d)),
        limit: 0,
        offset: 0,
    };
    let (sql, binds) = sql::select(&gq.select(None, 0));
    let params = gq.filter_params(binds);
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let pool = tc.pool.clone();
    let header = columns.clone();
    tokio::spawn(async move { pool.table_csv(sql, params, header, tx).await });
    csv_response(&tc.table, rx)
}

// ---- SQL console ----------------------------------------------------------

async fn console(ctx: &Ctx, t: &Target, db: &str, form: Option<&Form>) -> Response {
    let mut crumbs = t.crumbs();
    crumbs.db = Some(db.to_string());
    let action = views::sql_path(&t.id, db);
    let sql_text = form.and_then(|f| f.get("sql")).unwrap_or("").to_string();
    let read_only = form.is_some_and(|f| f.get("read_only").is_some());
    let mut outcome = crate::db::ScriptOutcome::default();
    let mut elapsed = None;
    let ran = form.is_some() && !sql_text.trim().is_empty();
    if ran {
        let pool = ctx.pool(t, Some(db));
        let started = Instant::now();
        let use_db = (t.cfg.engine == Engine::Mysql).then_some(db);
        outcome = pool
            .script(use_db, sql_text.clone(), read_only, CONSOLE_MAX_ROWS)
            .await;
        elapsed = Some(started.elapsed().as_millis());
    }
    let p = ctx.page("SQL", crumbs);
    html(views::sql_console(
        &p,
        &views::SqlView {
            action,
            sql: &sql_text,
            read_only,
            sets: &outcome.sets,
            error: outcome.error.as_deref(),
            ran,
            max_rows: CONSOLE_MAX_ROWS,
            elapsed_ms: elapsed,
        },
    ))
}

pub async fn sql_get(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path((conn, db)): Path<(String, String)>,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    console(&ctx, &t, &db, None).await
}

pub async fn sql_post(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path((conn, db)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    console(&ctx, &t, &db, Some(&form)).await
}

pub async fn sql_export(
    State(state): St,
    Extension(sid): Extension<Sid>,
    Path((conn, db)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let ctx = Ctx::new(state, sid);
    let t = tri!(ctx.target(&conn));
    let form = Form::parse(&body);
    tri!(ctx.check_csrf(&form));
    let sql_text = form.get("sql").unwrap_or("").to_string();
    if sql_text.trim().is_empty() {
        return ctx.fail(StatusCode::BAD_REQUEST, t.crumbs(), "No SQL to export.");
    }
    let pool = ctx.pool(&t, Some(&db));
    let use_db = (t.cfg.engine == Engine::Mysql).then(|| db.clone());
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move { pool.script_csv(use_db, sql_text, tx).await });
    csv_response("query", rx)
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
