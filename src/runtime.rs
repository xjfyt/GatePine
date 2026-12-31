//! Prepare every fallible resource before committing a new configuration.
//! A single publication worker owns the SQLite write and the in-memory swap.
use crate::{
    files,
    history::{History, OperationId},
    metrics::Metrics,
    model::*,
    policy::{self, Policies},
    pool::Pool,
    proxy, routing, stream,
    tls::{self, TlsIndex},
    web,
};
use anyhow::{Context, Result, ensure};
use arc_swap::ArcSwap;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{Mutex, Semaphore},
};
use tokio_util::sync::CancellationToken;

pub(crate) const DRAIN_SECONDS: u64 = 10;

pub enum Candidate {
    New(Box<Config>),
    Restore(u64),
}

pub struct Snapshot {
    pub ready: bool,
    pub index: crate::index::Index,
    pub revision: u64,
    pub config: Arc<Config>,
    pub tls: TlsIndex,
}
pub struct Runtime {
    workers: crate::workers::Workers,
    pub metrics: Arc<Metrics>,
    pub aggregate: crate::aggregate::Registry,
    admin_port: u16,
    pub llm: Arc<crate::llm::Registry>,
    pub ai_capacity: Arc<Semaphore>,
    pub ai: Arc<crate::ai::stats::Registry>,
    pub pool: Arc<Pool>,
    pub plugins: crate::plugins::Host,
    pub policies: Arc<Policies>,
    pub client: proxy::Client,
    pub sites: PathBuf,
    pub certs: PathBuf,
    pub history: Arc<History>,
    pub cancel: CancellationToken,
    tcp_deadline: OnceLock<tokio::time::Instant>,
    snapshot: ArcSwap<Snapshot>,
    bound: Mutex<HashMap<String, Binding>>,
    limit: usize,
    pub(crate) capacity: Arc<Semaphore>,
}
struct Binding {
    listener: Listener,
    stop: CancellationToken,
}
enum Socket {
    Tcp(TcpListener),
    Udp(UdpSocket),
}
struct Prepared {
    config: Arc<Config>,
    tls: TlsIndex,
    sockets: Vec<(Listener, Socket)>,
}
pub struct Report {
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
    pub trusted_proxy_changes: Vec<String>,
}

fn unchanged(a: &Listener, b: &Listener) -> bool {
    a.bind == b.bind && a.port == b.port && a.protocol == b.protocol
}
fn validate(cfg: &Config, sites: &Path, certs: &Path) -> Result<TlsIndex> {
    routing::validate(cfg)?;
    policy::validate(cfg)?;
    ensure!(
        cfg.listeners.len() <= 512 && cfg.routes.len() <= 32768 && cfg.services.len() <= 4096,
        "超出单实例配置上限"
    );
    for route in &cfg.routes {
        if route.action == "static" {
            files::check(sites, &route.mount)?;
        }
    }
    tls::build(cfg, certs)
}
fn diff(old: &Config, new: &Config) -> Report {
    let mut changes = Vec::new();
    let mut warnings = Vec::new();
    macro_rules! compare {
        ($kind:ident,$label:expr) => {{
            let before: HashMap<_, _> = old.$kind.iter().map(|x| (&x.id, x)).collect();
            let after: HashMap<_, _> = new.$kind.iter().map(|x| (&x.id, x)).collect();
            for x in &old.$kind {
                if !after.contains_key(&x.id) {
                    changes.push(format!("移除{} · {}", $label, x.id));
                }
            }
            for x in &new.$kind {
                match before.get(&x.id) {
                    Some(prev) if *prev == x => (),
                    Some(_) => changes.push(format!("更新{} · {}", $label, x.id)),
                    None => changes.push(format!("新增{} · {}", $label, x.id)),
                }
            }
        }};
    }
    compare!(listeners, "监听");
    compare!(services, "服务");
    compare!(routes, "路由");
    compare!(certificates, "证书");
    compare!(policies, "策略");
    compare!(ai_targets, "AI 部署");
    let mut trusted_proxy_changes = Vec::new();
    for l in &new.listeners {
        let previous = old
            .listeners
            .iter()
            .find(|prev| prev.id == l.id)
            .map_or(&[][..], |prev| prev.trusted_proxies.as_slice());
        if previous != l.trusted_proxies {
            trusted_proxy_changes.push(l.id.clone());
            warnings.push(format!(
                "监听 {} 的可信代理配置已改变，请核对客户端来源和 IP 访问规则。",
                l.id
            ));
        }
        let new_binding = !old.listeners.iter().any(|prev| unchanged(prev, l));
        if new_binding
            && l.protocol == "udp"
            && l.bind
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_unspecified())
        {
            warnings.push(format!(
                "UDP 监听 {} 使用通配地址。多网卡环境需要保留回包源地址时，请按本机 IP 分别绑定。",
                l.id
            ));
        }
        if new_binding {
            warnings.push(format!(
                "{} 预绑定通过。宿主端口映射及外部可达性需要单独核实。",
                l.id
            ));
        }
    }
    Report {
        changes,
        warnings,
        trusted_proxy_changes,
    }
}
impl Runtime {
    pub fn new(
        data: &Path,
        history: Arc<History>,
        max_connections: usize,
        workers: crate::workers::Workers,
        admin_port: u16,
    ) -> Result<Arc<Self>> {
        ensure!((1..=1_000_000).contains(&max_connections), "无效的连接上限");
        let pool = Arc::new(Pool::new());
        let client = proxy::Client::with_resolver(pool.resolver())?;
        let empty = Config::default();
        let certs = data.join("certs");
        let tls = tls::build(&empty, &certs)?;
        Ok(Arc::new(Self {
            workers,
            sites: data.join("sites"),
            certs,
            history,
            client,
            pool,
            plugins: crate::plugins::Host::from_env()?,
            policies: Arc::new(Policies::new()),
            metrics: Arc::new(Metrics::new()),
            aggregate: Default::default(),
            admin_port,
            llm: Arc::default(),
            ai_capacity: Arc::new(Semaphore::new(crate::ai::capacity()?)),
            ai: Arc::default(),
            snapshot: ArcSwap::from_pointee(Snapshot {
                ready: false,
                index: Default::default(),
                revision: 0,
                config: Arc::new(empty),
                tls,
            }),
            bound: Mutex::new(HashMap::new()),
            limit: max_connections,
            capacity: Arc::new(Semaphore::new(max_connections)),
            cancel: CancellationToken::new(),
            tcp_deadline: OnceLock::new(),
        }))
    }
    pub fn connections(&self) -> (usize, usize) {
        (self.limit - self.capacity.available_permits(), self.limit)
    }
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.load_full()
    }
    // Called only by the writer holding bound. Failed startup recovery keeps
    // the revision for repair, but must never install unvalidated plugin IDs.
    fn install_snapshot(&self, next: Snapshot) {
        let next = Arc::new(next);
        let active = next.ready.then_some(next.config.as_ref());
        self.plugins
            .activate(next.revision, active, || self.snapshot.swap(next.clone()));
    }
    pub fn config(&self) -> Arc<Config> {
        self.snapshot.load().config.clone()
    }
    async fn prepare(
        &self,
        config: Arc<Config>,
        active: &HashMap<String, Binding>,
    ) -> Result<Prepared> {
        self.plugins.validate(&config)?;
        crate::routing::check_admin_port(&config, self.admin_port)?;
        let (cfg, sites, certs) = (config.clone(), self.sites.clone(), self.certs.clone());
        let tls = tokio::task::spawn_blocking(move || validate(&cfg, &sites, &certs)).await??;
        let mut sockets = Vec::new();
        for listener in &config.listeners {
            if active
                .get(&listener.id)
                .is_some_and(|b| unchanged(listener, &b.listener))
            {
                continue;
            }
            let addr = SocketAddr::new(listener.bind.parse()?, listener.port);
            let ctx = || {
                format!(
                    "监听 {} 无法预绑定 {addr}，请检查端口占用。原位改协议或重命名需分步发布",
                    listener.id
                )
            };
            let socket = if listener.protocol == "udp" {
                Socket::Udp(UdpSocket::bind(addr).await.with_context(ctx)?)
            } else {
                Socket::Tcp(TcpListener::bind(addr).await.with_context(ctx)?)
            };
            sockets.push((listener.clone(), socket));
        }
        Ok(Prepared {
            config,
            tls,
            sockets,
        })
    }
    pub async fn restore(self: &Arc<Self>) -> Result<()> {
        let mut active = self.bound.lock().await;
        let (revision, config) = self.history.current()?;
        let config = Arc::new(config);
        let prepared = match self.prepare(config.clone(), &active).await {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(error=%err,"恢复失败，仅开放管理端口。请修复配置后重新发布");
                self.install_snapshot(Snapshot {
                    revision,
                    config,
                    tls: tls::build(&Config::default(), &self.certs)?,
                    ready: false,
                    index: Default::default(),
                });
                return Ok(());
            }
        };
        self.activate(revision, prepared, &mut active);
        Ok(())
    }
    pub async fn preview(&self, base: u64, cfg: Config) -> Result<Report> {
        let active = self.bound.lock().await;
        let old = self.snapshot();
        ensure!(base == old.revision, "版本已更新，请刷新后重试");
        let new = self.prepare(Arc::new(cfg), &active).await?;
        Ok(diff(&old.config, &new.config))
    }
    pub async fn publish(
        self: &Arc<Self>,
        base: u64,
        candidate: Candidate,
        actor: String,
        reason: String,
        operation: Option<OperationId>,
    ) -> Result<(u64, Arc<Config>)> {
        let reason = reason.trim();
        ensure!(
            !reason.is_empty() && reason.chars().count() <= 300,
            "请填写 1 至 300 字的变更原因"
        );
        let reason = reason.to_owned();
        let rt = self.clone();
        // Own the entire operation in one task, including the receipt. A client
        // disconnect after acceptance must not cancel the swap or leave it pending.
        tokio::spawn(async move {
            if let Some(ref op) = operation {
                let (db, owner, key) = (rt.history.clone(), actor.clone(), op.clone());
                tokio::task::spawn_blocking(move || db.begin_operation(&owner, &key)).await??;
            }
            let result = rt
                .apply_change(base, candidate, actor.clone(), reason, operation.clone())
                .await;
            if result.is_err()
                && let Some(op) = operation
            {
                let db = rt.history.clone();
                tokio::task::spawn_blocking(move || db.fail_operation(&actor, &op)).await??;
            }
            result
        })
        .await?
    }

    async fn apply_change(
        self: &Arc<Self>,
        base: u64,
        candidate: Candidate,
        actor: String,
        reason: String,
        operation: Option<OperationId>,
    ) -> Result<(u64, Arc<Config>)> {
        let mut active = self.bound.lock().await;
        ensure!(!self.cancel.is_cancelled(), "进程正在关闭");
        ensure!(
            self.snapshot.load().revision == base,
            "版本已更新，请刷新后重试"
        );
        let (cfg, reason) = match candidate {
            Candidate::New(cfg) => (Arc::from(cfg), reason),
            Candidate::Restore(target) => {
                let db = self.history.clone();
                let cfg = tokio::task::spawn_blocking(move || db.load(target)).await??;
                (Arc::new(cfg), format!("恢复版本 {target} · {reason}"))
            }
        };
        let prepared = self.prepare(cfg.clone(), &active).await?;
        let (store, c) = (self.history.clone(), cfg.clone());
        let revision = tokio::task::spawn_blocking(move || {
            store.commit_operation(base, &c, &actor, &reason, operation.as_ref())
        })
        .await??;
        self.activate(revision, prepared, &mut active);
        tracing::info!(revision, "configuration published");
        Ok((revision, cfg))
    }
    fn activate(
        self: &Arc<Self>,
        revision: u64,
        p: Prepared,
        active: &mut HashMap<String, Binding>,
    ) {
        let Prepared {
            config,
            tls,
            sockets,
        } = p;
        self.pool.reconcile(&config);
        self.ai.reconcile(&config);
        self.policies.reconcile(&config);
        self.install_snapshot(Snapshot {
            ready: true,
            index: crate::index::Index::published(&config, &self.pool),
            revision,
            config: config.clone(),
            tls,
        });
        active.retain(|id, b| {
            if let Some(next) = config
                .listeners
                .iter()
                .find(|l| l.id == *id && unchanged(l, &b.listener))
            {
                b.listener = next.clone();
                true
            } else {
                b.stop.cancel();
                false
            }
        });
        for (listener, socket) in sockets {
            let stop = self.cancel.child_token();
            active.insert(
                listener.id.clone(),
                Binding {
                    listener: listener.clone(),
                    stop: stop.clone(),
                },
            );
            match socket {
                Socket::Udp(s) => {
                    tokio::spawn(stream::udp(self.clone(), listener.id, s, stop));
                }
                Socket::Tcp(s) => {
                    tokio::spawn(self.clone().accept(listener, s, stop));
                }
            }
        }
    }
    async fn accept(self: Arc<Self>, l: Listener, s: TcpListener, stop: CancellationToken) {
        let local = Arc::new(Semaphore::new(1_000_000));
        loop {
            let res = tokio::select! {biased; _=stop.cancelled()=>return,r=s.accept()=>r};
            let (socket, peer) = match res {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error=%e,"accept failed");
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    continue;
                }
            };
            let Some(current) = self
                .config()
                .listeners
                .iter()
                .find(|it| it.id == l.id && unchanged(it, &l))
                .cloned()
            else {
                continue;
            };
            let in_use = 1_000_000 - local.available_permits();
            let global = self.capacity.clone().try_acquire_owned();
            if global.is_err() || (current.max_connections > 0 && in_use >= current.max_connections)
            {
                self.metrics
                    .record("<limit>", "CONNECT", 503, Duration::ZERO, "", 0, 0);
                continue;
            }
            let Ok(permit) = local.clone().try_acquire_owned() else {
                continue;
            };
            let rt = self.clone();
            let stop = stop.clone();
            let _ = socket.set_nodelay(true);
            // Deregister on the accepting reactor, then register on the worker.
            // The owned permits span both steps, including any queued task.
            let Ok(io) = socket.into_std() else {
                tracing::warn!("业务连接移交失败");
                continue;
            };
            self.workers.next().spawn(async move {
                let Ok(socket) = tokio::net::TcpStream::from_std(io) else {
                    tracing::warn!("业务连接注册失败");
                    return;
                };
                let Ok(global) = global else {
                    return;
                };
                if matches!(current.protocol.as_str(), "tcp" | "tls") {
                    let _permits = (global, permit);
                    stream::tcp(rt, current, socket, peer).await;
                } else {
                    web::connection(
                        rt,
                        current,
                        crate::lease::Socket::new(socket, global, permit),
                        peer,
                        stop,
                    )
                    .await;
                }
            });
        }
    }
    pub async fn drain(&self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(DRAIN_SECONDS),
            self.capacity.acquire_many(self.limit as u32),
        )
        .await;
    }

    pub(crate) fn tcp_deadline(&self) -> Option<tokio::time::Instant> {
        self.tcp_deadline.get().copied()
    }

    pub async fn shutdown(&self, tcp_drain_seconds: u64) {
        let _lock = self.bound.lock().await;
        // Publish one absolute deadline before waking any I/O worker. A
        // second stop must never extend the first grace period.
        self.tcp_deadline.get_or_init(|| {
            tokio::time::Instant::now() + Duration::from_secs(tcp_drain_seconds.min(DRAIN_SECONDS))
        });
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests;
