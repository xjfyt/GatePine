//! Read only the first ClientHello. TLS stays end-to-end with the upstream.
use rustls::server::Acceptor;
use std::io;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    net::TcpStream,
};

const MAX_PREFIX: usize = 64 * 1024;

/// The caller supplies the handshake deadline and must replay the returned prefix
/// in full, including bytes read beyond the end of the first ClientHello.
pub(super) async fn read(socket: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    read_limited(socket, MAX_PREFIX).await
}

async fn read_limited(
    socket: impl AsyncRead + Unpin,
    limit: usize,
) -> io::Result<(String, Vec<u8>)> {
    let mut input = socket.take(limit as u64);
    let mut wire = Vec::with_capacity(2048);
    let mut parser = Acceptor::default();
    while wire.len() < limit {
        let start = wire.len();
        wire.reserve(1);
        if input.read_buf(&mut wire).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }

        // read_tls may consume only part of a socket read. Feed the remainder
        // before awaiting more bytes, otherwise the client can stall at hello.
        let mut pending = &wire[start..];
        while !pending.is_empty() {
            if parser.read_tls(&mut pending)? == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let Some(accepted) = parser.accept().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid TLS ClientHello")
            })? {
                let hello = accepted.client_hello();
                let host = hello.server_name().unwrap_or_default().to_ascii_lowercase();
                return Ok((host, wire));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "TLS ClientHello exceeds passthrough limit",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConfig, ClientConnection, RootCertStore};
    use tokio::io::AsyncWriteExt;

    fn client_hello(sni: bool) -> Vec<u8> {
        let mut cfg = ClientConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        cfg.enable_sni = sni;
        let mut client =
            ClientConnection::new(cfg.into(), "portal.example.org".try_into().unwrap()).unwrap();
        let mut bytes = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut bytes).unwrap();
        }
        bytes
    }

    #[tokio::test]
    async fn fragmented_hello_retains_original_wire_bytes() {
        let hello = client_hello(true);
        let (mut tx, rx) = tokio::io::duplex(7);
        let (sent, parsed) = tokio::join!(tx.write_all(&hello), read_limited(rx, MAX_PREFIX));
        sent.unwrap();
        let (host, wire) = parsed.unwrap();
        assert_eq!(host, "portal.example.org");
        assert_eq!(wire, hello);
    }

    #[tokio::test]
    async fn no_sni_keeps_all_read_ahead_bytes() {
        let mut input = client_hello(false);
        input.extend_from_slice(&[20, 3, 3, 0, 1, 1]);
        let mut reader = input.as_slice();
        let (host, mut replay) = read_limited(&mut reader, MAX_PREFIX).await.unwrap();
        assert!(host.is_empty());
        replay.extend_from_slice(reader);
        assert_eq!(replay, input);
    }

    #[tokio::test]
    async fn truncated_and_over_limit_hellos_are_rejected() {
        let input = client_hello(true);
        let truncated = read_limited(&input[..8], MAX_PREFIX).await.unwrap_err();
        assert_eq!(truncated.kind(), io::ErrorKind::UnexpectedEof);
        let mut reader = input.as_slice();
        let limited = read_limited(&mut reader, 8).await.unwrap_err();
        assert_eq!(limited.kind(), io::ErrorKind::InvalidData);
        assert_eq!(reader, &input[8..]);
    }
}
