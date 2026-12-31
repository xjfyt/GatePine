//! Admission reserves capacity through the last delivery attempt. An SSE
//! connection holds metadata and a permit, not an RPC socket or a sender task.
use super::{Counters, Failure, REPORTS, Target, observations::Reservation};
use futures_util::{StreamExt, stream};
use gatepine_plugin_wire::{Action, Authorize, Finish, Request, Usage};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinHandle,
};

const PARALLEL: usize = 4;

pub(super) struct Queue {
    slots: Arc<Semaphore>,
    sender: mpsc::Sender<Report>,
    worker: JoinHandle<()>,
}

pub(crate) struct Receipt {
    sender: mpsc::Sender<Report>,
    report: Option<Report>,
}

struct Report {
    slot: Reservation,
    target: Target,
    event: Request,
    stats: Arc<Counters>,
    acknowledged: bool,
}

impl Queue {
    pub(super) fn start() -> anyhow::Result<Self> {
        let (sender, rx) = mpsc::channel(REPORTS);
        let run = stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        })
        .for_each_concurrent(PARALLEL, Report::send);
        let worker = tokio::runtime::Handle::try_current()?.spawn(run);
        Ok(Self {
            slots: Arc::new(Semaphore::new(REPORTS)),
            sender,
            worker,
        })
    }

    pub(super) fn pending(&self) -> usize {
        REPORTS - self.slots.available_permits()
    }

    pub(super) fn reserve(&self) -> Result<OwnedSemaphorePermit, Failure> {
        if self.sender.is_closed() {
            return Err(Failure::Unavailable);
        }
        self.slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Busy)
    }

    pub(super) fn receipt(
        &self,
        slot: Reservation,
        target: Target,
        grant: Authorize,
        stats: Arc<Counters>,
    ) -> Box<Receipt> {
        // Build a fresh, credential-free payload. Cancellation is the default
        // if an accepted request disappears before terminal counters arrive.
        let event = Request::Finish(Finish {
            version: grant.version,
            request_id: grant.request_id,
            revision: grant.revision,
            policy: grant.policy,
            route: grant.route,
            consumer_policy: grant.consumer_policy,
            consumer: grant.consumer,
            status: 499,
            bytes_in: 0,
            bytes_out: 0,
            usage: None,
        });
        Box::new(Receipt {
            sender: self.sender.clone(),
            report: Some(Report {
                slot,
                target,
                event,
                stats,
                acknowledged: false,
            }),
        })
    }

    pub(super) async fn drain(&self) {
        let _all = self.slots.acquire_many(REPORTS as u32).await;
    }

    pub(super) fn stop(&self) {
        self.worker.abort();
    }
}

impl Receipt {
    pub(crate) fn finish(
        mut self,
        status: u16,
        bytes_in: u64,
        bytes_out: u64,
        usage: Option<(u64, u64)>,
    ) {
        if let Some(Report {
            event: Request::Finish(event),
            ..
        }) = &mut self.report
        {
            event.status = status;
            event.bytes_in = bytes_in;
            event.bytes_out = bytes_out;
            event.usage = usage.map(|(input_tokens, output_tokens)| Usage {
                input_tokens,
                output_tokens,
            });
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            // Every queued report owns one of REPORTS slots, so this cannot
            // run out of capacity. A closed worker counts as failed on drop.
            let _ = self.sender.try_send(report);
        }
    }
}

impl Report {
    async fn send(mut self) {
        for delay in [0, 25, 100] {
            if delay != 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                self.stats.retries.fetch_add(1, Ordering::Relaxed);
                self.slot.retry();
            }
            if matches!(self.target.call(&self.event).await, Ok(Action::Ack)) {
                self.acknowledged = true;
                break;
            }
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        self.slot.complete(self.acknowledged);
        let counter = if self.acknowledged {
            &self.stats.acknowledged
        } else {
            &self.stats.failed
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}
