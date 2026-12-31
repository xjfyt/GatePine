//! Local GatePine plugins. Implement business logic behind a bounded Unix socket.
//! Authentication inputs can contain credentials. Never log the request or
//! include any of its fields in a panic or an error.
#![forbid(unsafe_code)]

use gatepine_plugin_wire::{Action, Reply, Request, VERSION, read_frame, write_frame};
pub use gatepine_plugin_wire::{Authorize, Finish, Usage};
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
    fn authorize(&self, request: &Authorize) -> impl Future<Output = io::Result<Decision>> + Send;

    fn finish(&self, _report: Finish) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::ErrorKind::Unsupported.into()))
    }
}

async fn exchange(mut stream: UnixStream, plugin: &impl Plugin) -> io::Result<()> {
    let request: Request = read_frame(&mut stream).await?;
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
