use std::{fs::File, path::Path, process::ExitCode, sync::Arc, time::Duration};

use paperjet::{
    api::{self, AppState},
    config::Config,
    store::Store,
    templates::Templates,
    worker::{self, Signals},
};
use tokio::{net::TcpListener, sync::watch};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let env_file = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    // Only the position: the error's own text would print the line, and the
    // line may hold a password.
    match env_file {
        Err(dotenvy::Error::LineParse(_, position)) => {
            tracing::error!(".env has a line that cannot be read, near character {position}. Values with spaces need quotes");
            return ExitCode::FAILURE;
        }
        Err(e) if !e.not_found() => {
            tracing::error!(".env cannot be read: {e}");
            return ExitCode::FAILURE;
        }
        _ => {}
    }
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let config = Config::from_env().map_err(|e| format!("setting problem: {e}"))?;
    let templates = Templates::new(&config.templates_dir);
    let found = templates
        .list()
        .map_err(|e| format!("templates folder {}: {e}", config.templates_dir.display()))?;

    if let Some(folder) = config.database_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(|e| format!("folder {}: {e}", folder.display()))?;
    }
    let _lock = lock(&config.database_path)?;
    let store = Store::open(&config.database_path).await.map_err(|e| format!("database: {e}"))?;
    let interrupted = store.recover().await.map_err(|e| format!("database: {e}"))?;
    if interrupted > 0 {
        tracing::warn!("{interrupted} mail(s) were cut off by the last stop and marked 'interrupted'");
    }

    let address = format!("{}:{}", config.host, config.port);
    let listener = TcpListener::bind(&address).await.map_err(|e| format!("cannot listen on {address}: {e}"))?;

    let signals = Signals::default();
    let (stop, stopped) = watch::channel(false);
    let workers = worker::start(&config, &store, &signals, &stopped)?;
    tracing::info!(
        profiles = config.profiles.len(), templates = found.len(),
        "paperjet is running at http://{address} (API page: http://{address}/swagger-ui)"
    );

    let state = AppState { config: Arc::new(config), store: store.clone(), templates, signals };
    let result = axum::serve(listener, api::router(state))
        .with_graceful_shutdown(async move {
            stop_requested().await;
            tracing::info!("stopping; a mail being sent will finish first");
            let _ = stop.send(true);
        })
        .await;

    let finish = async {
        for w in workers {
            let _ = w.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(30), finish).await.is_err() {
        tracing::warn!("a mail was still being sent; it will be marked 'interrupted' at the next start");
    }
    store.close().await;
    result.map_err(|e| e.to_string())
}

/// Two servers on one database would send mails twice, so only one may run.
fn lock(database: &Path) -> Result<File, String> {
    let path = database.with_extension("lock");
    let file = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.try_lock()
        .map_err(|_| format!("another paperjet is already using {}", database.display()))?;
    Ok(file)
}

async fn stop_requested() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = interrupt => {}, _ = terminate => {} }
}
