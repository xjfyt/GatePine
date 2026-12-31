//! One optional process-wide host. Bindings select a socket by ID, never an
//! executable, a URL, or a client-supplied path. Only HTTP metadata crosses it.
use crate::model::{Config, PluginBinding};
use anyhow::{Context as _, ensure};
use gatepine_plugin_wire::{self as wire, Action, Authorize, Request};
use http::{HeaderMap, Method, StatusCode, header::AUTHORIZATION};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Semaphore, time::timeout};

mod observations;
mod reports;
pub(crate) use observations::Snapshot;
pub(crate) use reports::Receipt;
#[cfg(all(test, unix))]
mod tests;

const AUTHORIZATIONS: usize = 64;
const REPORTS: usize = 256;
const DEFAULT_TIMEOUT_MS: u32 = 500;

pub(crate) struct Context<'a> {
    pub request_id: uuid::Uuid,
    pub revision: u64,
    pub policy: &'a str,
    pub route: &'a str,
    pub method: &'a Method,
    pub consumer_policy: Option<&'a str>,
    pub consumer: Option<&'a str>,
}

#[derive(Default)]
struct Counters {
    allowed: AtomicU64,
    denied: AtomicU64,
    unavailable: AtomicU64,
    busy: AtomicU64,
    acknowledged: AtomicU64,
    failed: AtomicU64,
    retries: AtomicU64,
}

pub(crate) struct Host(Option<Box<Enabled>>);

struct Enabled {
    root: PathBuf,
    uid: u32,
    auth: Semaphore,
    reports: reports::Queue,
    closing: AtomicBool,
    stats: Arc<Counters>,
    observations: observations::Observations,
}

struct Target {
    path: PathBuf,
    uid: u32,
    deadline: Duration,
}

#[derive(Debug, Clone, Copy)]
enum Failure {
    Denied(StatusCode),
    Rejected(StatusCode),
    Busy,
    Offline,
    Unavailable,
}

pub(crate) fn validate(binding: &PluginBinding) -> anyhow::Result<()> {
    ensure!(
        (1..=32).contains(&binding.id.len())
            && binding
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "插件标识须为 1 至 32 个英文字母、数字、短横线或下划线"
    );
    ensure!(
        binding.timeout_ms <= 5_000,
        "插件超时时间须为 0 至 5000 毫秒"
    );
    ensure!(
        matches!(binding.credential.as_str(), "" | "none" | "bearer"),
        "插件凭据只支持 none 或 bearer"
    );
    Ok(())
}

fn socket(root: &Path, binding: &PluginBinding) -> PathBuf {
    root.join(format!("{}.sock", binding.id))
}

fn bearer(headers: &mut HeaderMap) -> Result<String, Failure> {
    let mut fields = headers.get_all(AUTHORIZATION).iter();
    let token = fields
        .next()
        .filter(|_| fields.next().is_none())
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && (1..=2048).contains(&token.len())
                && token.bytes().all(|b| b.is_ascii_graphic())
        })
        .ok_or(Failure::Rejected(StatusCode::UNAUTHORIZED))?
        .1
        .to_owned();
    headers.remove(AUTHORIZATION);
    Ok(token)
}

impl Host {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        match std::env::var_os("GATEPINE_PLUGIN_DIR").filter(|s| !s.is_empty()) {
            None => Ok(Self(None)),
            #[cfg(unix)]
            Some(path) => Self::open(PathBuf::from(path)),
            #[cfg(not(unix))]
            Some(_) => anyhow::bail!("本机插件需要 Unix 域套接字"),
        }
    }

    #[cfg(unix)]
    fn open(root: PathBuf) -> anyhow::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        ensure!(root.is_absolute(), "GATEPINE_PLUGIN_DIR 必须为绝对路径");
        // Strip a trailing slash or dot before inspecting the last component.
        let root: PathBuf = root.components().collect();
        let info = root.symlink_metadata().context("无法读取插件目录")?;
        ensure!(
            info.is_dir() && info.mode() & 0o777 == 0o700,
            "插件目录须为权限 0700 的真实目录"
        );
        Ok(Self(Some(Box::new(Enabled {
            root,
            uid: info.uid(),
            auth: Semaphore::new(AUTHORIZATIONS),
            reports: reports::Queue::start()?,
            closing: AtomicBool::new(false),
            stats: Arc::default(),
            observations: Default::default(),
        }))))
    }

    /// Preview and restore do not invoke a plugin or require it to be running.
    pub(crate) fn validate(&self, config: &Config) -> anyhow::Result<()> {
        for binding in config.policies.iter().filter_map(|p| p.plugin.as_ref()) {
            validate(binding)?;
            let host = self
                .0
                .as_ref()
                .context("需先启用 GATEPINE_PLUGIN_DIR 才能绑定插件")?;
            #[cfg(unix)]
            std::os::unix::net::SocketAddr::from_pathname(socket(&host.root, binding))
                .context("插件套接字路径过长或无效")?;
        }
        Ok(())
    }

    pub(crate) async fn authorize(
        &self,
        binding: &PluginBinding,
        context: Context<'_>,
        headers: &mut HeaderMap,
    ) -> Result<Option<Box<Receipt>>, StatusCode> {
        let host = self.0.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let outcome = host.check(binding, context, headers).await;
        let stats = &host.stats;
        let (counter, result) = match outcome {
            Ok(receipt) => (&stats.allowed, Ok(receipt)),
            Err(Failure::Denied(status) | Failure::Rejected(status)) => {
                (&stats.denied, Err(status))
            }
            Err(Failure::Busy) => (&stats.busy, Err(StatusCode::SERVICE_UNAVAILABLE)),
            Err(Failure::Offline | Failure::Unavailable) => {
                (&stats.unavailable, Err(StatusCode::SERVICE_UNAVAILABLE))
            }
        };
        counter.fetch_add(1, Ordering::Relaxed);
        result
    }

    pub(crate) fn metrics(&self) -> Option<serde_json::Value> {
        let host = self.0.as_ref()?;
        let c = &host.stats;
        Some(serde_json::json!({
            "concurrencyLimit": AUTHORIZATIONS,
            "inFlight": AUTHORIZATIONS - host.auth.available_permits(),
            "allowed": c.allowed.load(Ordering::Relaxed),
            "denied": c.denied.load(Ordering::Relaxed),
            "unavailable": c.unavailable.load(Ordering::Relaxed),
            "busy": c.busy.load(Ordering::Relaxed),
            "reportCapacity": REPORTS,
            "reportPending": host.reports.pending(),
            "reportAcknowledged": c.acknowledged.load(Ordering::Relaxed),
            "reportFailed": c.failed.load(Ordering::Relaxed),
            "reportRetries": c.retries.load(Ordering::Relaxed),
        }))
    }

    pub(crate) async fn drain(&self) {
        let Some(host) = self.0.as_ref() else { return };
        host.closing.store(true, Ordering::Release);
        // Wait for the authorizations that can still reserve a report, then
        // for all reserved, queued and delivering reports across all revisions.
        let wait = async {
            let _auth = host.auth.acquire_many(AUTHORIZATIONS as u32).await;
            host.reports.drain().await;
        };
        if timeout(Duration::from_secs(2), wait).await.is_err() {
            tracing::warn!(pending = host.reports.pending(), "等待插件排空超时");
        }
        host.reports.stop();
    }
}

impl Enabled {
    async fn check(
        &self,
        binding: &PluginBinding,
        context: Context<'_>,
        headers: &mut HeaderMap,
    ) -> Result<Option<Box<Receipt>>, Failure> {
        validate(binding).map_err(|_| Failure::Unavailable)?;
        let Ok(permit) = self.auth.try_acquire() else {
            self.observations.busy(&binding.id);
            return Err(Failure::Busy);
        };
        let auth = self.observations.begin(&binding.id, permit);
        let outcome = self.exchange(binding, context, headers, &auth).await;
        auth.complete(outcome.as_ref().err());
        outcome
    }

    async fn exchange(
        &self,
        binding: &PluginBinding,
        context: Context<'_>,
        headers: &mut HeaderMap,
        auth: &observations::Authorization<'_>,
    ) -> Result<Option<Box<Receipt>>, Failure> {
        if self.closing.load(Ordering::Acquire)
            || context.consumer.is_some() != context.consumer_policy.is_some()
        {
            return Err(Failure::Unavailable);
        }
        if context.method.as_str().len() > 32 {
            return Err(Failure::Rejected(StatusCode::BAD_REQUEST));
        }
        let bearer = (binding.credential == "bearer")
            .then(|| bearer(headers))
            .transpose()?;
        let reserved = binding
            .report
            .then(|| self.reports.reserve().map(|slot| auth.reserve(slot)))
            .transpose()?;
        let target = Target {
            path: socket(&self.root, binding),
            uid: self.uid,
            deadline: Duration::from_millis(u64::from(match binding.timeout_ms {
                0 => DEFAULT_TIMEOUT_MS,
                value => value,
            })),
        };
        let request = Request::Authorize(Authorize {
            version: wire::VERSION,
            request_id: context.request_id,
            revision: context.revision,
            policy: context.policy.into(),
            route: context.route.into(),
            method: context.method.as_str().into(),
            consumer_policy: context.consumer_policy.map(str::to_owned),
            consumer: context.consumer.map(str::to_owned),
            bearer,
            report: binding.report,
        });
        match target.call(&request).await? {
            Action::Allow => {}
            Action::Unauthorized => return Err(Failure::Denied(StatusCode::UNAUTHORIZED)),
            Action::Forbidden => return Err(Failure::Denied(StatusCode::FORBIDDEN)),
            Action::Limited => return Err(Failure::Denied(StatusCode::TOO_MANY_REQUESTS)),
            Action::Ack => return Err(Failure::Unavailable),
        }
        let Some(permit) = reserved else {
            return Ok(None);
        };
        let Request::Authorize(grant) = request else {
            unreachable!()
        };
        Ok(Some(self.reports.receipt(
            permit,
            target,
            grant,
            self.stats.clone(),
        )))
    }
}

impl Target {
    #[cfg(unix)]
    async fn call(&self, request: &Request) -> Result<Action, Failure> {
        use std::io::ErrorKind;
        timeout(self.deadline, async {
            let mut socket =
                tokio::net::UnixStream::connect(&self.path)
                    .await
                    .map_err(|error| match error.kind() {
                        ErrorKind::NotFound | ErrorKind::ConnectionRefused => Failure::Offline,
                        _ => Failure::Unavailable,
                    })?;
            if socket.peer_cred().map_err(|_| Failure::Unavailable)?.uid() != self.uid {
                return Err(Failure::Unavailable);
            }
            wire::write_frame(&mut socket, request)
                .await
                .map_err(|_| Failure::Unavailable)?;
            let reply: wire::Reply = wire::read_frame(&mut socket)
                .await
                .map_err(|_| Failure::Unavailable)?;
            (reply.version == wire::VERSION && reply.request_id == request.request_id())
                .then_some(reply.action)
                .ok_or(Failure::Unavailable)
        })
        .await
        .unwrap_or(Err(Failure::Unavailable))
    }

    #[cfg(not(unix))]
    async fn call(&self, _: &Request) -> Result<Action, Failure> {
        Err(Failure::Unavailable)
    }
}
