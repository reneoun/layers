//! HTML pages. maud escapes every interpolated value.

use crate::config::{ConnConfig, Engine};
use crate::db::{Cell, ResultSet, TableEntry, TableInfo};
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
    format!("/c/{}/{}/{}", seg(conn), seg(db), seg(schema))
}
pub fn table_path(conn: &str, db: &str, schema: &str, table: &str) -> String {
    format!(
        "/c/{}/{}/{}/{}",
        seg(conn),
        seg(db),
        seg(schema),
        seg(table)
    )
}
pub fn sql_path(conn: &str, db: &str) -> String {
    format!("/q/{}/{}", seg(conn), seg(db))
}

pub fn query_string(pairs: &[(&str, &str)]) -> String {
    let mut s = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/// Where the page sits; drives the breadcrumb bar.
#[derive(Default, Clone)]
pub struct Crumbs {
    pub conn: Option<(String, String)>, // (url id, label)
    pub engine: Option<Engine>,
    pub db: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
}

pub struct Page<'a> {
    pub title: String,
    pub crumbs: Crumbs,
    pub csrf: &'a str,
    pub token_gate: bool,
}

const FAVICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Crect x='1' y='2' width='14' height='3' rx='1' fill='%234f7cff'/%3E%3Crect x='1' y='6.5' width='14' height='3' rx='1' fill='%237a9bff'/%3E%3Crect x='1' y='11' width='14' height='3' rx='1' fill='%23a6bcff'/%3E%3C/svg%3E";

pub fn layout(p: &Page, body: Markup) -> Markup {
    let c = &p.crumbs;
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (p.title) " · layers" }
                link rel="icon" href=(FAVICON);
                link rel="stylesheet" href="/static/app.css";
                script src="/static/app.js" defer {}
            }
            body {
                header.top {
                    a.brand href="/" { span.logo {} "layers" }
                    nav.crumbs {
                        @if let Some((id, label)) = &c.conn {
                            span.sep { "/" }
                            a href=(conn_path(id)) { (label) }
                            @if let Some(db) = &c.db {
                                span.sep { "/" }
                                a href=(db_path(id, db)) { (db) }
                                @if let Some(schema) = &c.schema {
                                    @if c.engine == Some(Engine::Postgres) {
                                        span.sep { "/" }
                                        a href=(schema_path(id, db, schema)) { (schema) }
                                    }
                                    @if let Some(t) = &c.table {
                                        span.sep { "/" }
                                        a href=(table_path(id, db, schema, t)) { (t) }
                                    }
                                }
                            }
                        }
                    }
                    span.spacer {}
                    @if let (Some((id, _)), Some(db)) = (&c.conn, &c.db) {
                        a.btn.ghost href=(sql_path(id, db)) { "SQL" }
                    }
                    @if p.token_gate {
                        form method="post" action="/logout" {
                            input type="hidden" name="_csrf" value=(p.csrf);
                            button.ghost type="submit" { "Log out" }
                        }
                    }
                }
                main { (body) }
            }
        }
    }
}

pub fn flash(msg: Option<&str>) -> Markup {
    html! { @if let Some(m) = msg { p.flash { (m) } } }
}

pub fn error_box(msg: &str) -> Markup {
    html! { div.error { strong { "Error: " } (msg) } }
}

pub fn error_page(p: &Page, msg: &str) -> Markup {
    layout(
        p,
        html! { h1 { "Something went wrong" } (error_box(msg)) p { a href="/" { "Back to connections" } } },
    )
}

pub fn login(error: Option<&str>, csrf: &str) -> Markup {
    let p = Page {
        title: "Log in".into(),
        crumbs: Crumbs::default(),
        csrf,
        token_gate: false,
    };
    layout(
        &p,
        html! {
            section.card.narrow {
                h1 { "Log in" }
                @if let Some(e) = error { (error_box(e)) }
                form method="post" action="/login" {
                    input type="hidden" name="_csrf" value=(csrf);
                    label { "Access token" input type="password" name="token" autofocus required autocomplete="current-password"; }
                    button type="submit" { "Log in" }
                }
            }
        },
    )
}

pub fn home(
    p: &Page,
    saved: &[ConnConfig],
    manual: &[(String, ConnConfig)],
    error: Option<&str>,
) -> Markup {
    layout(
        p,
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
                        span.muted { (c.engine.label()) " · " (c.user) "@" (c.host) ":" (c.port())
                            @if let Some(db) = &c.database { " · " (db) } }
                    } }
                }
                @for (id, c) in manual {
                    li.card.row {
                        a.link href=(conn_path(&format!("~{id}"))) {
                            strong { (c.name) }
                            span.muted { (c.engine.label()) " · this session only" }
                        }
                        form method="post" action=(format!("/disconnect/{}", seg(id))) {
                            input type="hidden" name="_csrf" value=(p.csrf);
                            button.ghost type="submit" { "Forget" }
                        }
                    }
                }
            }
            section.card.narrow {
                h2 { "Connect" }
                form.grid2 method="post" action="/connect" {
                    input type="hidden" name="_csrf" value=(p.csrf);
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
                p.muted.small { "Kept in server memory for this browser session only; never written to disk." }
            }
        },
    )
}

pub fn list_page(
    p: &Page,
    heading: &str,
    items: &[(String, String)],
    note: Option<&str>,
) -> Markup {
    layout(
        p,
        html! {
            h1 { (heading) }
            @if let Some(n) = note { p.muted { (n) } }
            @if items.is_empty() { p.muted { "Nothing here." } }
            ul.list {
                @for (label, href) in items { li { a href=(href) { (label) } } }
            }
        },
    )
}

pub fn tables(p: &Page, base: &str, items: &[TableEntry]) -> Markup {
    layout(
        p,
        html! {
            h1 { "Tables" }
            @if items.is_empty() { p.muted { "No tables in this schema." } }
            @else {
                input.filterbox type="search" placeholder="Filter tables…" data-filter="tables";
                table.grid id="tables" {
                    thead { tr { th { "Name" } th { "Type" } th.num { "Rows" } th {} } }
                    tbody {
                        @for t in items {
                            @let href = format!("{base}/{}", seg(&t.name));
                            tr {
                                td { a href=(href) { (t.name) } }
                                td.muted { (t.kind) }
                                td.num { @match t.rows {
                                    Some(n) => { @if !t.exact { "≈ " } (n) }
                                    None => span.muted { "–" }
                                } }
                                td { a href=(format!("{href}/data")) { "data" } }
                            }
                        }
                    }
                }
            }
        },
    )
}

fn tabs(base: &str, active: &str) -> Markup {
    html! {
        nav.tabs {
            a.active[active == "structure"] href=(base) { "Structure" }
            a.active[active == "data"] href=(format!("{base}/data")) { "Data" }
            a.active[active == "new"] href=(format!("{base}/edit")) { "New row" }
            a href=(format!("{base}/export.csv")) { "Export CSV" }
        }
    }
}

pub fn structure(p: &Page, base: &str, info: &TableInfo) -> Markup {
    layout(
        p,
        html! {
            h1 { (p.crumbs.table.clone().unwrap_or_default()) }
            (tabs(base, "structure"))
            table.grid {
                thead { tr { th { "Column" } th { "Type" } th { "Null" } th { "Default" } th { "Extra" } } }
                tbody {
                    @for c in &info.columns {
                        tr {
                            td { @if info.primary_key.contains(&c.name) { span.pk title="primary key" { "PK" } " " } (c.name) }
                            td.mono { (c.data_type) }
                            td { @if c.nullable { "yes" } @else { span.muted { "no" } } }
                            td.mono { @if let Some(d) = &c.default { (d) } @else { span.muted { "–" } } }
                            td.muted { (c.extra) }
                        }
                    }
                }
            }
            h2 { "Indexes" }
            @if info.indexes.is_empty() { p.muted { "None." } }
            ul.defs { @for i in &info.indexes {
                li { strong { (i.name) } @if i.primary { " " span.pk { "PK" } } @else if i.unique { " " span.tag { "unique" } } br; code { (i.definition) } }
            } }
            h2 { "Foreign keys" }
            @if info.foreign_keys.is_empty() { p.muted { "None." } }
            ul.defs { @for f in &info.foreign_keys { li { strong { (f.name) } br; code { (f.definition) } } } }
        },
    )
}

pub struct GridView<'a> {
    pub base: String,
    pub info: &'a TableInfo,
    pub rows: &'a [Vec<Cell>],
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub sort: Option<(String, bool)>,
    pub fcol: String,
    pub fval: String,
    pub message: Option<&'a str>,
    pub error: Option<&'a str>,
}

pub fn grid(p: &Page, g: &GridView) -> Markup {
    let pages = g.total.div_ceil(g.page_size).max(1);
    let pk_idx: Vec<usize> = g
        .info
        .primary_key
        .iter()
        .filter_map(|k| g.info.columns.iter().position(|c| &c.name == k))
        .collect();
    let has_pk = !pk_idx.is_empty();
    let link = |page: u64, sort: Option<(&str, bool)>| -> String {
        let mut pairs: Vec<(&str, String)> = vec![("page", page.to_string())];
        if let Some((s, d)) = sort {
            pairs.push(("sort", s.to_string()));
            if d {
                pairs.push(("dir", "desc".into()));
            }
        }
        if !g.fval.is_empty() {
            pairs.push(("fcol", g.fcol.clone()));
            pairs.push(("fval", g.fval.clone()));
        }
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        format!("{}/data?{}", g.base, query_string(&refs))
    };
    let cur_sort = g.sort.as_ref().map(|(s, d)| (s.as_str(), *d));
    let export = {
        let mut pairs: Vec<(&str, &str)> = vec![];
        if let Some((s, d)) = cur_sort {
            pairs.push(("sort", s));
            if d {
                pairs.push(("dir", "desc"));
            }
        }
        if !g.fval.is_empty() {
            pairs.push(("fcol", &g.fcol));
            pairs.push(("fval", &g.fval));
        }
        format!("{}/export.csv?{}", g.base, query_string(&pairs))
    };
    layout(
        p,
        html! {
            h1 { (p.crumbs.table.clone().unwrap_or_default()) }
            (tabs(&g.base, "data"))
            (flash(g.message))
            @if let Some(e) = g.error { (error_box(e)) }
            form.toolbar method="get" action=(format!("{}/data", g.base)) {
                @if let Some((s, d)) = cur_sort {
                    input type="hidden" name="sort" value=(s);
                    @if d { input type="hidden" name="dir" value="desc"; }
                }
                select name="fcol" aria-label="Filter column" {
                    option value="" selected[g.fcol.is_empty()] { "any column" }
                    @for c in &g.info.columns { option value=(c.name) selected[g.fcol == c.name] { (c.name) } }
                }
                input type="search" name="fval" value=(g.fval) placeholder="contains…" aria-label="Filter text";
                button type="submit" { "Filter" }
                @if !g.fval.is_empty() { a.btn.ghost href=(format!("{}/data", g.base)) { "Clear" } }
                span.spacer {}
                span.muted { (g.total) " rows" }
                a.btn.ghost href=(export) { "Export CSV" }
            }
            @if !has_pk { p.muted.small { "This table has no primary key, so rows are read-only here. Use the SQL console to change them." } }
            div.scroll {
                table.grid.data {
                    thead { tr {
                        @if has_pk { th {} }
                        @for c in &g.info.columns {
                            @let (next_desc, arrow) = match cur_sort {
                                Some((s, d)) if s == c.name => (!d, if d { " ▼" } else { " ▲" }),
                                _ => (false, ""),
                            };
                            th { a href=(link(1, Some((&c.name, next_desc)))) title=(c.data_type) { (c.name) (arrow) } }
                        }
                    } }
                    tbody {
                        @for row in g.rows {
                            tr {
                                @if has_pk {
                                    @let keys: Vec<(&str, &str)> = pk_idx.iter().map(|i| ("k", row[*i].as_deref().unwrap_or(""))).collect();
                                    td { a href=(format!("{}/edit?{}", g.base, query_string(&keys))) { "edit" } }
                                }
                                @for cell in row {
                                    @match cell {
                                        Some(v) => td title=(clip(v, 2000)) { (clip(v, 200)) },
                                        None => td.null { "NULL" },
                                    }
                                }
                            }
                        }
                    }
                }
            }
            @if g.rows.is_empty() { p.muted { "No rows." } }
            nav.pager {
                @if g.page > 1 { a.btn.ghost href=(link(g.page - 1, cur_sort)) { "← Prev" } }
                span.muted { "Page " (g.page) " of " (pages) }
                @if g.page < pages { a.btn.ghost href=(link(g.page + 1, cur_sort)) { "Next →" } }
            }
        },
    )
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max).collect();
        t.push('…');
        t
    }
}

pub struct EditView<'a> {
    pub base: String,
    pub info: &'a TableInfo,
    /// Existing row values, or None for a new row.
    pub row: Option<&'a [Cell]>,
    /// Values to show instead of `row` (after a failed save).
    pub shown: Option<&'a [Cell]>,
    pub keys: &'a [String],
    pub error: Option<&'a str>,
}

pub fn edit(p: &Page, e: &EditView) -> Markup {
    let is_new = e.row.is_none();
    layout(
        p,
        html! {
            h1 { (p.crumbs.table.clone().unwrap_or_default()) ": " @if is_new { "new row" } @else { "edit row" } }
            (tabs(&e.base, if is_new { "new" } else { "" }))
            @if let Some(err) = e.error { (error_box(err)) }
            form.edit method="post" action=(format!("{}/save", e.base)) {
                input type="hidden" name="_csrf" value=(p.csrf);
                @for k in e.keys { input type="hidden" name="k" value=(k); }
                @if is_new { input type="hidden" name="_new" value="1"; }
                table.form {
                    @for (i, c) in e.info.columns.iter().enumerate() {
                        @let orig: Option<String> = e.row.and_then(|r| r.get(i)).cloned().flatten();
                        @let orig_null = e.row.is_some() && orig.is_none();
                        @let auto = c.default.is_some() || !c.extra.is_empty();
                        @let shown: Option<Cell> = e.shown.and_then(|s| s.get(i)).cloned();
                        @let mode = match &shown {
                            Some(None) => "null",
                            Some(Some(_)) => "value",
                            None if is_new => if auto { "default" } else if c.nullable { "null" } else { "value" },
                            None => if orig_null { "null" } else { "value" },
                        };
                        @let o = orig.clone().unwrap_or_default();
                        @let v = shown.clone().flatten().unwrap_or_else(|| o.clone());
                        tr {
                            th { label for=(format!("v{i}")) { (c.name) } div.muted.small.mono { (c.data_type) } }
                            td.mode {
                                select name=(format!("m.{i}")) data-mode-for=(format!("v{i}")) aria-label=(format!("{} mode", c.name)) {
                                    option value="value" selected[mode == "value"] { "value" }
                                    @if c.nullable || orig_null { option value="null" selected[mode == "null"] { "NULL" } }
                                    @if is_new { option value="default" selected[mode == "default"] { "DEFAULT" } }
                                }
                            }
                            td {
                                @if v.len() > 80 || v.contains('\n') || c.data_type.contains("text") || c.data_type.contains("json") {
                                    textarea id=(format!("v{i}")) name=(format!("v.{i}")) rows="3" { "\n" (v) }
                                } @else {
                                    input id=(format!("v{i}")) name=(format!("v.{i}")) value=(v);
                                }
                                @if !is_new {
                                    input type="hidden" name=(format!("o.{i}")) value=(utf8_percent_encode(&o, NON_ALPHANUMERIC).to_string());
                                    @if orig_null { input type="hidden" name=(format!("on.{i}")) value="1"; }
                                }
                                @if let Some(d) = &c.default { div.muted.small { "default: " code { (d) } } }
                            }
                        }
                    }
                }
                div.actions {
                    button type="submit" { @if is_new { "Insert" } @else { "Save" } }
                    a.btn.ghost href=(format!("{}/data", e.base)) { "Cancel" }
                }
            }
            @if !is_new {
                form.danger method="post" action=(format!("{}/delete", e.base)) data-confirm="Delete this row? This cannot be undone." {
                    input type="hidden" name="_csrf" value=(p.csrf);
                    @for k in e.keys { input type="hidden" name="k" value=(k); }
                    button.danger type="submit" { "Delete row" }
                }
            }
        },
    )
}

pub struct SqlView<'a> {
    pub action: String,
    pub sql: &'a str,
    pub read_only: bool,
    pub sets: &'a [ResultSet],
    pub error: Option<&'a str>,
    pub ran: bool,
    pub max_rows: usize,
    pub elapsed_ms: Option<u128>,
}

pub fn sql_console(p: &Page, v: &SqlView) -> Markup {
    layout(
        p,
        html! {
            h1 { "SQL" }
            form.sql method="post" action=(v.action) {
                input type="hidden" name="_csrf" value=(p.csrf);
                textarea #sql name="sql" rows="8" spellcheck="false" placeholder="SELECT … (Ctrl+Enter runs)" aria-label="SQL" autofocus { (v.sql) }
                div.actions {
                    button type="submit" { "Run" }
                    label.check { input type="checkbox" name="read_only" value="1" checked[v.read_only]; " read-only transaction" }
                    span.spacer {}
                    button.ghost type="submit" formaction=(format!("{}/export.csv", v.action)) title="Runs the SQL again in a read-only transaction and downloads the rows" { "Export CSV" }
                }
            }
            @if v.ran {
                @if let Some(ms) = v.elapsed_ms { p.muted.small { "Finished in " (ms) " ms" } }
                @for (i, s) in v.sets.iter().enumerate() {
                    section.result {
                        h3 { "Statement " (i + 1) }
                        @if s.columns.is_empty() {
                            p { @if let Some(n) = s.affected { (n) " rows affected" } @else { "OK" } }
                        } @else {
                            p.muted.small { (s.total_rows) " rows"
                                @if s.total_rows > s.rows.len() { " (showing the first " (v.max_rows) ")" } }
                            div.scroll { table.grid.data {
                                thead { tr { @for c in &s.columns { th { (c) } } } }
                                tbody { @for r in &s.rows { tr { @for cell in r {
                                    @match cell { Some(x) => td title=(clip(x, 2000)) { (clip(x, 200)) }, None => td.null { "NULL" } }
                                } } } }
                            } }
                        }
                    }
                }
                @if v.sets.is_empty() && v.error.is_none() { p.muted { "No result." } }
                @if let Some(e) = v.error { (error_box(e)) }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments() {
        assert_eq!(seg("a b/c"), "a%20b%2Fc");
        assert_eq!(seg("my_table-1.x~"), "my_table-1.x~");
        assert_eq!(table_path("~ab", "d", "s", "t?"), "/c/~ab/d/s/t%3F");
    }

    #[test]
    fn escapes_html() {
        let p = Page {
            title: "<script>".into(),
            crumbs: Crumbs::default(),
            csrf: "x",
            token_gate: false,
        };
        let out = error_page(&p, "<img src=x onerror=alert(1)>").into_string();
        assert!(!out.contains("<img src=x"));
        assert!(out.contains("&lt;img"));
        assert!(!out.contains("<script>alert"));
        assert!(!out.contains("<title><script>"));
    }
}
