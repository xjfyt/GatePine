//! A fixed set of independent I/O loops for the whole process. Move each
//! accepted socket once. The socket, its timers and the upstream pool then
//! share a reactor for the full lifetime of the connection.
use anyhow::{Context, Result, ensure};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tokio::runtime::{Builder, Handle};
use tokio_util::sync::CancellationToken;

pub struct Workers {
    reactors: Vec<Handle>,
    cursor: AtomicUsize,
}

/// Only main owns the join handles. A worker may retain an Arc<Runtime>
/// until its last connection exits, but cannot keep its own stop guard alive.
pub struct Guard {
    stop: CancellationToken,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.cancel();
        for worker in self.threads.drain(..) {
            if worker.join().is_err() {
                tracing::error!("数据面工作线程异常退出");
            }
        }
    }
}

pub fn configured() -> Result<usize> {
    match std::env::var("TOKIO_WORKER_THREADS") {
        Ok(value) => value
            .parse::<usize>()
            .context("TOKIO_WORKER_THREADS 需要正整数"),
        Err(std::env::VarError::NotPresent) => {
            Ok(thread::available_parallelism().map_or(1, |n| n.get().min(8)))
        }
        Err(_) => anyhow::bail!("TOKIO_WORKER_THREADS 无效"),
    }
}

impl Workers {
    pub fn start(count: usize) -> Result<(Guard, Self)> {
        ensure!(
            (1..=128).contains(&count),
            "TOKIO_WORKER_THREADS 超出 1 到 128 的范围"
        );
        let mut guard = Guard {
            stop: CancellationToken::new(),
            threads: Vec::with_capacity(count),
        };
        let mut reactors = Vec::with_capacity(count);
        for index in 0..count {
            let stop = guard.stop.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            let worker = thread::Builder::new()
                .name(format!("gatepine-io-{index}"))
                .spawn(move || {
                    let result = Builder::new_current_thread()
                        .enable_all()
                        .max_blocking_threads(16)
                        .build();
                    let runtime = match result {
                        Ok(rt) => rt,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };
                    if tx.send(Ok(runtime.handle().clone())).is_ok() {
                        runtime.block_on(stop.cancelled());
                    }
                    runtime.shutdown_timeout(Duration::from_millis(250));
                })
                .context("无法创建数据面线程")?;
            guard.threads.push(worker);
            reactors.push(rx.recv().context("等待数据面线程启动失败")??);
        }
        Ok((
            guard,
            Self {
                reactors,
                cursor: AtomicUsize::new(0),
            },
        ))
    }

    pub fn next(&self) -> &Handle {
        let n = self.cursor.fetch_add(1, Ordering::Relaxed);
        &self.reactors[n % self.reactors.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_bounds_before_starting_threads() {
        assert!(Workers::start(0).is_err());
        assert!(Workers::start(129).is_err());
    }

    #[tokio::test]
    async fn connections_rotate_but_each_task_keeps_its_reactor() {
        let (guard, workers) = Workers::start(2).unwrap();
        let control = Handle::current().id();
        let mut ids = Vec::new();
        for _ in 0..4 {
            let id = workers
                .next()
                .spawn(async {
                    let id = Handle::current().id();
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    assert_eq!(id, Handle::current().id());
                    id
                })
                .await
                .unwrap();
            assert_ne!(id, control);
            ids.push(id);
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[..2], ids[2..]);
        let pending = workers.next().spawn(std::future::pending::<()>());
        drop(guard);
        assert!(pending.await.unwrap_err().is_cancelled());
    }
}
