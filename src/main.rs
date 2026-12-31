mod acl;
mod admin;
mod affinity;
mod aggregate;
mod ai;
mod auth;
mod console;
mod files;
mod history;
mod index;
mod lease;
mod llm;
mod metrics;
mod model;
mod oidc;
mod plugins;
mod policy;
mod pool;
mod proxy;
mod routing;
mod runtime;
mod sse;
mod stream;
mod tls;
mod web;
mod workers;

use anyhow::{Context, Result};
use clap::Parser;
use runtime::Runtime;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Bind only to the management network.
    #[arg(long, default_value = "127.0.0.1:9080", env = "GATEPINE_ADMIN")]
    admin: SocketAddr,
    #[arg(long, default_value = "./data", env = "GATEPINE_DATA_DIR")]
    data_dir: PathBuf,
    #[arg(long, default_value_t = 8192, env = "GATEPINE_MAX_CONNECTIONS")]
    max_connections: usize,
    /// Grace period at shutdown for established TCP and TLS passthrough relays.
    #[arg(long, default_value_t = 0, env = "GATEPINE_TCP_DRAIN_SECONDS",
        value_parser = clap::value_parser!(u64).range(0..=runtime::DRAIN_SECONDS))]
    tcp_drain_seconds: u64,
    /// Persist up to this many UTC hours of aggregate metrics. Zero disables history.
    #[arg(long, default_value_t = 0, env = "GATEPINE_METRICS_HISTORY_HOURS",
        value_parser = clap::value_parser!(u16).range(0..=metrics::hourly::MAX_HOURS as i64))]
    metrics_history_hours: u16,
}

fn ensure_dir(path: &Path) -> Result<()> {
    let mut dir = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(path)?;
    Ok(())
}
async fn stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}};
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("gatepine=info")),
        )
        .init();
    let args = Args::parse();
    let path = args.data_dir;
    ensure_dir(&path)?;
    ensure_dir(&path.join("sites"))?;
    ensure_dir(&path.join("certs"))?;
    let guard = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.join(".gatepine.lock"))?;
    guard.try_lock().context("数据目录正被其他实例使用")?;
    let socket = TcpListener::bind(args.admin)
        .await
        .context("管理端口绑定失败")?;
    let auth = Arc::new(auth::Auth::open(&path.join("auth.db"))?);
    let history = Arc::new(history::History::open(&path.join("gateway.db"))?);
    history.recover_operations()?;
    let count = workers::configured()?;
    let (_guard, workers) = workers::Workers::start(count)?;
    let rt = Runtime::new(
        &path,
        history,
        args.max_connections,
        workers,
        socket.local_addr()?.port(),
    )?;
    rt.restore().await?;
    tokio::spawn(pool::run(rt.clone()));
    tracing::info!(workers=count,admin=%socket.local_addr()?,revision=rt.snapshot().revision,ready=rt.snapshot().ready,"GatePine");
    let (hourly, archive) =
        metrics::hourly::start(&path, rt.metrics.clone(), args.metrics_history_hours);
    let router = admin::router(rt.clone(), auth, hourly);
    let shutdown = rt.clone();
    axum::serve(
        socket,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        stop().await;
        shutdown.shutdown(args.tcp_drain_seconds).await;
    })
    .await?;
    rt.drain().await;
    rt.plugins.drain().await;
    archive.finish().await;
    Ok(())
}
