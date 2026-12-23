use clap::Parser;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Browse, query and edit PostgreSQL, MySQL and SQLite databases in the browser.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// TOML file with saved connections.
    #[arg(long, env = "LAYERS_CONFIG")]
    config: Option<PathBuf>,

    /// Address to listen on. Keep it on loopback unless you know why not.
    #[arg(long, env = "LAYERS_BIND", default_value = "127.0.0.1:7290")]
    bind: SocketAddr,

    /// Require this token before any page is shown. Prefer the environment
    /// variable: command-line arguments are visible to other local users.
    #[arg(long, env = "LAYERS_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Extra host name allowed in the Host header (repeatable). On a loopback
    /// bind only localhost, 127.0.0.1 and ::1 are accepted by default.
    #[arg(long = "allow-host")]
    allow_host: Vec<String>,

    /// Record database sizes on a timer for the Storage page's growth charts,
    /// e.g. --history (hourly) or --history 6h. Read-only catalog queries only.
    #[arg(long, env = "LAYERS_HISTORY", num_args = 0..=1, default_missing_value = "1h", value_name = "INTERVAL")]
    history: Option<String>,

    /// Where size history is kept (created with mode 600 on the first snapshot).
    /// Default: ~/.local/share/layers/history.sqlite
    #[arg(long, env = "LAYERS_HISTORY_FILE", value_name = "PATH")]
    history_file: Option<PathBuf>,

    /// Never show OS, CPU, memory and disks of this machine on the Storage page.
    #[arg(long, env = "LAYERS_NO_HOST_INFO")]
    no_host_info: bool,

    /// Show this machine's details even when not bound to loopback.
    #[arg(long, conflicts_with = "no_host_info")]
    host_info: bool,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let connections = match &args.config {
        Some(path) => match layers::config::load(path) {
            Ok((conns, warnings)) => {
                for w in warnings {
                    eprintln!("warning: {w}");
                }
                conns
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(2);
            }
        },
        None => Vec::new(),
    };

    let loopback = args.bind.ip().is_loopback();
    let allowed_hosts = if loopback {
        let mut hosts = layers::loopback_hosts();
        hosts.extend(args.allow_host.iter().cloned());
        Some(hosts)
    } else if !args.allow_host.is_empty() {
        Some(args.allow_host.clone())
    } else {
        None
    };

    if !loopback {
        eprintln!();
        eprintln!(
            "!!! WARNING: layers is listening on {}, not on loopback.",
            args.bind
        );
        eprintln!("!!! Anyone who can reach this address can read and change your databases");
        if args.token.as_deref().unwrap_or("").is_empty() {
            eprintln!("!!! and NO TOKEN IS SET. Set LAYERS_TOKEN, or bind to 127.0.0.1.");
        } else {
            eprintln!("!!! who knows the token. Traffic is plain HTTP: put TLS in front of it.");
        }
        eprintln!();
    }

    let sample_every = match args.history.as_deref().map(layers::storage::parse_interval) {
        None => None,
        Some(Ok(secs)) => Some(secs),
        Some(Err(e)) => {
            eprintln!("error: --history: {e}");
            std::process::exit(2);
        }
    };
    let history = args
        .history_file
        .clone()
        .or_else(layers::history::default_path)
        .map(layers::history::Store::new);
    if sample_every.is_some() && history.is_none() {
        eprintln!("error: --history needs --history-file (no home folder found)");
        std::process::exit(2);
    }
    let extras = layers::Extras {
        history,
        sample_every,
        host_info: !args.no_host_info && (loopback || args.host_info),
    };
    let state =
        layers::AppState::with_extras(connections, args.token.clone(), allowed_hosts, extras);
    if let Some(every) = sample_every {
        println!(
            "recording database sizes every {} to {}",
            layers::storage::duration(every),
            state
                .extras
                .history
                .as_ref()
                .map(|h| h.path().display().to_string())
                .unwrap_or_default()
        );
        layers::spawn_sampler(state.clone(), every);
    }
    let n = state.connections.len();
    let app = layers::app(state);

    let listener = match tokio::net::TcpListener::bind(args.bind).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: cannot listen on {}: {e}", args.bind);
            std::process::exit(1);
        }
    };
    println!(
        "layers {} listening on http://{} ({} saved connection{})",
        env!("CARGO_PKG_VERSION"),
        args.bind,
        n,
        if n == 1 { "" } else { "s" }
    );
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
    {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
