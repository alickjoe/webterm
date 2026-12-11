use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use axum::{ServiceExt, extract::Request};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use webterm_backend::{app::AppState, config::Config, service, services::db::Db};

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const FORCE_SHUTDOWN_AFTER: Duration = Duration::from_secs(10);

fn init_logging(production: bool) {
    let default = if production { "info" } else { "debug" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(format!(
            "webterm_backend={default},tower_http=info,russh=warn,warn"
        ))
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if production {
        builder.json().init();
    } else {
        builder.init();
    }
}

/// Binds like Node's `listen(port)`: dual-stack `::`, falling back to IPv4.
async fn bind(port: u16) -> std::io::Result<TcpListener> {
    match TcpListener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))).await {
        Ok(l) => Ok(l),
        Err(_) => TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await,
    }
}

async fn shutdown_signal() -> &'static str {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
        "SIGTERM"
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<&'static str>();
    tokio::select! {
        s = ctrl_c => s,
        s = term => s,
    }
}

#[tokio::main]
async fn main() {
    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Invalid configuration: {e:#}");
            std::process::exit(1);
        }
    };
    init_logging(config.is_production());
    config.warn_insecure_defaults();

    if let Err(e) = run(config).await {
        tracing::error!(error = format!("{e:#}"), "Failed to start server");
        std::process::exit(1);
    }
}

async fn run(config: Config) -> anyhow::Result<()> {
    let db = Db::open(&config.db_path)?;
    tracing::info!(path = %config.db_path, "Database initialized");

    let port = config.port;
    let node_env = config.node_env.clone();
    let state = AppState::new(config, db.clone());

    let terminals = state.terminals.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_INTERVAL);
        tick.tick().await;
        loop {
            tick.tick().await;
            terminals.sweep().await;
        }
    });

    let listener = bind(port).await?;
    tracing::info!("WebTerm backend running on port {port} [{node_env}]");

    let app = service(state.clone());
    let shutdown_state = state.clone();
    axum::serve(listener, ServiceExt::<Request>::into_make_service(app))
        .with_graceful_shutdown(async move {
            let signal = shutdown_signal().await;
            tracing::info!("Received {signal}, shutting down gracefully...");
            tokio::spawn(async {
                tokio::time::sleep(FORCE_SHUTDOWN_AFTER).await;
                tracing::warn!("Force shutdown after timeout");
                std::process::exit(1);
            });
            // Open SSE streams would otherwise keep the server alive.
            shutdown_state.terminals.close_all().await;
            shutdown_state.sftp.close_all().await;
        })
        .await?;

    db.close().await?;
    tracing::info!("Server shut down");
    Ok(())
}
