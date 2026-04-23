mod alexa;
mod app;
mod catalog;
mod config;

use std::net::SocketAddr;

use anyhow::Context;
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

use crate::app::build_router;
use crate::catalog::Catalog;
use crate::config::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let cli = Cli::parse();
    let settings = cli.into_settings()?;
    let addr: SocketAddr = settings.bind;
    let catalog = Catalog::scan(&settings).context("failed to scan media catalog")?;

    info!(
        tracks = catalog.len(),
        playlists = catalog.playlist_len(),
        media_root = %settings.media_root.display(),
        playlist_root = ?settings.playlist_root.as_ref().map(|path| path.display().to_string()),
        sample_track = ?settings.sample_track.as_ref().map(|path| path.display().to_string()),
        "catalog loaded"
    );
    let app = build_router(settings, catalog);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("failed to bind to {addr}"))?;

    info!("listening on http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server exited with error")?;

    Ok(())
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "alexa_my_music=debug,tower_http=info".into()),
        )
        .with_target(false)
        .compact()
        .init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};

        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                let _ = stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
