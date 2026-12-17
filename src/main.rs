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

    let state = layers::AppState::new(connections, args.token.clone(), allowed_hosts);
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
