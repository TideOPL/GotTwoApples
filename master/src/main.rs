// SPDX-License-Identifier: GPL-3.0-or-later
//! Binary entrypoint for `gottwoapples-master`.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use gottwoapples_master::{AppState, Config, ParseOutcome, SystemClock, build_router};

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::from_env_and_args() {
        Ok(ParseOutcome::Config(cfg)) => cfg,
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Version(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("gottwoapples_master=info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let bind_addr = config.bind_addr;
    let clock = Arc::new(SystemClock::new());
    let state = AppState::new(config.clone(), clock);

    let sweep_state = Arc::clone(&state);
    let sweep_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.tick().await; // skip immediate tick
        loop {
            interval.tick().await;
            let removed = sweep_state.sweep();
            if removed > 0 {
                tracing::debug!(removed, "purged expired server entries");
            }
        }
    });

    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            error!(%bind_addr, error = %e, "failed to bind TCP listener");
            sweep_handle.abort();
            return ExitCode::FAILURE;
        }
    };

    info!(
        %bind_addr,
        ttl_secs = config.entry_ttl_secs,
        max_servers = config.max_servers,
        max_servers_per_ip = config.max_servers_per_ip,
        trusted_proxy = ?config.trusted_proxy,
        "gottwoapples-master listening"
    );

    let app = build_router(state);
    let serve_result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;

    sweep_handle.abort();

    if let Err(e) = serve_result {
        error!(error = %e, "HTTP server exited with error");
        return ExitCode::FAILURE;
    }

    info!("gottwoapples-master stopped cleanly");
    ExitCode::SUCCESS
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    info!("shutdown signal received");
}
