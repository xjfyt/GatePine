//! Count only bytes the destination has accepted. A cancelled `copy` or
//! `write_all` can already have forwarded a prefix without returning a count.
use std::{
    io::{self, IoSlice},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::AsyncWrite;

pub(crate) struct MeasuredWriter<W, F> {
    inner: W,
    record: F,
}

impl<W, F: FnMut(u64)> MeasuredWriter<W, F> {
    pub(crate) fn new(inner: W, record: F) -> Self {
        Self { inner, record }
    }

    fn accepted(&mut self, written: usize) -> usize {
        if written != 0 {
            (self.record)(written as u64);
        }
        written
    }
}

impl<W: AsyncWrite + Unpin, F: FnMut(u64) + Unpin> AsyncWrite for MeasuredWriter<W, F> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner)
            .poll_write(cx, buf)
            .map_ok(|n| this.accepted(n))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner)
            .poll_write_vectored(cx, bufs)
            .map_ok(|n| this.accepted(n))
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    #[tokio::test]
    async fn cancelled_write_counts_only_the_prefix_already_sent() {
        let (socket, mut peer) = duplex(4);
        let mut counts = Vec::new();
        {
            let mut output = MeasuredWriter::new(socket, |n| counts.push(n));
            let mut send = std::pin::pin!(output.write_all(b"abcdef"));
            assert!(futures_util::poll!(&mut send).is_pending());
        }
        let mut received = Vec::new();
        peer.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"abcd");
        assert_eq!(counts, [4]);
    }

    #[tokio::test]
    async fn partial_vectored_write_counts_once_and_errors_do_not_count() {
        let (socket, mut peer) = duplex(4);
        let mut counts = Vec::new();
        let mut output = MeasuredWriter::new(socket, |n| counts.push(n));
        assert!(output.is_write_vectored());
        assert_eq!(output.write(&[]).await.unwrap(), 0);
        let bufs = [IoSlice::new(b"ab"), IoSlice::new(b"cdef")];
        assert_eq!(output.write_vectored(&bufs).await.unwrap(), 4);
        output.flush().await.unwrap();
        output.shutdown().await.unwrap();
        let mut received = Vec::new();
        peer.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, b"abcd");
        assert!(output.write(b"ef").await.is_err());
        assert!(output.write_vectored(&bufs).await.is_err());
        assert_eq!(counts, [4]);
    }
}
