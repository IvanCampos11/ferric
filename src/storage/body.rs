//! A response body of known length, so downloads get a real
//! `Content-Length` (clients use it for progress bars and resume).

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};

/// Reads exactly `length` bytes from any reader.
///
/// Rocket's sized bodies must be seekable; this only supports the "where am
/// I / how long am I" seeks used to measure a body, and errors on anything
/// that would actually move, rather than pretending to.
pub struct SizedReader {
    inner: Pin<Box<dyn AsyncRead + Send>>,
    length: u64,
    position: u64,
    seek_target: u64,
}

impl SizedReader {
    /// `inner` must yield exactly `length` bytes.
    pub fn new(inner: impl AsyncRead + Send + 'static, length: u64) -> Self {
        Self {
            inner: Box::pin(inner),
            length,
            position: 0,
            seek_target: 0,
        }
    }

    pub fn len(&self) -> u64 {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
}

impl AsyncRead for SizedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = self.inner.as_mut().poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = result {
            self.position += (buf.filled().len() - before) as u64;
        }
        result
    }
}

impl AsyncSeek for SizedReader {
    fn start_seek(mut self: Pin<&mut Self>, target: std::io::SeekFrom) -> std::io::Result<()> {
        let resolved = match target {
            std::io::SeekFrom::Start(offset) => Some(offset),
            std::io::SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            std::io::SeekFrom::End(delta) => self.length.checked_add_signed(delta),
        };
        match resolved {
            Some(offset) if offset == self.position || offset == self.length => {
                self.seek_target = offset;
                Ok(())
            }
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "streamed bodies can't seek",
            )),
        }
    }

    fn poll_complete(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<u64>> {
        // Measuring seeks (to the end and back) don't move the real cursor.
        Poll::Ready(Ok(self.seek_target))
    }
}
