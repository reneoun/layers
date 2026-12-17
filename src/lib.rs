//! layers: a small web UI to browse, query and edit PostgreSQL, MySQL and SQLite databases.

pub mod catalog;
pub mod config;
pub mod db;
pub mod images;
pub mod parse;
pub mod session;
pub mod sql;
pub mod views;
pub mod web;

use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use axum::{Router, middleware};
use config::ConnConfig;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct AppState {
    pub connections: Vec<ConnConfig>,
    /// When set, every page except /login needs this token first.
    pub token: Option<String>,
    /// When set, requests whose Host header is not in the list are refused.
    pub allowed_hosts: Option<Vec<String>>,
    pub pools: Mutex<HashMap<String, db::Pool>>,
    pub sessions: Mutex<HashMap<String, session::Session>>,
}

impl AppState {
    pub fn new(
        connections: Vec<ConnConfig>,
        token: Option<String>,
        allowed_hosts: Option<Vec<String>>,
    ) -> Arc<AppState> {
        Arc::new(AppState {
            connections,
            token: token.filter(|t| !t.is_empty()),
            allowed_hosts,
            pools: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
        })
    }
}

/// Host names that are always allowed on a loopback bind.
pub fn loopback_hosts() -> Vec<String> {
    vec!["localhost".into(), "127.0.0.1".into(), "::1".into()]
}

pub fn app(state: Arc<AppState>) -> Router {
    let table = "/c/{conn}/{db}/{schema}/{table}";
    Router::new()
        .route("/", get(web::home))
        .route("/login", get(web::login_get).post(web::login_post))
        .route("/logout", post(web::logout))
        .route("/connect", post(web::connect))
        .route("/disconnect/{id}", post(web::disconnect))
        .route("/c/{conn}", get(web::conn_root))
        .route("/c/{conn}/{db}", get(web::db_root))
        .route("/c/{conn}/{db}/{schema}", get(web::schema_root))
        .route(table, get(web::structure))
        .route(
            &format!("{table}/data"),
            get(web::data).post(web::data_post),
        )
        .route(&format!("{table}/edit"), get(web::edit_get))
        .route(&format!("{table}/save"), post(web::save))
        .route(&format!("{table}/rows/delete"), post(web::rows_delete))
        .route(&format!("{table}/rows/export.csv"), post(web::rows_export))
        .route(&format!("{table}/export.csv"), get(web::export_table))
        .route("/t/{conn}/{db}/{schema}", post(web::tables_action))
        .route("/q/{conn}/{db}", get(web::sql_get).post(web::sql_post))
        .route("/q/{conn}/{db}/export.csv", post(web::sql_export))
        .route("/img/{conn}", get(web::image))
        .route("/static/{name}", get(web::asset))
        // Long scripts and large row selections.
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session::guard,
        ))
        .with_state(state)
}
