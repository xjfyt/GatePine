//! Signal handling shared by the two example binaries.
use std::{io, path::Path};
use tokio::signal::unix::{SignalKind, signal};

pub async fn run(socket: &Path, plugin: impl gatepine_plugin_sdk::Plugin) -> io::Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    gatepine_plugin_sdk::serve(socket, plugin, async move {
        tokio::select! {
            _ = term.recv() => (),
            _ = interrupt.recv() => (),
        }
    })
    .await
}
