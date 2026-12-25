//! A web server that does what a test tells it, byte by byte. (One request per connection.)

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// A request as it arrived.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    /// 0, 1, 2... in the order of arrival.
    pub(crate) number: usize,
    pub(crate) path: String,
    pub(crate) headers: HashMap<String, String>,
}

impl Asked {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// First and last byte of the range that was asked for.
    pub(crate) fn range(&self) -> Option<(u64, Option<u64>)> {
        let (from, to) = self.header("range")?.strip_prefix("bytes=")?.split_once('-')?;
        Some((from.parse().ok()?, to.parse().ok()))
    }

    /// The engine's look at a link: everything from the first byte on.
    pub(crate) fn is_check(&self) -> bool {
        matches!(self.range(), Some((0, None)))
    }
}

/// What happens on all connections of a server.
#[derive(Debug, Default)]
struct Traffic {
    /// The cable is pulled out.
    offline: AtomicBool,
    unplugged: Notify,
}

pub(crate) struct Raw {
    base: String,
    asked: Arc<Mutex<Vec<Asked>>>,
    traffic: Arc<Traffic>,
}

/// The way back to the client.
pub(crate) struct Reply {
    stream: TcpStream,
    traffic: Arc<Traffic>,
}

impl Raw {
    /// Answer every request with `answer`; the connection is closed after it.
    pub(crate) async fn start<F, A>(answer: F) -> Self
    where
        F: Fn(Asked, Reply) -> A + Send + Sync + 'static,
        A: Future<Output = io::Result<()>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (asked, traffic) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Traffic::default()));
        let (list, shared, answer) = (Arc::clone(&asked), Arc::clone(&traffic), Arc::new(answer));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let (list, traffic, answer) = (Arc::clone(&list), Arc::clone(&shared), Arc::clone(&answer));
                tokio::spawn(async move {
                    if traffic.offline.load(Ordering::SeqCst) {
                        reset(&stream);
                        return;
                    }
                    let _ = stream.set_nodelay(true);
                    let Some((path, headers)) = read_request(&mut stream).await else { return };
                    let request = {
                        let mut list = list.lock().unwrap();
                        let number = list.len();
                        list.push(Asked { number, path, headers });
                        list.last().unwrap().clone()
                    };
                    let _ = answer(request, Reply { stream, traffic }).await;
                });
            }
        });
        Self { base, asked, traffic }
    }

    pub(crate) fn link(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    /// The network goes away: every connection breaks, and new ones cannot be made.
    pub(crate) fn unplug(&self) {
        self.traffic.offline.store(true, Ordering::SeqCst);
        self.traffic.unplugged.notify_waiters();
    }

    /// The network is back.
    pub(crate) fn plug_in(&self) {
        self.traffic.offline.store(false, Ordering::SeqCst);
    }
}

/// Close a connection with an error for the other side.
fn reset(stream: &TcpStream) {
    #[expect(deprecated, reason = "a linger time of zero does not block")]
    let _ = stream.set_linger(Some(Duration::ZERO));
}

async fn read_request(stream: &mut TcpStream) -> Option<(String, HashMap<String, String>)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.ok()?);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.lines();
    let path = lines.next()?.split(' ').nth(1)?.trim_start_matches('/').to_owned();
    let headers = lines.filter_map(|line| line.split_once(':')).map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()));
    Some((path, headers.collect()))
}

impl Reply {
    /// The status line and the headers, as they are.
    pub(crate) async fn head(&mut self, status: &str, headers: &str) -> io::Result<()> {
        self.head_bytes(status, headers.as_bytes()).await
    }

    /// The same with headers that are no proper text.
    pub(crate) async fn head_bytes(&mut self, status: &str, headers: &[u8]) -> io::Result<()> {
        let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n").into_bytes();
        for line in headers.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            head.extend_from_slice(line);
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"\r\n");
        self.stream.write_all(&head).await
    }

    /// Send a part of the body, unless the network goes away.
    pub(crate) async fn body(&mut self, bytes: &[u8]) -> io::Result<()> {
        for piece in bytes.chunks(64 * 1024) {
            let unplugged = self.traffic.unplugged.notified();
            if self.traffic.offline.load(Ordering::SeqCst) {
                reset(&self.stream);
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            tokio::select! {
                sent = self.stream.write_all(piece) => sent?,
                () = unplugged => {
                    reset(&self.stream);
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
            }
        }
        Ok(())
    }

    /// Send a part of the body in pieces of `piece` bytes, with a pause after each.
    pub(crate) async fn body_slowly(&mut self, bytes: &[u8], piece: usize, pause: Duration) -> io::Result<()> {
        for piece in bytes.chunks(piece) {
            self.body(piece).await?;
            let unplugged = self.traffic.unplugged.notified();
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = unplugged => {
                    reset(&self.stream);
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
            }
        }
        Ok(())
    }

    /// Send nothing more, but keep the connection open until the client closes it.
    pub(crate) async fn hang(mut self) -> io::Result<()> {
        let mut nothing = [0; 64];
        while self.stream.read(&mut nothing).await? > 0 {}
        Ok(())
    }

    /// Break off with an error.
    pub(crate) fn reset(self) {
        reset(&self.stream);
    }

    /// Send what was asked for of `file`, as a good server does. Returns that part.
    pub(crate) async fn good_head(&mut self, asked: &Asked, file: &[u8], headers: &str) -> io::Result<(usize, usize)> {
        let size = file.len() as u64;
        if let Some((from, to)) = asked.range() {
            let to = to.unwrap_or(size).min(size - 1);
            let length = to - from + 1;
            let range = format!("Content-Range: bytes {from}-{to}/{size}\nContent-Length: {length}\n{headers}");
            self.head("206 Partial Content", &range).await?;
            Ok((from as usize, to as usize + 1))
        } else {
            self.head("200 OK", &format!("Content-Length: {size}\n{headers}")).await?;
            Ok((0, file.len()))
        }
    }

    pub(crate) async fn good(&mut self, asked: &Asked, file: &[u8], headers: &str) -> io::Result<()> {
        let (from, to) = self.good_head(asked, file, headers).await?;
        self.body(&file[from..to]).await
    }
}
