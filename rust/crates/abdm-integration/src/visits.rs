//! Taking in the requests: on both addresses that stand for this PC, a few at once, and none for
//! longer than it needs.

use axum::serve::Listener;
use std::future::pending;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Sleep;

/// More than the extension ever needs. Each request may hold a megabyte of memory.
const AT_ONCE: usize = 16;
/// For a complete request and its answer, which do not leave this PC.
const TIME: Duration = Duration::from_secs(10);
/// How long to wait after a connection could not be taken.
const PAUSE: Duration = Duration::from_millis(100);

/// Where the requests come in.
///
/// The extension asks for "localhost". Browsers try `[::1]` for that first, and then 127.0.0.1. If
/// the app only had one of them, any program could take the other one, and would get the links of
/// the extension with their cookies.
#[derive(Debug)]
pub(crate) struct Entrance {
    ipv4: TcpListener,
    ipv6: Option<TcpListener>,
    places: Arc<Semaphore>,
}

impl Entrance {
    /// Take `port` (0 = any free one) on both addresses. Also returns whether another program has
    /// it on `[::1]` already.
    pub(crate) async fn open(port: u16) -> io::Result<(Self, bool)> {
        let ipv4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, ipv4.local_addr()?.port())).await;
        // On a PC without IPv6, nobody else can listen there either.
        let is_taken = ipv6.as_ref().is_err_and(|e| matches!(e.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied));
        Ok((Self { ipv4, ipv6: ipv6.ok(), places: Arc::new(Semaphore::new(AT_ONCE)) }, is_taken))
    }

    async fn next(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let on_ipv6 = async {
            match &self.ipv6 {
                Some(listener) => listener.accept().await,
                None => pending().await,
            }
        };
        tokio::select! {
            visitor = self.ipv4.accept() => visitor,
            visitor = on_ipv6 => visitor,
        }
    }
}

impl Listener for Entrance {
    type Io = Visit;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Visit, SocketAddr) {
        // It could only fail after somebody has closed the semaphore, and nobody does.
        let place = Arc::clone(&self.places).acquire_owned().await.ok();
        loop {
            match self.next().await {
                Ok((stream, from)) => return (Visit::new(stream, place, TIME), from),
                Err(e) => {
                    tracing::debug!("a connection was not taken: {e}");
                    tokio::time::sleep(PAUSE).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.ipv4.local_addr()
    }
}

/// A connection, which is for one request. It ends when its time is up, whatever the other side
/// does.
#[derive(Debug)]
pub(crate) struct Visit {
    stream: TcpStream,
    end: Pin<Box<Sleep>>,
    /// Free again when this is dropped.
    _place: Option<OwnedSemaphorePermit>,
}

impl Visit {
    fn new(stream: TcpStream, place: Option<OwnedSemaphorePermit>, time: Duration) -> Self {
        Self { stream, end: Box::pin(tokio::time::sleep(time)), _place: place }
    }

    /// Fails once the time is up.
    fn check_time(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.end.as_mut().poll(cx).is_ready() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
    }
}

impl AsyncRead for Visit {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.check_time(cx)?;
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Visit {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        self.check_time(cx)?;
        Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn a_visit_ends_when_its_time_is_up() {
        let (entrance, _) = Entrance::open(0).await.unwrap();
        let mut client = TcpStream::connect(entrance.local_addr().unwrap()).await.unwrap();
        let (stream, _) = entrance.next().await.unwrap();
        let mut visit = Visit::new(stream, None, Duration::from_millis(200));
        client.write_all(b"half a requ").await.unwrap();
        let mut request = Vec::new();
        assert_eq!(visit.read_to_end(&mut request).await.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(request, b"half a requ");
        assert!(visit.write_all(b"too late").await.is_err());
    }
}
