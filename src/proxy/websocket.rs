//! The HTTP access guard owns the 101. Start a session only once both
//! transports have upgraded, and keep no HTTP messages or snapshots alive.
use crate::metrics::{MeasuredWriter, WsContext};
use tokio::io::{self, AsyncRead, AsyncWrite};

pub(super) async fn relay(
    downstream: impl AsyncRead + AsyncWrite + Unpin,
    upstream: impl AsyncRead + AsyncWrite + Unpin,
    context: Option<WsContext>,
) -> io::Result<()> {
    let session = context.map(WsContext::start);
    let (mut client_read, client_write) = io::split(downstream);
    let (mut origin_read, origin_write) = io::split(upstream);
    // Either copy can be dropped with bytes already written. Count progress
    // at the destination, including frame headers and masks, without parsing.
    let mut to_origin = MeasuredWriter::new(origin_write, |n| {
        if let Some(session) = &session {
            session.bytes_in(n);
        }
    });
    let mut to_client = MeasuredWriter::new(client_write, |n| {
        if let Some(session) = &session {
            session.bytes_out(n);
        }
    });
    // Unlike raw TCP forwarding, either EOF ends the upgraded tunnel. Do
    // not hold a service slot waiting for a silent peer to close its half.
    tokio::select! {
        done = io::copy(&mut client_read, &mut to_origin) => done?,
        done = io::copy(&mut origin_read, &mut to_client) => done?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Metrics;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn cancellation_preserves_both_writes_but_not_buffered_input() {
        let metrics = Arc::new(Metrics::new());
        let context = WsContext::new(metrics.clone(), "chat", "chat-service");
        let (mut browser, downstream) = io::duplex(8);
        let (upstream, mut origin) = io::duplex(4);
        browser.write_all(b"abcdefgh").await.unwrap();
        origin.write_all(b"1234").await.unwrap();
        {
            let mut bridge = std::pin::pin!(relay(downstream, upstream, Some(context)));
            assert!(futures_util::poll!(&mut bridge).is_pending());
            let live = metrics.snapshot();
            assert_eq!(live["bytesIn"], 4);
            assert_eq!(live["bytesOut"], 4);
        }
        let mut received = Vec::new();
        origin.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"abcd");
        received.clear();
        browser.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"1234");
        let ended = metrics.snapshot();
        assert_eq!(ended["bytesIn"], 4);
        assert_eq!(ended["bytesOut"], 4);
        assert_eq!(ended["requests"], 0);
        assert!(ended["logs"].as_array().unwrap().is_empty());
        let ws = ended["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["protocol"] == "WebSocket")
            .unwrap();
        assert_eq!(ws["active"], 0);
        assert_eq!(ws["completed"], 1);
    }
}
