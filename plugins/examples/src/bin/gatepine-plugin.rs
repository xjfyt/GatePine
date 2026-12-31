//! Operator-only inspection of an explicitly selected, trusted local plugin.
#![forbid(unsafe_code)]

use gatepine_plugin_sdk::describe;
use std::{env, io::ErrorKind, process::ExitCode};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (Some(command), Some(path), None) if command == "info" => path,
        _ => {
            eprintln!("usage: gatepine-plugin info <absolute-socket-path>");
            return ExitCode::from(2);
        }
    };
    match describe(path).await.and_then(|reply| reply.to_json()) {
        Ok(info) => {
            println!("{info}");
            ExitCode::SUCCESS
        }
        Err(error) => match error.kind() {
            ErrorKind::TimedOut => {
                eprintln!("plugin check timed out");
                ExitCode::from(4)
            }
            ErrorKind::InvalidData
            | ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::BrokenPipe => {
                eprintln!("no compatible plugin description; check plugin and SDK versions");
                ExitCode::from(5)
            }
            _ => {
                eprintln!("plugin socket unavailable; check path, permissions and process");
                ExitCode::from(3)
            }
        },
    }
}
