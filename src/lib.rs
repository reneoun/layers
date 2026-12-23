//! layers: a small web UI to browse, query and edit PostgreSQL, MySQL and SQLite databases.

pub mod catalog;
pub mod charts;
pub mod config;
pub mod db;
pub mod graph;
pub mod graph_page;
pub mod history;
pub mod images;
pub mod parse;
pub mod session;
pub mod sql;
pub mod storage;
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
    pub extras: Extras,
}

/// Optional parts: size history and the "this machine" panel.
#[derive(Default)]
pub struct Extras {
    /// Where size snapshots are kept. Without it there is no history.
    pub history: Option<history::Store>,
    /// Seconds between automatic snapshots; none means only on request.
    pub sample_every: Option<u64>,
    /// Show OS, CPU, memory and disks of the machine layers runs on.
    pub host_info: bool,
}

impl AppState {
    pub fn new(
        connections: Vec<ConnConfig>,
        token: Option<String>,
        allowed_hosts: Option<Vec<String>>,
    ) -> Arc<AppState> {
        AppState::with_extras(connections, token, allowed_hosts, Extras::default())
    }

    pub fn with_extras(
        connections: Vec<ConnConfig>,
        token: Option<String>,
        allowed_hosts: Option<Vec<String>>,
        extras: Extras,
    ) -> Arc<AppState> {
        Arc::new(AppState {
            connections,
            token: token.filter(|t| !t.is_empty()),
            allowed_hosts,
            pools: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            extras,
        })
    }

    /// The shared pool of a saved connection for one database.
    pub fn saved_pool(&self, cfg: &ConnConfig, db: Option<&str>) -> db::Pool {
        self.pool(&format!("c:{}", cfg.name), cfg, db)
    }

    /// Pool for a database. PostgreSQL needs one pool per database; MySQL
    /// shares one pool per server and qualifies names instead.
    pub fn pool(&self, key: &str, cfg: &ConnConfig, db: Option<&str>) -> db::Pool {
        let db = match cfg.engine {
            config::Engine::Postgres => Some(
                db.map(str::to_string)
                    .or_else(|| cfg.database.clone())
                    .unwrap_or_else(|| "postgres".into()),
            ),
            config::Engine::Mysql => cfg.database.clone(),
            // One file, one database.
            config::Engine::Sqlite => None,
        };
        let key = format!("{key}\u{0}{}", db.as_deref().unwrap_or(""));
        let mut pools = self.pools.lock().unwrap();
        pools
            .entry(key)
            .or_insert_with(|| db::Pool::new(cfg, db.as_deref()))
            .clone()
    }
}

/// Record a size snapshot of one database of a saved connection.
pub async fn record_snapshot(state: &AppState, cfg: &ConnConfig, db: &str) -> Result<(), String> {
    let store = state
        .extras
        .history
        .as_ref()
        .ok_or("size history is not set up")?;
    let pool = state.saved_pool(cfg, Some(db));
    let (total, tables) = storage::snapshot(&pool, cfg, db).await?;
    store
        .record(&cfg.name, db, history::now(), total, &tables)
        .await
}

/// Take snapshots on a timer: of each saved connection's configured
/// database, and of every database that already has history.
pub fn spawn_sampler(state: Arc<AppState>, every: u64) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(every));
        loop {
            tick.tick().await;
            for cfg in &state.connections {
                let mut dbs = match (cfg.engine, &cfg.database) {
                    (config::Engine::Sqlite, _) => vec!["main".to_string()],
                    (_, Some(db)) => vec![db.clone()],
                    _ => vec![],
                };
                if let Some(store) = &state.extras.history {
                    for db in store.databases(&cfg.name).await {
                        if !dbs.contains(&db) {
                            dbs.push(db);
                        }
                    }
                }
                for db in dbs {
                    if let Err(e) = record_snapshot(&state, cfg, &db).await {
                        eprintln!("history: {} / {db}: {e}", cfg.name);
                    }
                }
            }
        }
    });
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
        .route("/g/{conn}/{db}", get(web::graph))
        .route("/s/{conn}/{db}", get(web::storage))
        .route("/s/{conn}/{db}/snapshot", post(web::snapshot))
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
