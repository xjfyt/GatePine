//! Local GatePine plugins. Implement business logic behind a bounded Unix socket.
//! Authentication inputs can contain credentials. Never log the request or
//! include any of its fields in a panic or an error.
#![forbid(unsafe_code)]

use gatepine_plugin_wire::{
    Action, Incoming, MAX_FRAME, Reply, Request, VERSION, read_frame, write_frame,
};
pub use gatepine_plugin_wire::{
    Authorize, Capabilities, Credential, Description, Finish, ReportMode, Usage,
};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    task::JoinSet,
    time::timeout,
};

const CONCURRENCY: usize = 64;
const DEADLINE: Duration = Duration::from_secs(5);
const CHECK_DEADLINE: Duration = Duration::from_millis(500);

/// A successful decision. Return an I/O error instead if a dependency failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Unauthorized,
    Forbidden,
    Limited,
}

/// Every call can overlap with other calls. Reports can arrive out of order,
/// more than once or after a process restart. Persist by request ID before
/// returning success. If this plugin does not implement completion reporting,
/// reject authorizations with `request.report` set.
pub trait Plugin: Send + Sync + 'static {
    /// Opt in to local, read-only checks. No callback runs for these requests.
    /// Keep this declaration consistent with your authorize and finish methods.
    const CAPABILITIES: Option<Capabilities> = None;

    fn authorize(&self, request: &Authorize) -> impl Future<Output = io::Result<Decision>> + Send;

    fn finish(&self, _report: Finish) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::ErrorKind::Unsupported.into()))
    }
}

async fn exchange<P: Plugin>(mut stream: UnixStream, plugin: &P) -> io::Result<()> {
    let request = match read_frame(&mut stream).await? {
        Incoming::Describe { version } => {
            if version != VERSION {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let reply = Description {
                version: VERSION,
                max_frame_bytes: MAX_FRAME,
                max_concurrent: CONCURRENCY,
                deadline_ms: DEADLINE.as_millis() as u64,
                authorize: true,
                capabilities: P::CAPABILITIES.ok_or(io::ErrorKind::Unsupported)?,
            };
            return write_frame(&mut stream, &reply).await;
        }
        Incoming::Authorize(auth) => Request::Authorize(auth),
        Incoming::Finish(report) => Request::Finish(report),
    };
    if request.version() != VERSION || request.request_id().is_nil() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let request_id = request.request_id();
    let action = match request {
        Request::Authorize(ref auth) => match plugin.authorize(auth).await? {
            Decision::Allow => Action::Allow,
            Decision::Unauthorized => Action::Unauthorized,
            Decision::Forbidden => Action::Forbidden,
            Decision::Limited => Action::Limited,
        },
        Request::Finish(report) => {
            plugin.finish(report).await?;
            Action::Ack
        }
    };
    let reply = Reply {
        version: VERSION,
        request_id,
        action,
    };
    write_frame(&mut stream, &reply).await
}

/// Check a trusted local plugin explicitly, without sending any business data.
/// After the local path checks, connecting, writing and reading share 500 ms.
/// Older plugins may close the stream without a response. Never fall back to
/// calling authorize or finish, which could reserve or consume a user's quota.
pub async fn describe(path: impl AsRef<Path>) -> io::Result<Description> {
    let path = path.as_ref();
    let uid = private_dir(path)?.uid();
    let file = fs::symlink_metadata(path)?;
    if !file.file_type().is_socket() || file.uid() != uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    timeout(CHECK_DEADLINE, async {
        let mut stream = UnixStream::connect(path).await?;
        if stream.peer_cred()?.uid() != uid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        write_frame(&mut stream, &Incoming::Describe { version: VERSION }).await?;
        let reply = Description::read(&mut stream).await?;
        if reply.version != VERSION
            || reply.max_frame_bytes != MAX_FRAME
            || reply.max_concurrent == 0
            || reply.deadline_ms == 0
            || !reply.authorize
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(reply)
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

// Remove only the socket we created. Never unlink anything to make bind succeed.
struct SocketFile(PathBuf, u64, u64);
impl Drop for SocketFile {
    fn drop(&mut self) {
        if let Ok(file) = fs::symlink_metadata(&self.0)
            && file.file_type().is_socket()
            && file.dev() == self.1
            && file.ino() == self.2
        {
            let _ = fs::remove_file(&self.0);
        }
    }
}

fn private_dir(path: &Path) -> io::Result<fs::Metadata> {
    let parent = path.parent().filter(|p| p.is_absolute()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "absolute socket path required")
    })?;
    let dir = fs::symlink_metadata(parent)?;
    if !dir.is_dir() || dir.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "use a private socket directory (0700)",
        ));
    }
    Ok(dir)
}

/// Bind a new absolute socket path under a private directory (mode 0700).
/// All gateway clients must run under the directory owner's UID. Stop accepting
/// new requests when `shutdown` resolves and drain active RPCs. Handlers must
/// cooperate with cancellation and use shorter timeouts for external calls.
pub async fn serve(
    path: impl AsRef<Path>,
    plugin: impl Plugin,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let path = path.as_ref();
    let dir = private_dir(path)?;
    let listener = UnixListener::bind(path)?;
    let file = fs::symlink_metadata(path)?;
    let _guard = SocketFile(path.into(), file.dev(), file.ino());
    let plugin = Arc::new(plugin);
    let mut calls = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            Some(_) = calls.join_next(), if !calls.is_empty() => {},
            client = listener.accept(), if calls.len() < CONCURRENCY => {
                let stream = match client {
                    Ok((stream, _)) => stream,
                    Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted) => continue,
                    Err(e) => return Err(e),
                };
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == dir.uid()) {
                    let owner = plugin.clone();
                    calls.spawn(async move {
                        // Fail closed and never print a plugin error or token.
                        let _ = timeout(DEADLINE, exchange(stream, owner.as_ref())).await;
                    });
                }
            }
        }
    }
    drop(listener);
    while calls.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests;
