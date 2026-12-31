//! Non-production HTTP plugin. Connect both methods in company.rs before use.
#![forbid(unsafe_code)]

mod company;
#[cfg(test)]
mod tests;

use company::Company;
use gatepine_plugin_sdk::{
    Authorize, Capabilities, Credential, Decision, Finish, Plugin, ReportMode, serve,
};
use std::{env, io, time::Duration};
use tokio::signal::unix::{SignalKind, signal};

// Shorter than the gateway's default 500 ms RPC timeout.
const CALL_BUDGET: Duration = Duration::from_millis(200);

trait Accounts: Send + Sync + 'static {
    fn authenticate_and_reserve(
        &self,
        request: &Authorize,
    ) -> impl Future<Output = io::Result<Decision>> + Send;

    fn settle(&self, report: Finish) -> impl Future<Output = io::Result<()>> + Send;
}

struct Access<A>(A);

async fn bounded<T>(call: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(CALL_BUDGET, call)
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
}

impl<A: Accounts> Plugin for Access<A> {
    const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
        credential: Credential::Bearer,
        requires_consumer: false,
        report: ReportMode::Required,
    });

    async fn authorize(&self, request: &Authorize) -> io::Result<Decision> {
        if !request.report {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if request.bearer.as_deref().is_none_or(str::is_empty) {
            return Ok(Decision::Unauthorized);
        }
        bounded(self.0.authenticate_and_reserve(request)).await
    }

    async fn finish(&self, report: Finish) -> io::Result<()> {
        bounded(self.0.settle(report)).await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (Some(socket), None) = (args.next(), args.next()) else {
        return Err(io::Error::other("expected one absolute socket path"));
    };
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let plugin = Access(Company);
    serve(socket, plugin, async move {
        tokio::select! {
            _ = terminate.recv() => (),
            _ = interrupt.recv() => (),
        }
    })
    .await
}
