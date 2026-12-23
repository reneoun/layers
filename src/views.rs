//! HTML pages. maud escapes every interpolated value.

use crate::catalog::{
    Column, ForeignKey, Mapped, ObjectGroup, TableEntry, TableInfo, create_templates, table_actions,
};
use crate::config::{ConnConfig, Engine};
use crate::db::{Cell, ResultSet, ScriptOutcome};
use crate::images;
use crate::sql::{Grid, Op};
use crate::storage;
use maud::{DOCTYPE, Html as Markup, html};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Percent-encode one URL path segment.
pub fn seg(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

pub fn conn_path(conn: &str) -> String {
    format!("/c/{}", seg(conn))
}
pub fn db_path(conn: &str, db: &str) -> String {
    format!("/c/{}/{}", seg(conn), seg(db))
}
pub fn schema_path(conn: &str, db: &str, schema: &str) -> String {
    format!("{}/{}", db_path(conn, db), seg(schema))
}
pub fn table_path(conn: &str, db: &str, schema: &str, table: &str) -> String {
    format!("{}/{}", schema_path(conn, db, schema), seg(table))
}
pub fn storage_path(conn: &str, db: &str, schema: Option<&str>) -> String {
    let q = schema.map(|s| format!("?schema={}", seg(s)));
    format!("/s/{}/{}{}", seg(conn), seg(db), q.unwrap_or_default())
}
pub fn graph_path(conn: &str, db: &str, schema: Option<&str>, table: Option<&str>) -> String {
    let pairs: Vec<(&str, &str)> = [("schema", schema), ("table", table)]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect();
    let q = query_string(&pairs);
    let sep = if q.is_empty() { "" } else { "?" };
    format!("/g/{}/{}{sep}{q}", seg(conn), seg(db))
}
pub fn sql_path(conn: &str, db: &str, schema: Option<&str>) -> String {
    let q = schema.map(|s| format!("?schema={}", seg(s)));
    format!("/q/{}/{}{}", seg(conn), seg(db), q.unwrap_or_default())
}

pub fn query_string<V: AsRef<str>>(pairs: &[(&str, V)]) -> String {
    let mut s = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v.as_ref());
    }
    s.finish()
}

pub const PAGE_SIZES: [u64; 5] = [25, 50, 100, 250, 500];
pub const DEFAULT_LIMIT: u64 = 50;

/// The grid's state as a query string; the inverse of `web::grid_from`.
pub fn grid_query(g: &Grid) -> String {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    for c in &g.conds {
        pairs.push(("fc", c.col.clone()));
        pairs.push(("fo", c.op.key().into()));
        pairs.push(("fv", c.value.clone()));
    }
    if let Some((col, desc)) = &g.sort {
        pairs.push(("sort", col.clone()));
        if *desc {
            pairs.push(("dir", "desc".into()));
        }
    }
    match g.limit {
        Some(DEFAULT_LIMIT) => {}
        Some(n) => pairs.push(("limit", n.to_string())),
        None => pairs.push(("limit", "all".into())),
    }
    if g.page > 1 {
        pairs.push(("page", g.page.to_string()));
    }
    query_string(&pairs)
}

fn with_query(path: String, q: &str) -> String {
    if q.is_empty() {
        path
    } else {
        format!("{path}?{q}")
    }
}

// ---- page frame ------------------------------------------------------------

/// What surrounds every page: sidebar, top bar, messages.
#[derive(Default)]
pub struct Frame {
    pub title: String,
    pub csrf: String,
    pub token_gate: bool,
    /// (success, text) from the previous request.
    pub flash: Option<(bool, String)>,
    /// URL id and label of every connection.
    pub conns: Vec<(String, String)>,
    pub here: Option<Here>,
}

/// The open connection and where in it the page is.
#[derive(Clone)]
pub struct Here {
    pub id: String,
    pub cfg: ConnConfig,
    pub version: String,
    pub dbs: Vec<String>,
    pub db: Option<String>,
    pub schemas: Vec<String>,
    pub schema: Option<String>,
    /// Names and kinds.
    pub tables: Vec<(String, String)>,
    pub table: Option<String>,
}

impl Here {
    pub fn postgres(&self) -> bool {
        self.cfg.engine == Engine::Postgres
    }
    fn schema_href(&self, schema: &str) -> String {
        let db = if self.postgres() {
            self.db.as_deref().unwrap_or_default()
        } else {
            schema
        };
        schema_path(&self.id, db, schema)
    }
    pub fn table_href(&self, schema: &str, table: &str) -> String {
        format!("{}/{}", self.schema_href(schema), seg(table))
    }
    pub fn graph_href(&self, table: Option<&str>) -> String {
        graph_path(
            &self.id,
            self.db.as_deref().unwrap_or_default(),
            self.schema.as_deref().filter(|_| self.postgres()),
            table,
        )
    }
    fn storage_href(&self) -> String {
        storage_path(
            &self.id,
            self.db.as_deref().unwrap_or_default(),
            self.schema.as_deref().filter(|_| self.postgres()),
        )
    }
    fn sql_href(&self) -> String {
        sql_path(
            &self.id,
            self.db.as_deref().unwrap_or_default(),
            self.schema.as_deref().filter(|_| self.postgres()),
        )
    }
}

const FAVICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Crect x='1' y='2' width='14' height='3' rx='1' fill='%234f7cff'/%3E%3Crect x='1' y='6.5' width='14' height='3' rx='1' fill='%237a9bff'/%3E%3Crect x='1' y='11' width='14' height='3' rx='1' fill='%23a6bcff'/%3E%3C/svg%3E";

/// The star toggle for one table. The page script reads the starred list from
/// this browser's storage and sets `aria-pressed`; the server keeps no state.
fn star(name: &str, class: &str) -> Markup {
    html! {
        button type="button" class=(class) data-star=(name) aria-pressed="false"
            aria-label=(format!("Star {name}")) title="Star" { (icon(I_STAR)) }
    }
}

fn icon(path: &'static str) -> Markup {
    html! {
        svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"
            stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" { (Markup::from_already_escaped_const(path)) }
    }
}
const I_SIDE: &str = r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>"#;
const I_BOOK: &str =
    r#"<path d="M5 19V5a2 2 0 0 1 2-2h12v18H7a2 2 0 0 1-2-2Zm0 0a2 2 0 0 1 2-2h12"/>"#;
const I_PLUG: &str = r#"<path d="M9 2v6M15 2v6M6 8h12v3a6 6 0 0 1-12 0ZM12 17v5"/>"#;
const I_STAR: &str =
    r#"<path d="m12 3 2.7 5.6 6.1.9-4.4 4.3 1 6.1-5.4-2.9-5.4 2.9 1-6.1-4.4-4.3 6.1-.9Z"/>"#;
const I_PLAY: &str = r#"<path d="M7 4v16l13-8Z" fill="currentColor"/>"#;
const I_EXPAND: &str = r#"<path d="m7 15 5 5 5-5M7 9l5-5 5 5"/>"#;
const I_COLLAPSE: &str = r#"<path d="m7 20 5-5 5 5M7 4l5 5 5-5"/>"#;

/// Changes whenever an asset does, so browsers never run an old script.
pub fn asset_version() -> &'static str {
    use std::hash::{DefaultHasher, Hash, Hasher};
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let mut h = DefaultHasher::new();
        for (_, _, body) in crate::web::ASSETS {
            body.hash(&mut h);
        }
        format!("{:x}", h.finish())
    })
}

fn tree_controls(place: &str) -> Markup {
    html! {
        div.treectl data-tree=(place) role="group" aria-label="Table grouping" {
            span.seg {
                button type="button" data-mode="tree" title="Group tables by name prefix" { "Tree" }
                button type="button" data-mode="flat" title="Plain list" { "Flat" }
            }
            button.icon type="button" data-all="1" title="Expand all groups" aria-label="Expand all groups" { (icon(I_EXPAND)) }
            button.icon type="button" data-all="0" title="Collapse all groups" aria-label="Collapse all groups" { (icon(I_COLLAPSE)) }
        }
    }
}

fn sidebar(f: &Frame) -> Markup {
    let here = f.here.as_ref();
    html! {
        aside #side aria-label="Database navigation" {
            div.pickers {
                label { "Connection"
                    select data-nav {
                        @if here.is_none() { option value="/" selected { "Choose…" } }
                        @for (id, label) in &f.conns {
                            option value=(conn_path(id)) selected[here.is_some_and(|h| h.id == *id)] { (label) }
                        }
                        @if here.is_some() { option value="/" { "Other connection…" } }
                    }
                }
                @if let Some(h) = here {
                    label { "Database"
                        select data-nav {
                            @if h.db.is_none() { option value="" selected { "Choose…" } }
                            @for d in &h.dbs {
                                option selected[h.db.as_ref() == Some(d)]
                                    value=(if h.postgres() { db_path(&h.id, d) } else { schema_path(&h.id, d, d) }) { (d) }
                            }
                        }
                    }
                    @if h.postgres() && h.db.is_some() {
                        label { "Schema"
                            select data-nav {
                                @if h.schema.is_none() { option value="" selected { "Choose…" } }
                                @for s in &h.schemas {
                                    option value=(h.schema_href(s)) selected[h.schema.as_ref() == Some(s)] { (s) }
                                }
                            }
                        }
                    }
                }
            }
            @if let Some(h) = here { @if let Some(schema) = &h.schema {
                nav.sidelinks aria-label="Schema" {
                    a href=(h.schema_href(schema)) { "Tables" }
                    a href=(h.sql_href()) { "SQL" }
                    a href=(h.graph_href(None)) { "Graph" }
                    a href=(h.storage_href()) { "Storage" }
                }
                div.sidefilter {
                    input #side-filter type="search" placeholder="Filter tables" aria-label="Filter tables" autocomplete="off";
                    (tree_controls("side"))
                }
                nav.tables aria-label="Tables" {
                    div #side-pins {}
                    ul #side-tables {
                        @for (name, kind) in &h.tables {
                            li data-name=(name) {
                                a href=(format!("{}/data", h.table_href(schema, name)))
                                    aria-current=[(h.table.as_ref() == Some(name)).then_some("page")] {
                                    span { (name) }
                                    @if kind != "table" { small { (kind) } }
                                }
                                (star(name, "star"))
                            }
                        }
                    }
                    @if h.tables.is_empty() { p.muted { "No tables yet." } }
                }
            } }
        }
    }
}

pub fn layout(f: &Frame, body: Markup) -> Markup {
    let here = f.here.as_ref();
    let v = asset_version();
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                title { (f.title) " · layers" }
                link rel="icon" href=(FAVICON);
                link rel="stylesheet" href=(format!("/static/app.css?v={v}"));
                script src=(format!("/static/boot.js?v={v}")) {}
                @for name in ["app", "library", "connect", "graph"] {
                    script src=(format!("/static/{name}.js?v={v}")) defer {}
                }
            }
            body data-csrf=(f.csrf)
                data-conn=[here.map(|h| &h.cfg.name)]
                data-db=[here.and_then(|h| h.db.as_ref())]
                data-schema=[here.and_then(|h| h.schema.as_ref())]
                data-table=[here.and_then(|h| h.table.as_ref())]
                data-sql-url=[here.filter(|h| h.db.is_some()).map(Here::sql_href)] {
                a.skip href="#main" { "Skip to content" }
                header.top {
                    button.icon #side-toggle type="button" title="Toggle sidebar (Ctrl+B)" aria-label="Toggle sidebar"
                        aria-controls="side" aria-expanded="true" { (icon(I_SIDE)) }
                    a.brand href="/" { span.logo {} "layers" }
                    nav.crumbs aria-label="Breadcrumb" {
                        @if let Some(h) = here {
                            a href=(conn_path(&h.id)) { (h.cfg.name) }
                            @if let Some(db) = &h.db {
                                span.sep { "/" }
                                a href=(if h.postgres() { db_path(&h.id, db) } else { schema_path(&h.id, db, db) }) { (db) }
                                @if let Some(schema) = &h.schema {
                                    @if h.postgres() { span.sep { "/" } a href=(h.schema_href(schema)) { (schema) } }
                                    @if let Some(t) = &h.table {
                                        span.sep { "/" } a href=(format!("{}/data", h.table_href(schema, t))) { (t) }
                                    }
                                }
                            }
                        }
                    }
                    span.spacer {}
                    @if here.is_some_and(|h| h.cfg.read_only) {
                        span.badge title="Opened with read_only = true: nothing can be changed" { "read-only" }
                    }
                    @if here.is_some() {
                        button.icon #library-open type="button" title="SQL library" aria-label="SQL library" { (icon(I_BOOK)) }
                    }
                    @if here.is_some_and(|h| h.db.is_some() && h.cfg.engine != Engine::Sqlite) {
                        button.icon #connect-open type="button" title="Connect from a terminal or AI agent"
                            aria-label="Connect from a terminal or AI agent" { (icon(I_PLUG)) }
                    }
                    @if f.token_gate {
                        form method="post" action="/logout" {
                            input type="hidden" name="_csrf" value=(f.csrf);
                            button.ghost type="submit" { "Log out" }
                        }
                    }
                }
                (sidebar(f))
                div #scrim {}
                main #main tabindex="-1" { (body) }
                div #bar role="region" aria-label="Selection" hidden {}
                div #toasts aria-live="polite" {
                    @if let Some((ok, text)) = &f.flash {
                        div.toast.bad[!ok] role=[(!ok).then_some("alert")] { (text) }
                    }
                }
                @if let Some(h) = here { (connect_panel(h)) }
            }
        }
    }
}

/// Everything the Connect panel needs. Never the password.
fn connect_panel(h: &Here) -> Markup {
    let Some(db) = &h.db else { return html! {} };
    let engine = match h.cfg.engine {
        Engine::Mysql if h.version.to_lowercase().contains("maria") => "MariaDB",
        Engine::Mysql => "MySQL",
        Engine::Postgres => "PostgreSQL",
        // A file has no host, user or password to hand to other tools.
        Engine::Sqlite => return html! {},
    };
    let version = h.version.split([' ', '-']).next().unwrap_or_default();
    html! {
        dialog #connect aria-label="Connect" data-engine=(engine) data-version=(version) data-host=(h.cfg.host())
            data-port=(h.cfg.port()) data-db=(db) data-user=(h.cfg.user) data-schema=[h.schema.as_ref().filter(|_| h.postgres())]
            data-name=(h.cfg.name) {
            header { h2 { "Connect" } button.icon type="button" data-close aria-label="Close" { "×" } }
            dl.facts {
                div { dt { "Server" } dd { (engine) " " (version) } }
                div { dt { "Host" } dd { (h.cfg.host()) } }
                div { dt { "Port" } dd { (h.cfg.port()) } }
                div { dt { "Database" } dd { (db) } }
                div { dt { "User" } dd { (h.cfg.user) } }
            }
            div.boxhead { h3 { "1. Save to an env file (terminal)" } button.ghost type="button" data-copy="connect-env" { "Copy" } }
            pre #connect-env tabindex="0" {}
            p.muted.small { "Asks for the password with hidden input and writes the file. The password is not in this text." }
            div.boxhead { h3 { "2. Prompt for an AI coding agent" } button.ghost type="button" data-copy="connect-prompt" { "Copy" } }
            pre #connect-prompt tabindex="0" {}
            p.muted.small { "Contains no password. The agent reads the env file from step 1." }
        }
    }
}

pub fn error_box(msg: &str) -> Markup {
    html! { div.error role="alert" { (msg) } }
}

pub fn error_page(f: &Frame, msg: &str) -> Markup {
    layout(
        f,
        html! { h1 { "That did not work" } (error_box(msg)) p { a href="/" { "All connections" } } },
    )
}

/// Ask before a destructive action when the browser did not already.
pub fn confirm_page(
    f: &Frame,
    question: &str,
    items: &[String],
    action: &str,
    fields: &[(String, String)],
    back: &str,
) -> Markup {
    layout(
        f,
        html! {
            section.card.narrow {
                h1 { (question) }
                ul { @for i in items { li { (i) } } }
                p { "This cannot be undone." }
                form method="post" action=(action) {
                    @for (k, v) in fields { input type="hidden" name=(k) value=(v); }
                    input type="hidden" name="confirmed" value="1";
                    div.actions { button.danger type="submit" { "Yes, do it" } a.btn.ghost href=(back) { "Cancel" } }
                }
            }
        },
    )
}

pub fn login(f: &Frame, error: Option<&str>) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "Log in · layers" }
                link rel="icon" href=(FAVICON);
                link rel="stylesheet" href=(format!("/static/app.css?v={}", asset_version()));
            }
            body.plain {
                main {
                    section.card.narrow {
                        h1 { "Log in to layers" }
                        @if let Some(e) = error { (error_box(e)) }
                        form method="post" action="/login" {
                            input type="hidden" name="_csrf" value=(f.csrf);
                            label { "Access token" input type="password" name="token" autofocus required autocomplete="current-password"; }
                            button type="submit" { "Log in" }
                        }
                    }
                }
            }
        }
    }
}

pub fn home(
    f: &Frame,
    saved: &[ConnConfig],
    manual: &[(String, ConnConfig)],
    error: Option<&str>,
) -> Markup {
    layout(
        f,
        html! {
            h1 { "Connections" }
            @if let Some(e) = error { (error_box(e)) }
            @if saved.is_empty() && manual.is_empty() {
                p.muted { "No saved connections. Add some to a config file (see --config) or connect below." }
            }
            ul.cards {
                @for c in saved {
                    li { a.card.link href=(conn_path(&c.name)) {
                        strong { (c.name) }
                        span.muted { (c.engine.label()) @if let Some(db) = &c.database { " · " (db) } }
                        @if let Some(path) = &c.path {
                            span.muted.small { (path.display().to_string()) @if c.read_only { " · read-only" } }
                        } @else {
                            span.muted.small { (c.user) "@" (c.host()) ":" (c.port()) }
                        }
                    } }
                }
                @for (id, c) in manual {
                    li.card.row {
                        a.link href=(conn_path(&format!("~{id}"))) {
                            strong { (c.name) }
                            span.muted { (c.engine.label()) " · this session only" }
                        }
                        form method="post" action=(format!("/disconnect/{}", seg(id))) {
                            input type="hidden" name="_csrf" value=(f.csrf);
                            button.ghost type="submit" { "Forget" }
                        }
                    }
                }
            }
            section.card.narrow {
                h2 { "New connection" }
                form.grid2 method="post" action="/connect" {
                    input type="hidden" name="_csrf" value=(f.csrf);
                    label { "Engine" select name="engine" {
                        option value="postgres" { "PostgreSQL" }
                        option value="mysql" { "MySQL / MariaDB" }
                    } }
                    label { "Host" input name="host" value="127.0.0.1" required; }
                    label { "Port" input name="port" inputmode="numeric" placeholder="default"; }
                    label { "User" input name="user" required autocomplete="username"; }
                    label { "Password" input type="password" name="password" autocomplete="current-password"; }
                    label { "Database" input name="database" placeholder="optional"; }
                    div.full { button type="submit" { "Connect" } }
                }
                p.muted.small { "Kept in server memory for this browser session only, never written to disk. SQLite files are added in the config file." }
            }
        },
    )
}

pub fn list_page(f: &Frame, heading: &str, items: &[(String, String)]) -> Markup {
    layout(
        f,
        html! {
            h1 { (heading) }
            @if items.is_empty() { p.muted { "Nothing here." } }
            ul.list {
                @for (label, href) in items { li { a href=(href) { (label) } } }
            }
        },
    )
}

// ---- table list --------------------------------------------------------------

pub fn bytes(n: i64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if v < 1024.0 {
            return if unit == "B" || v >= 100.0 {
                format!("{v:.0} {unit}")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    format!("{v:.1} TB")
}

/// 1234567 as 1,234,567.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn tables(f: &Frame, h: &Here, items: &[TableEntry], objects: &[ObjectGroup]) -> Markup {
    let schema = h.schema.as_deref().unwrap_or_default();
    let base = h.schema_href(schema);
    layout(
        f,
        html! {
            div.titlebar { h1 { (schema) } span.muted { (items.len()) " tables and views" } }
            div.toolbar {
                input #grid-filter type="search" placeholder="Filter tables" aria-label="Filter the table list" autocomplete="off";
                (tree_controls("grid"))
                span.spacer {}
                @for g in objects {
                    details.menu {
                        summary { (g.title) " " span.count { (g.items.len()) } }
                        div.pop {
                            @if g.items.is_empty() { p.muted { "None." } }
                            @for o in &g.items {
                                a href=(h.sql_href()) data-sql=(o.sql) { (o.name) @if !o.detail.is_empty() { " " small { (o.detail) } } }
                            }
                            hr;
                            @for (label, sql) in &g.templates { a.create href=(h.sql_href()) data-sql=(sql) { "+ " (label) } }
                        }
                    }
                }
                @for (label, sql) in create_templates(h.cfg.engine, schema) {
                    a.btn.ghost href=(h.sql_href()) data-sql=(sql) { "+ " (label) }
                }
                a.btn.ghost href=(h.graph_href(None)) { "Graph" }
                a.btn.ghost href=(h.storage_href()) { "Storage" }
            }
            @if items.is_empty() {
                div.empty { strong { "No tables yet" } p { "Create one from the toolbar, or run your own SQL." } }
            } @else {
                form.gridform #tables-form method="post" action=(format!("/t/{}", base.trim_start_matches("/c/")))
                    data-actions=(serde_json::to_string(table_actions(h.cfg.engine)).unwrap_or_default()) {
                    input type="hidden" name="_csrf" value=(f.csrf);
                    div.scroll tabindex="0" role="region" aria-label="Tables" {
                        table.grid #table-list {
                            thead { tr {
                                th.pick { input type="checkbox" data-pick-all aria-label="Select all tables"; }
                                th data-sort="name" { "Name" }
                                th data-sort="kind" { "Type" }
                                th.num data-sort="rows" { "Rows" }
                                th.num data-sort="data" { "Data" }
                                th.num data-sort="index" { "Indexes" }
                            } }
                            tbody {
                                @for t in items {
                                    tr data-name=(t.name) data-kind=(t.kind) data-rows=[t.rows] data-approx[!t.exact]
                                        data-data=[t.data_bytes] data-index=[t.index_bytes] {
                                        td.pick { input type="checkbox" name="table" value=(t.name) aria-label=(format!("Select {}", t.name)); }
                                        td.name {
                                            a href=(format!("{base}/{}/data", seg(&t.name))) { (t.name) }
                                            " " a.quiet href=(format!("{base}/{}", seg(&t.name))) { "structure" }
                                        }
                                        td.muted { (t.kind) }
                                        td.num { @match t.rows {
                                            Some(n) => { @if !t.exact { "≈ " } (thousands(n.max(0) as u64)) }
                                            None => span.muted { "–" }
                                        } }
                                        td.num { @if let Some(n) = t.data_bytes { (bytes(n)) } @else { span.muted { "–" } } }
                                        td.num { @if let Some(n) = t.index_bytes { (bytes(n)) } @else { span.muted { "–" } } }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}

// ---- structure -------------------------------------------------------------

fn tabs(h: &Here, base: &str, active: &str) -> Markup {
    html! {
        nav.tabs aria-label="Table" {
            @for (key, label, href) in [
                ("data", "Data", format!("{base}/data")),
                ("structure", "Structure", base.to_string()),
                ("graph", "Graph", h.graph_href(h.table.as_deref())),
                ("new", "New row", format!("{base}/edit")),
            ] {
                a href=(href) aria-current=[(key == active).then_some("page")] { (label) }
            }
        }
    }
}

pub fn title(h: &Here, active: &str) -> Markup {
    let (schema, table) = (
        h.schema.as_deref().unwrap_or_default(),
        h.table.as_deref().unwrap_or_default(),
    );
    html! {
        div.titlebar {
            div.heading { h1 { (table) } (star(table, "star big")) }
            (tabs(h, &h.table_href(schema, table), active))
        }
    }
}

fn column_badges(h: &Here, info: &TableInfo, c: &Column) -> Markup {
    let fk = info
        .foreign_keys
        .iter()
        .find(|f| f.columns.contains(&c.name));
    let unique = info
        .indexes
        .iter()
        .any(|i| i.unique && !i.primary && i.columns == [c.name.clone()]);
    let indexed = info
        .indexes
        .iter()
        .any(|i| !i.primary && i.columns.contains(&c.name));
    html! {
        @if info.primary_key.contains(&c.name) { span.badge.pk title="Primary key" { "PK" } }
        @if let Some(f) = fk {
            a.badge.fk href=(h.table_href(&f.ref_schema, &f.ref_table)) title=(format!("References {}.{}", f.ref_table, f.ref_columns.join(", "))) { "FK" }
        }
        @if unique { span.badge.uq title="Unique" { "UQ" } }
        @else if indexed { span.badge title="Part of an index" { "IX" } }
    }
}

pub fn structure(f: &Frame, h: &Here, info: &TableInfo) -> Markup {
    layout(
        f,
        html! {
            (title(h, "structure"))
            @if let Some(key) = &info.rowid_key {
                p.muted.small {
                    "This table has no primary key, so its rows are addressed by the hidden "
                    code { (key) }
                    " column. SQLite can renumber it when the database is vacuumed."
                }
            }
            div.scroll.fit tabindex="0" role="region" aria-label="Columns" {
                table.grid {
                    thead { tr { th { "Column" } th { "Keys" } th { "Type" } th { "Null" } th { "Default" } th { "Extra" } } }
                    tbody {
                        @for c in &info.columns {
                            tr {
                                td.name { (c.name) }
                                td { (column_badges(h, info, c)) }
                                td { span.badge.type { (c.data_type) } }
                                td { @if c.nullable { span.badge { "nullable" } } @else { span.muted { "not null" } } }
                                td.mono { @if let Some(d) = &c.default { (d) } @else { span.muted { "–" } } }
                                td.muted { (c.extra) }
                            }
                        }
                    }
                }
            }
            h2 { "Indexes" }
            @if info.indexes.is_empty() { p.muted { "None." } }
            ul.defs { @for i in &info.indexes { li {
                strong { (i.name) } " "
                @if i.primary { span.badge.pk { "PK" } } @else if i.unique { span.badge.uq { "UQ" } } @else { span.badge { "IX" } }
                br; code { (i.definition) }
            } } }
            h2 { "Foreign keys" }
            @if info.foreign_keys.is_empty() { p.muted { "None." } }
            ul.defs { @for k in &info.foreign_keys { li {
                strong { (k.name) } br;
                code { (k.columns.join(", ")) } " references "
                a href=(h.table_href(&k.ref_schema, &k.ref_table)) { (k.ref_table) } " " code { "(" (k.ref_columns.join(", ")) ")" }
            } } }
        },
    )
}

// ---- workbench ---------------------------------------------------------------

/// The SQL editor with the result of its query below. Used for a table's data
/// and for free SQL.
pub struct Workbench<'a> {
    pub sql: &'a str,
    pub read_only: bool,
    pub table: Option<TableGrid<'a>>,
    /// The SQL ran as typed, instead of coming from the grid controls.
    pub custom: bool,
    pub outcome: Option<&'a ScriptOutcome>,
    /// Which table rows the result shows, or why that is unknown.
    pub mapped: Result<Mapped, String>,
    pub explain: bool,
    /// The only statement is a query, so an empty result means "no rows".
    pub is_query: bool,
    pub max_rows: usize,
    pub elapsed_ms: u128,
}

pub struct TableGrid<'a> {
    pub info: &'a TableInfo,
    pub grid: &'a Grid,
    pub total: u64,
}

pub fn workbench(f: &Frame, h: &Here, w: &Workbench) -> Markup {
    let schema = h.schema.as_deref().unwrap_or_default();
    let action = match &h.table {
        Some(t) => format!("{}/data", h.table_href(schema, t)),
        None => sql_path(&h.id, h.db.as_deref().unwrap_or_default(), None),
    };
    layout(
        f,
        html! {
            div.workbench {
                @if h.table.is_some() { (title(h, "data")) } @else { div.titlebar { h1 { "SQL" } } }
                form.editor #editor method="post" action=(action) {
                    input type="hidden" name="_csrf" value=(f.csrf);
                    @if h.postgres() { input type="hidden" name="schema" value=(schema); }
                    textarea #sql name="sql" rows="3" spellcheck="false" autocapitalize="off" autocomplete="off"
                        aria-label="SQL" placeholder="SELECT …" autofocus[h.table.is_none()] { "\n" (w.sql) }
                    div.editorbar {
                        button.run type="submit" title="Run (Ctrl+Enter)" { (icon(I_PLAY)) "Run" }
                        button.ghost type="button" #sql-save { "Save" }
                        label.check title="Refuse any change to the data" {
                            input type="checkbox" name="read_only" value="1" checked[w.read_only]; "Read-only"
                        }
                        @if h.table.is_some() { a.btn.ghost #sql-reset href=(action) hidden[!w.custom] { "Back to table" } }
                    }
                }
                (results(h, w))
            }
        },
    )
}

fn results(h: &Here, w: &Workbench) -> Markup {
    let empty = ScriptOutcome::default();
    let o = w.outcome.unwrap_or(&empty);
    let schema = h.schema.as_deref().unwrap_or_default();
    let grid = w.table.as_ref().filter(|_| !w.custom);
    let rows: usize = o
        .sets
        .iter()
        .map(|s| {
            if s.columns.is_empty() {
                s.affected.unwrap_or(0) as usize
            } else {
                s.total_rows
            }
        })
        .sum();
    let mapped = w.mapped.as_ref().ok();
    html! {
        section #results data-custom[w.custom] data-rows=(rows) data-error=[o.error.as_ref()] data-explain[w.explain]
            data-base=[mapped.map(|m| h.table_href(&m.schema, &m.table))]
            data-reason=[w.mapped.as_ref().err()]
            data-total=[grid.map(|g| g.total)]
            data-state=[grid.map(|g| grid_query(g.grid))]
            aria-label="Results" {
            @if let Some(g) = grid { (filter_form(h, g)) }
            @if let Some(e) = &o.error { (error_box(e)) }
            @if w.outcome.is_none() {
                div.empty { strong { "Write a query and run it" } p { "Results show here. Ctrl+Enter (or Cmd+Enter) runs the SQL." } }
            }
            @for (i, s) in o.sets.iter().enumerate() {
                @let only = o.sets.len() == 1;
                @if !only { h3 { "Statement " (i + 1) } }
                (result_set(h, w, s, grid, only))
            }
            @if let (Some(g), true) = (grid, o.error.is_none()) {
                (pager(&h.table_href(schema, h.table.as_deref().unwrap_or_default()), g))
            }
        }
    }
}

fn filter_form(h: &Here, g: &TableGrid) -> Markup {
    let base = h.table_href(
        h.schema.as_deref().unwrap_or_default(),
        h.table.as_deref().unwrap_or_default(),
    );
    let blank = [crate::sql::Cond {
        col: String::new(),
        op: Op::Contains,
        value: String::new(),
    }];
    let conds = if g.grid.conds.is_empty() {
        &blank[..]
    } else {
        &g.grid.conds[..]
    };
    let keep = grid_query(&Grid {
        conds: vec![],
        page: 1,
        ..g.grid.clone()
    });
    let kept: Vec<(String, String)> = form_urlencoded::parse(keep.as_bytes())
        .into_owned()
        .collect();
    html! {
        form.filters method="get" action=(format!("{base}/data")) {
            @for (k, v) in &kept { input type="hidden" name=(k) value=(v); }
            @for c in conds {
                span.cond {
                    select name="fc" aria-label="Column" {
                        option value="" selected[c.col.is_empty()] { "any column" }
                        @for k in &g.info.columns { option value=(k.name) selected[k.name == c.col] { (k.name) } }
                    }
                    select name="fo" aria-label="Comparison" {
                        @for (op, key, label) in Op::ALL { option value=(key) selected[op == c.op] { (label) } }
                    }
                    input type="search" name="fv" value=(c.value) placeholder="value" aria-label="Value";
                }
            }
            button.ghost type="button" data-add-filter title="Add a condition" aria-label="Add a condition" { "+" }
            button type="submit" { "Filter" }
            @if !g.grid.conds.is_empty() { a.btn.ghost href=(with_query(format!("{base}/data"), &keep)) { "Clear" } }
        }
    }
}

fn is_number(t: &str) -> bool {
    let t = &t.to_ascii_lowercase();
    [
        "int",
        "bigint",
        "smallint",
        "tinyint",
        "mediumint",
        "numeric",
        "decimal",
        "real",
        "double",
        "float",
        "money",
    ]
    .iter()
    .any(|p| t.starts_with(p))
        && !t.starts_with("interval")
}

/// Longest cell text sent to the browser; the grid itself shows much less.
const CELL_MAX: usize = 64 * 1024;
const CELL_SHOWN: usize = 160;

fn clip(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

/// Where the picture for a cell value comes from, when the connection has
/// image previews on and the value looks like an image.
fn image_src(h: &Here, value: &str) -> Option<String> {
    match images::classify(&h.cfg.image_roots, h.cfg.show_remote_images, value)? {
        images::Kind::Local => Some(format!(
            "/img/{}?{}",
            seg(&h.id),
            query_string(&[("path", value)])
        )),
        images::Kind::Remote => Some(value.to_string()),
    }
}

/// The small picture in a grid cell. A fixed box, so loading never moves the rows.
fn thumb(src: &str, remote: bool) -> Markup {
    html! {
        img.thumb src=(src) width="28" height="28" loading="lazy" decoding="async" alt="" draggable="false"
            referrerpolicy=[remote.then_some("no-referrer")];
    }
}

fn cell_class(class: Option<&str>, image: bool) -> Option<String> {
    match (class, image) {
        (Some(c), true) => Some(format!("{c} has-img")),
        (Some(c), false) => Some(c.to_string()),
        (None, true) => Some("has-img".into()),
        (None, false) => None,
    }
}

fn cell(
    v: &Cell,
    class: Option<&str>,
    link: Option<String>,
    img: Option<String>,
    remote: bool,
) -> Markup {
    let Some(v) = v else {
        return html! { td.null { "NULL" } };
    };
    let shown = clip(v, CELL_SHOWN);
    let full = clip(v, CELL_MAX);
    let body = html! { (shown) @if shown.len() < v.len() { "…" } };
    html! {
        td class=[cell_class(class, img.is_some())] data-full=[(shown.len() < v.len()).then_some(full)] data-cut[full.len() < v.len()]
            title=[(img.is_some() || v.chars().count() > 40).then(|| clip(v, 2000))] {
            @if let Some(src) = &img { (thumb(src, remote)) }
            @if let Some(href) = link { a.ref href=(href) title="Open the related row" { (body) " ↗" } }
            @else { (body) }
        }
    }
}

/// Link from a foreign key cell to the row it references. Needs every column
/// of the key in the result.
fn related(
    h: &Here,
    keys: &[ForeignKey],
    sources: &[Option<String>],
    row: &[Cell],
    col: usize,
) -> Option<String> {
    let name = sources.get(col)?.as_ref()?;
    let key = keys.iter().find(|k| k.columns.contains(name))?;
    let mut pairs: Vec<(&str, String)> = Vec::new();
    for (c, target) in key.columns.iter().zip(&key.ref_columns) {
        let at = sources.iter().position(|s| s.as_ref() == Some(c))?;
        pairs.push(("fc", target.clone()));
        pairs.push(("fo", "eq".into()));
        pairs.push(("fv", row[at].clone()?));
    }
    Some(format!(
        "{}/data?{}",
        h.table_href(&key.ref_schema, &key.ref_table),
        query_string(&pairs)
    ))
}

fn result_set(
    h: &Here,
    w: &Workbench,
    s: &ResultSet,
    grid: Option<&TableGrid>,
    only: bool,
) -> Markup {
    if s.columns.is_empty() && grid.is_none() {
        return html! {
            @if only && w.is_query { div.empty { strong { "No rows" } p { "The query ran and returned nothing." } } }
            @else { p.status { (thousands(s.affected.unwrap_or(0))) " rows affected · " (w.elapsed_ms) " ms" } }
        };
    }
    let mapped = w.mapped.as_ref().ok().filter(|_| only);
    let names: Vec<String> = match grid {
        Some(g) if s.columns.is_empty() => g.info.columns.iter().map(|c| c.name.clone()).collect(),
        _ => s.columns.clone(),
    };
    // Table data without a usable key still knows its columns.
    let own: Vec<Option<String>> = names.iter().cloned().map(Some).collect();
    let (info, sources) = match (mapped, grid) {
        (Some(m), _) => (Some(&m.info), &m.source_columns),
        (None, Some(g)) => (Some(g.info), &own),
        _ => (None, &own),
    };
    let column = |i: usize| {
        info.zip(sources.get(i)?.as_ref())
            .and_then(|(t, n)| t.column(n))
    };
    let classes: Vec<Option<&str>> = (0..names.len())
        .map(|i| column(i).filter(|c| is_number(&c.data_type)).map(|_| "num"))
        .collect();
    let base = grid.map(|_| {
        h.table_href(
            h.schema.as_deref().unwrap_or_default(),
            h.table.as_deref().unwrap_or_default(),
        )
    });
    let edit = mapped.map(|m| (m, h.table_href(&m.schema, &m.table)));
    let back = grid.map(|g| grid_query(g.grid)).unwrap_or_default();
    html! {
        div.resultbar {
            span.status {
                @if let Some(g) = grid {
                    (range(g)) " · "
                } @else {
                    (thousands(s.total_rows as u64)) @if s.total_rows == 1 { " row" } @else { " rows" }
                    @if s.total_rows > s.rows.len() { ", first " (thousands(w.max_rows as u64)) " shown" }
                    " · "
                }
                (w.elapsed_ms) " ms"
            }
            span.spacer {}
            @if only {
                details.menu.columns hidden { summary { "Columns" } div.pop {} }
                @if !w.explain { button.ghost type="submit" form="editor" name="explain" value="1" { "Explain" } }
                @if let (Some(g), Some(base)) = (grid, &base) {
                    a.btn.ghost download href=(with_query(format!("{base}/export.csv"), &grid_query(&Grid { page: 1, limit: None, ..g.grid.clone() })))
                        title="All rows that match the filter" { "Export CSV" }
                } @else if !w.explain {
                    button.ghost type="submit" form="editor" data-native title="Runs the SQL again, read-only, and downloads every row"
                        formaction=(format!("/q/{}/{}/export.csv", seg(&h.id), seg(h.db.as_deref().unwrap_or_default()))) { "Export CSV" }
                }
            }
        }
        @if s.rows.is_empty() {
            div.empty {
                @if grid.is_some_and(|g| !g.grid.conds.is_empty()) { strong { "No rows match" } p { "Change or clear the filter above." } }
                @else { strong { "No rows" } p { "This table is empty." } }
            }
        } @else {
            div.scroll tabindex="0" role="region" aria-label="Result rows" {
                table.grid.data {
                    thead { tr {
                        th.pick { input type="checkbox" data-pick-all aria-label="Select all rows on this page"; }
                        @for (i, name) in names.iter().enumerate() {
                            @if let (Some(g), Some(base)) = (grid, &base) {
                                @let sorted = g.grid.sort.as_ref().filter(|(c, _)| c == name).map(|(_, d)| *d);
                                @let next = Grid { sort: Some((name.clone(), sorted == Some(false))), page: 1, ..g.grid.clone() };
                                th class=[classes[i]] data-col=(name) aria-sort=[sorted.map(|d| if d { "descending" } else { "ascending" })] {
                                    a href=(with_query(format!("{base}/data"), &grid_query(&next))) title=[column(i).map(|c| &c.data_type)] {
                                        (name) @match sorted { Some(true) => " ▼", Some(false) => " ▲", None => "" }
                                    }
                                }
                            } @else { th class=[classes[i]] data-col=(name) { (name) } }
                        }
                    } }
                    tbody {
                        @for row in &s.rows {
                            @let key: Option<Vec<&str>> = mapped.and_then(|m| m.key_positions.iter().map(|&i| row[i].as_deref()).collect());
                            tr data-key=[key.as_ref().and_then(|k| serde_json::to_string(k).ok())] {
                                td.pick {
                                    input type="checkbox" aria-label="Select row";
                                    @if let (Some(k), Some((_, base))) = (&key, &edit) {
                                        a.quiet href=(edit_href(base, k, &back)) { "edit" }
                                    }
                                }
                                @for (i, v) in row.iter().enumerate() {
                                    (cell(
                                        v,
                                        classes[i],
                                        info.and_then(|t| related(h, &t.foreign_keys, sources, row, i)),
                                        v.as_deref().and_then(|v| image_src(h, v)),
                                        h.cfg.show_remote_images,
                                    ))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn edit_href(base: &str, key: &[&str], back: &str) -> String {
    let mut q: Vec<(&str, &str)> = key.iter().map(|v| ("k", *v)).collect();
    if !back.is_empty() {
        q.push(("ret", back));
    }
    format!("{base}/edit?{}", query_string(&q))
}

fn range(g: &TableGrid) -> Markup {
    let (from, to) = match g.grid.limit {
        Some(l) => ((g.grid.page - 1) * l + 1, (g.grid.page * l).min(g.total)),
        None => (1, g.total),
    };
    html! {
        @if g.total == 0 { "0 rows" }
        @else { (thousands(from)) "–" (thousands(to)) " of " (thousands(g.total)) @if g.total == 1 { " row" } @else { " rows" } }
    }
}

/// Page numbers to show: first, last and the ones around the current page.
fn page_numbers(page: u64, pages: u64) -> Vec<u64> {
    let mut v = vec![1];
    v.extend(page.saturating_sub(2).max(2)..=(page + 2).min(pages));
    if v.last() != Some(&pages) {
        v.push(pages);
    }
    v.dedup();
    v
}

fn pager(base: &str, g: &TableGrid) -> Markup {
    let page = g.grid.page;
    let pages = g.grid.limit.map_or(1, |l| g.total.div_ceil(l).max(1));
    let href = |page: u64| {
        with_query(
            format!("{base}/data"),
            &grid_query(&Grid {
                page,
                ..g.grid.clone()
            }),
        )
    };
    let size = |limit: Option<u64>| {
        with_query(
            format!("{base}/data"),
            &grid_query(&Grid {
                page: 1,
                limit,
                ..g.grid.clone()
            }),
        )
    };
    let numbers = page_numbers(page, pages);
    html! {
        nav.pager aria-label="Pages" {
            @if pages > 1 {
                @if page > 1 { a href=(href(page - 1)) aria-label="Previous page" { "‹" } }
                @for (i, n) in numbers.iter().enumerate() {
                    @if i > 0 && numbers[i - 1] + 1 < *n { span.muted { "…" } }
                    a href=(href(*n)) aria-current=[(*n == page).then_some("page")] { (n) }
                }
                @if page < pages { a href=(href(page + 1)) aria-label="Next page" { "›" } }
            }
            span.spacer {}
            label { "Rows per page"
                select data-nav data-page-size {
                    @for n in PAGE_SIZES { option value=(size(Some(n))) selected[g.grid.limit == Some(n)] { (n) } }
                    @if let Some(n) = g.grid.limit.filter(|n| !PAGE_SIZES.contains(n)) { option value=(size(Some(n))) selected { (n) } }
                    option value=(size(None)) data-all-rows=(g.total) selected[g.grid.limit.is_none()] { "All" }
                }
            }
        }
    }
}

// ---- row form -----------------------------------------------------------------

/// One column in the row form.
pub struct Field<'a> {
    pub column: &'a Column,
    /// "value", "null" or "default".
    pub mode: &'static str,
    pub value: String,
    /// The stored value when editing; None when inserting.
    pub original: Option<Cell>,
}

pub struct RowForm<'a> {
    pub heading: &'static str,
    pub fields: Vec<Field<'a>>,
    pub keys: &'a [String],
    /// Grid state to return to.
    pub ret: &'a str,
    pub error: Option<&'a str>,
}

pub fn row_form(f: &Frame, h: &Here, r: &RowForm) -> Markup {
    let base = h.table_href(
        h.schema.as_deref().unwrap_or_default(),
        h.table.as_deref().unwrap_or_default(),
    );
    let is_new = r.keys.is_empty();
    let back = with_query(format!("{base}/data"), r.ret);
    layout(
        f,
        html! {
            (title(h, if r.heading == "New row" { "new" } else { "" }))
            h2 { (r.heading) }
            @if let Some(e) = r.error { (error_box(e)) }
            form.edit method="post" action=(format!("{base}/save")) {
                input type="hidden" name="_csrf" value=(f.csrf);
                input type="hidden" name="ret" value=(r.ret);
                @for k in r.keys { input type="hidden" name="k" value=(k); }
                @if is_new { input type="hidden" name="_new" value="1"; }
                table.form {
                    @for (i, d) in r.fields.iter().enumerate() {
                        @let c = d.column;
                        @let id = format!("v{i}");
                        tr {
                            th { label for=(id) { (c.name) } div.muted.small.mono { (c.data_type) } }
                            @if c.is_binary() {
                                td.mode {}
                                td { code.binary { (clip(&d.value, 200)) } div.muted.small { "Binary column: use SQL to change it." } }
                            } @else {
                                td.mode {
                                    select name=(format!("m.{i}")) data-mode-for=(id) aria-label=(format!("{} mode", c.name)) {
                                        option value="value" selected[d.mode == "value"] { "value" }
                                        @if c.nullable || d.mode == "null" { option value="null" selected[d.mode == "null"] { "NULL" } }
                                        @if is_new { option value="default" selected[d.mode == "default"] { "DEFAULT" } }
                                    }
                                }
                                td {
                                    @if d.value.len() > 80 || d.value.contains('\n') || c.data_type.to_ascii_lowercase().contains("text") || c.data_type.contains("json") {
                                        textarea id=(id) name=(format!("v.{i}")) rows="3" { "\n" (d.value) }
                                    } @else {
                                        input id=(id) name=(format!("v.{i}")) value=(d.value) autocomplete="off";
                                    }
                                    // Percent-encoded, so the browser cannot rewrite line breaks in it.
                                    @match &d.original {
                                        Some(Some(o)) => { input type="hidden" name=(format!("o.{i}")) value=(utf8_percent_encode(o, NON_ALPHANUMERIC).to_string()); }
                                        Some(None) => { input type="hidden" name=(format!("on.{i}")) value="1"; }
                                        None => {}
                                    }
                                    @if let Some(src) = image_src(h, &d.value) {
                                        a.preview href=(src) target="_blank" rel="noopener noreferrer" title="Open the image" {
                                            img src=(src) loading="lazy" decoding="async" alt=(format!("Preview of {}", c.name))
                                                referrerpolicy=[(!src.starts_with("/img/")).then_some("no-referrer")];
                                        }
                                    }
                                    @if let Some(dv) = &c.default { div.muted.small { "default: " code { (dv) } } }
                                }
                            }
                        }
                    }
                }
                div.actions {
                    button type="submit" { @if is_new { "Insert row" } @else { "Save row" } }
                    a.btn.ghost href=(back) { "Cancel" }
                }
            }
            @if !is_new {
                form.dangerzone method="post" action=(format!("{base}/rows/delete")) data-confirm="Delete this row?" {
                    input type="hidden" name="_csrf" value=(f.csrf);
                    input type="hidden" name="ret" value=(r.ret);
                    input type="hidden" name="row" value=(serde_json::to_string(r.keys).unwrap_or_default());
                    button.danger type="submit" { "Delete row" }
                }
            }
        },
    )
}

// ---- storage -------------------------------------------------------------------

pub struct History {
    pub series: Vec<crate::history::Point>,
    pub ends: Option<crate::history::Ends>,
}

pub struct StoragePage {
    pub volume: storage::Panel<storage::Volume>,
    pub dbs: storage::Panel<Vec<(String, i64)>>,
    pub free: storage::Free,
    pub facts: Vec<storage::Fact>,
    /// None when this connection has no history store (session connections).
    pub history: Option<History>,
    pub history_ready: bool,
    pub sampling: Option<u64>,
    pub host: Option<storage::Host>,
    /// The schema the sidebar shows.
    pub schema: String,
}

fn na<T>(p: &storage::Panel<T>) -> Markup {
    html! {
        @match p {
            storage::Panel::Denied => p.na { "Not available (permission): the database user may not read this." }
            storage::Panel::Missing(why) => p.na { "Not available: " (why) }
            storage::Panel::Ready(_) => {}
        }
    }
}

fn tile(label: &str, value: String, note: Option<&str>) -> Markup {
    html! {
        div.tile {
            span.label { (label) }
            strong.value { (value) }
            @if let Some(n) = note { span.note { (n) } }
        }
    }
}

fn rows_label(t: &storage::TableSize) -> Markup {
    html! {
        @match t.rows {
            Some(n) if t.rows_exact => { (thousands(n.max(0) as u64)) }
            Some(n) => { "≈ " (thousands(n.max(0) as u64)) " " span.muted.small { "estimated" } }
            None => span.muted { "–" }
        }
    }
}

/// Ranked bars, one row per item, largest first; also the table view.
fn ranked(
    caption: &str,
    name_head: &str,
    rows: &[(String, Option<String>, i64, Markup)],
    extra_head: Option<&str>,
) -> Markup {
    let max = rows.iter().map(|r| r.2).max().unwrap_or(0);
    html! {
        table.ranked {
            caption.sr { (caption) }
            thead { tr {
                th scope="col" { (name_head) }
                th.barcol scope="col" { span.sr { "Share of the largest" } }
                th.num scope="col" { "Size" }
                @if let Some(h) = extra_head { th.num scope="col" { (h) } }
            } }
            tbody {
                @for (name, href, v, extra) in rows {
                    tr {
                        th scope="row" {
                            @if let Some(href) = href { a href=(href) { (name) } } @else { (name) }
                        }
                        td.barcol { (crate::charts::bar(*v, max, &format!("{name}: {}", bytes(*v)))) }
                        td.num { (bytes(*v)) }
                        @if extra_head.is_some() { td.num { (extra) } }
                    }
                }
            }
        }
    }
}

pub fn storage(f: &Frame, h: &Here, p: &StoragePage) -> Markup {
    let db = h.db.as_deref().unwrap_or_default();
    let engine = h.cfg.engine;
    let schema_for = |s: &str| {
        if h.postgres() {
            s.to_string()
        } else {
            db.to_string()
        }
    };
    let table_href =
        |s: &str, t: &str| format!("{}/data", table_path(&h.id, db, &schema_for(s), t));
    let snapshot_form = html! {
        @if p.history_ready {
            form method="post" action=(format!("/s/{}/{}/snapshot", seg(&h.id), seg(db))) {
                input type="hidden" name="_csrf" value=(f.csrf);
                @if h.postgres() { input type="hidden" name="schema" value=(p.schema); }
                button.ghost type="submit" { "Record a snapshot now" }
            }
        }
    };
    layout(
        f,
        html! {
            div.titlebar {
                h1 { "Storage" }
                span.muted { (h.cfg.name) " · " (if engine == Engine::Sqlite { "main" } else { db }) }
            }
            div.storage {
            // ---- volume now
            section.panel aria-labelledby="st-volume" {
                h2 #st-volume { "Volume now" }
                @match &p.volume {
                    storage::Panel::Ready(v) => {
                        div.tiles {
                            (tile(match engine { Engine::Postgres => "Database size", Engine::Mysql => "Schema size", Engine::Sqlite => "File size" }, bytes(v.total), None))
                            (tile("Table data", bytes(v.data), None))
                            (tile("Indexes", bytes(v.index), None))
                            @if let Some(t) = v.toast { (tile("TOAST", bytes(t), Some("large values stored out of line"))) }
                            (tile("Tables", thousands(v.tables.len() as u64), None))
                        }
                        @let other_label = match engine { Engine::Postgres => "Other (catalogs, free space map)", Engine::Sqlite => "Other (schema, free pages)", Engine::Mysql => "Other" };
                        @let parts = [
                            crate::charts::Part { label: "Table data", value: v.data, slot: 1 },
                            crate::charts::Part { label: "Indexes", value: v.index, slot: 2 },
                            crate::charts::Part { label: "TOAST", value: v.toast.unwrap_or(0), slot: 3 },
                            crate::charts::Part { label: other_label, value: v.other, slot: 0 },
                        ];
                        (crate::charts::segmented(&parts, v.total, bytes))
                        @if engine == Engine::Mysql {
                            p.muted.small { "MySQL reports sizes per table (information_schema), so the schema size is their sum." }
                        }
                    }
                    other => { (na(other)) }
                }
            }
            @if let storage::Panel::Ready(v) = &p.volume {
                section.panel aria-labelledby="st-top" {
                    h2 #st-top { "Largest tables" }
                    @if v.tables.is_empty() { p.muted { "No tables." } } @else {
                        @let rows: Vec<_> = v.tables.iter().take(storage::TOP_TABLES).map(|t| {
                            let name = if h.postgres() && Some(&t.schema) != h.schema.as_ref() { format!("{}.{}", t.schema, t.name) } else { t.name.clone() };
                            (name, Some(table_href(&t.schema, &t.name)), t.total(), rows_label(t))
                        }).collect();
                        (ranked("Largest tables by size, with rows", "Table", &rows, Some("Rows")))
                        @if v.tables.len() > storage::TOP_TABLES {
                            p.muted.small { "The " (storage::TOP_TABLES) " largest of " (v.tables.len()) " tables. Sizes include indexes" @if h.postgres() { " and TOAST" } "." }
                        }
                    }
                }
                @if h.postgres() && v.groups.len() > 1 {
                    section.panel aria-labelledby="st-schemas" {
                        h2 #st-schemas { "Size per schema" }
                        @let rows: Vec<_> = v.groups.iter().map(|(s, b)| (s.clone(), Some(storage_path(&h.id, db, Some(s))), *b, html!{})).collect();
                        (ranked("Size per schema", "Schema", &rows, None))
                    }
                }
            }
            @if engine != Engine::Sqlite {
                section.panel aria-labelledby="st-dbs" {
                    h2 #st-dbs { (if h.postgres() { "Size per database" } else { "Size per schema (database)" }) }
                    @match &p.dbs {
                        storage::Panel::Ready(list) if list.is_empty() => { p.muted { "None visible." } }
                        storage::Panel::Ready(list) => {
                            @let rows: Vec<_> = list.iter().map(|(d, b)| (d.clone(), Some(storage_path(&h.id, d, None)), *b, html!{})).collect();
                            (ranked("Size per database", "Database", &rows, None))
                            @if h.postgres() { p.muted.small { "Databases this user may not connect to are left out." } }
                        }
                        other => { (na(other)) }
                    }
                }
            }
            // ---- growth
            section.panel aria-labelledby="st-growth" {
                h2 #st-growth { "Growth" }
                @match &p.history {
                    Some(hist) if hist.series.len() >= 2 => {
                        @let pts: Vec<(i64, i64)> = hist.series.iter().map(|p| (p.at, p.total)).collect();
                        @let tr = storage::trend(&pts);
                        @let last = *pts.last().unwrap();
                        @let span = last.0 - pts[0].0;
                        @let horizon = span.min(90 * 86_400);
                        @let proj = tr.map(|t| (last.0 + horizon, t.at((last.0 + horizon) as f64).max(0.0) as i64));
                        div.chart-wide { (crate::charts::line(&pts, proj, "Total size over time", bytes)) }
                        div.chart-narrow { (crate::charts::line_sized(340.0, &pts, proj, "Total size over time", bytes)) }
                        p.small.muted {
                            (pts.len()) " snapshots from " (crate::charts::datetime(pts[0].0)) " to " (crate::charts::datetime(last.0)) " UTC. "
                            @let change = last.1 - pts[0].1;
                            "Change: " (if change >= 0 { "+" } else { "−" }) (bytes(change.abs())) "."
                        }
                        @if let (Some(t), Some((pt, pv))) = (tr, proj) {
                            p.small {
                                strong { "Projection" } ": at the recent rate (" (if t.slope >= 0.0 { "+" } else { "−" }) (bytes((t.slope.abs() * 86_400.0) as i64)) " a day), about "
                                (bytes(pv)) " on " (crate::charts::date(pt)) ". A straight line through the snapshots, not a forecast."
                            }
                        } @else {
                            p.small.muted { "A projection appears once there are at least " (storage::PROJECTION_MIN_POINTS) " snapshots over 12 hours or more." }
                        }
                        details.tableview {
                            summary { "Show as table" }
                            table.grid { thead { tr { th { "Time (UTC)" } th.num { "Total size" } } }
                                tbody { @for p in pts.iter().rev() { tr { td { (crate::charts::datetime(p.0)) } td.num { (bytes(p.1)) } } } } }
                        }
                        @if let Some(ends) = &hist.ends {
                            @let g = storage::top_growth(&ends.first, &ends.last, 10);
                            h3 { "Fastest growing tables" }
                            @if g.is_empty() { p.muted { "No table grew between the first and the last snapshot." } } @else {
                                @let max = g.iter().map(|g| g.change()).max().unwrap_or(0);
                                table.ranked {
                                    caption.sr { "Tables that grew most between the first and last snapshot" }
                                    thead { tr { th scope="col" { "Table" } th.barcol scope="col" { span.sr { "Growth" } } th.num scope="col" { "Growth" } th.num scope="col" { "%" } th.num.opt scope="col" { "Now" } } }
                                    tbody { @for x in &g {
                                        @let name = if h.postgres() && Some(&x.schema) != h.schema.as_ref() { format!("{}.{}", x.schema, x.name) } else { x.name.clone() };
                                        tr {
                                            th scope="row" { a href=(table_href(&x.schema, &x.name)) { (name) } }
                                            td.barcol { (crate::charts::bar(x.change(), max, &format!("{name}: +{}", bytes(x.change())))) }
                                            td.num { "+" (bytes(x.change())) }
                                            td.num { @match x.percent() { Some(pc) => { "+" (format!("{pc:.0}")) "%" } None => span.muted { "new" } } }
                                            td.num.opt { (bytes(x.to)) }
                                        }
                                    } }
                                }
                            }
                        }
                        (snapshot_form)
                    }
                    Some(hist) => {
                        div.empty {
                            strong { @if hist.series.is_empty() { "No size history yet" } @else { "One snapshot so far" } }
                            @if let Some(every) = p.sampling {
                                p { "layers records a snapshot every " (storage::duration(every)) ". The chart appears after the second one." }
                            } @else {
                                p { "Databases do not keep their size history. Start layers with " code { "--history" } " (hourly) or "
                                    code { "--history 6h" } " to record sizes on a timer, or record one now." }
                            }
                            p.muted.small { "Snapshots hold table names, sizes and estimated row counts, never row data. They are kept in a local file with mode 600." }
                            (snapshot_form)
                        }
                    }
                    None => {
                        p.muted { @if h.id.starts_with('~') { "Size history is kept for connections in the config file only." } @else { "Size history is off: no history file could be found (set --history-file)." } }
                    }
                }
            }
            // ---- free space
            section.panel aria-labelledby="st-free" {
                h2 #st-free { "Free space" }
                div.tiles {
                    @match (p.free.reclaimable, p.free.file) {
                        (Some(r), Some((size, page, free))) => {
                            (tile("Reclaimable", bytes(r), Some(&format!("{} of {} pages free", thousands(free.max(0) as u64), thousands((size / page.max(1)).max(0) as u64)))))
                            (tile("Page size", bytes(page), None))
                        }
                        (Some(r), None) => (tile("Reclaimable (estimate)", bytes(r), None)),
                        (None, _) => (tile("Reclaimable", "–".into(), Some("not available"))),
                    }
                }
                p.muted.small { (p.free.how) "." }
                @match (engine, p.free.disk) {
                    (Engine::Sqlite, Some((free, total))) => {
                        div.meterrow {
                            span { "Disk holding the file (this machine)" }
                            (crate::charts::meter(total - free, total, &format!("{} free of {}", bytes(free as i64), bytes(total as i64))))
                            span.num { (bytes(free as i64)) " free of " (bytes(total as i64)) }
                        }
                    }
                    (Engine::Sqlite, None) => { p.muted.small { "Free disk space of the volume is shown when this machine's details are on." } }
                    _ => {
                        p { strong { "Server disk free: unknown." } " " (engine.label()) " does not report the server's free disk space over SQL without superuser file functions, which layers does not use." }
                    }
                }
            }
            // ---- database server
            section.panel aria-labelledby="st-server" {
                h2 #st-server { "Database server" }
                dl.facts.wide {
                    @for (label, v) in &p.facts {
                        div { dt { (label) } dd {
                            @match v {
                                storage::Panel::Ready(text) => { (text) }
                                storage::Panel::Denied => { span.na { "not available (permission)" } }
                                storage::Panel::Missing(_) => { span.na { "not available" } }
                            }
                        } }
                    }
                }
            }
            // ---- this machine
            @if let Some(m) = &p.host {
                section.panel aria-labelledby="st-host" {
                    h2 #st-host { "This machine" span.muted.small { " (where layers runs)" } }
                    p.muted.small {
                        @if engine == Engine::Sqlite { "The SQLite file is on this machine." }
                        @else if storage::is_local_host(h.cfg.host()) { "The database host is local, so its data is probably on one of these disks. layers cannot confirm that." }
                        @else { "The database runs on another host. These figures are not the database server's." }
                    }
                    dl.facts.wide {
                        div { dt { "OS" } dd { (m.os) } }
                        div { dt { "Kernel" } dd { (m.kernel) " (" (m.arch) ")" } }
                        div { dt { "CPU" } dd { (m.cpus) " × " (m.cpu_model) } }
                        div { dt { "Load" } dd { (format!("{:.2} · {:.2} · {:.2}", m.load.0, m.load.1, m.load.2)) span.muted.small { " (1, 5, 15 min)" } } }
                        div { dt { "Uptime" } dd { (storage::duration(m.uptime)) } }
                    }
                    div.meterrow {
                        span { "Memory" }
                        (crate::charts::meter(m.memory_used, m.memory_total, &format!("{} used of {}", bytes(m.memory_used as i64), bytes(m.memory_total as i64))))
                        span.num { (bytes(m.memory_used as i64)) " of " (bytes(m.memory_total as i64)) }
                    }
                    h3 { "Disks" }
                    @for d in &m.disks {
                        div.meterrow {
                            span.mono title=(d.fs) { (d.mount) }
                            (crate::charts::meter(d.total - d.free, d.total, &format!("{}: {} free of {}", d.mount, bytes(d.free as i64), bytes(d.total as i64))))
                            span.num { (bytes(d.free as i64)) " free of " (bytes(d.total as i64)) }
                        }
                    }
                }
            }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::Cond;

    #[test]
    fn star_button_is_labelled_and_escaped() {
        let out = star("a<b>\"c", "star").into_string();
        assert!(out.contains(r#"data-star="a&lt;b&gt;&quot;c""#), "{out}");
        assert!(
            out.contains(r#"aria-label="Star a&lt;b&gt;&quot;c""#),
            "{out}"
        );
        assert!(out.contains(r#"aria-pressed="false""#), "{out}");
        assert!(out.contains(r#"type="button""#), "{out}");
        assert!(!out.contains("<b>"), "{out}");
    }

    #[test]
    fn encodes_segments() {
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
        assert_eq!(table_path("~ab", "d", "s", "t?"), "/c/~ab/d/s/t%3F");
    }

    #[test]
    fn escapes_html() {
        let f = Frame {
            title: "<script>x".into(),
            ..Frame::default()
        };
        let out = error_page(&f, "<img src=x onerror=alert(1)>").into_string();
        assert!(!out.contains("<img src=x"));
        assert!(out.contains("&lt;img"));
        assert!(!out.contains("<script>x"));
    }

    #[test]
    fn writes_grid_state() {
        assert_eq!(
            grid_query(&Grid {
                page: 1,
                limit: Some(50),
                ..Grid::default()
            }),
            ""
        );
        let g = Grid {
            conds: vec![Cond {
                col: "a b".into(),
                op: Op::Eq,
                value: "x&y".into(),
            }],
            sort: Some(("id".into(), true)),
            page: 2,
            limit: None,
        };
        assert_eq!(
            grid_query(&g),
            "fc=a+b&fo=eq&fv=x%26y&sort=id&dir=desc&limit=all&page=2"
        );
    }

    #[test]
    fn formats_numbers() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(16_384), "16.0 KB");
        assert_eq!(page_numbers(1, 1), [1]);
        assert_eq!(page_numbers(1, 9), [1, 2, 3, 9]);
        assert_eq!(page_numbers(5, 9), [1, 3, 4, 5, 6, 7, 9]);
    }
}
