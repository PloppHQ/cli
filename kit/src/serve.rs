//! The accept loop of Plopp's HTTP servers (the per-app servers and any other server a program builds on this crate).
//!
//! `axum::serve` cannot stop a connection it has handed to its own task, and it has no header read
//! deadline. This loop keeps every connection in a `JoinSet`: on stop the listener
//! closes at once, connections get `STOP_WAIT` to finish what they are doing, then the rest are aborted,
//! so a request that was begun before the stop never gets an answer after it (a token that is replaced, a server that is switched off).
//! Each request carries the peer's address as `ConnectInfo<SocketAddr>`.

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::Router;
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use std::collections::HashMap;
use std::net::IpAddr;
#[cfg(test)]
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tower_service::Service;

/// How long open connections may finish their requests after a stop before they are cut.
pub const STOP_WAIT: Duration = Duration::from_secs(2);

/// What one server accepts.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A request head (also the next one on a kept connection) must arrive within this time, or the
    /// connection is closed. `None`: no limit.
    pub header_read: Option<Duration>,
    /// Most connections open at a time from one address; one more is closed at once.
    pub per_peer: usize,
    /// Most connections open at a time over all addresses.
    pub total: usize,
}

/// Serves `app` on `listener` until `done` turns true. The returned task ends at most about
/// `STOP_WAIT` after that, with every connection closed.
pub fn spawn(listener: TcpListener, app: Router, limits: Limits, mut done: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut builder = hyper::server::conn::http1::Builder::new();
        builder.timer(TokioTimer::new()).header_read_timeout(limits.header_read);
        let graceful = GracefulShutdown::new();
        let open = Arc::new(Mutex::new(Open::default()));
        let mut conns = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                _ = done.wait_for(|s| *s) => break,
                accepted = listener.accept() => accepted,
            };
            let Ok((stream, peer)) = accepted else {
                // Out of file descriptors or a connection reset before accept: wait a little instead of
                // spinning.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            while conns.try_join_next().is_some() {}
            let Some(slot) = Slot::take(&open, peer.ip(), limits) else { continue };
            let app = app.clone();
            let service = hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
                req.extensions_mut().insert(ConnectInfo(peer));
                let mut app = app.clone();
                async move { app.call(req.map(Body::new)).await }
            });
            let conn = graceful.watch(builder.serve_connection(TokioIo::new(stream), service));
            conns.spawn(async move {
                let _slot = slot;
                let _ = conn.await;
            });
        }
        drop(listener);
        let _ = tokio::time::timeout(STOP_WAIT, graceful.shutdown()).await;
        conns.shutdown().await;
    })
}

/// Most open files Plopp asks for: a Finder start gives a process 256, and a server with many connections may
/// need more than that on its own, plus the stores of the apps it watches.
const OPEN_FILES: libc::rlim_t = 10240;

/// Raises this process's soft limit of open files to `OPEN_FILES` (or the hard limit, if lower); never
/// lowers it. Answers the soft limit now.
pub fn raise_open_file_limit() -> std::io::Result<libc::rlim_t> {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let want = OPEN_FILES.min(lim.rlim_max);
    if lim.rlim_cur < want {
        let new = libc::rlimit { rlim_cur: want, rlim_max: lim.rlim_max };
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &new) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        lim.rlim_cur = want;
    }
    Ok(lim.rlim_cur)
}

#[derive(Default)]
struct Open {
    by_peer: HashMap<IpAddr, usize>,
    total: usize,
}

/// One open connection, counted while it lives.
struct Slot {
    open: Arc<Mutex<Open>>,
    ip: IpAddr,
}

impl Slot {
    fn take(open: &Arc<Mutex<Open>>, ip: IpAddr, limits: Limits) -> Option<Slot> {
        let mut o = open.lock().unwrap();
        let n = o.by_peer.get(&ip).copied().unwrap_or(0);
        if n >= limits.per_peer || o.total >= limits.total {
            return None;
        }
        o.by_peer.insert(ip, n + 1);
        o.total += 1;
        Some(Slot { open: open.clone(), ip })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut o = self.open.lock().unwrap();
        o.total -= 1;
        if let Some(n) = o.by_peer.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                o.by_peer.remove(&self.ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const LIMITS: Limits = Limits { header_read: Some(Duration::from_millis(300)), per_peer: 2, total: 3 };

    async fn server(limits: Limits) -> (SocketAddr, watch::Sender<bool>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, done) = watch::channel(false);
        let app = Router::new().route("/", get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }));
        (addr, stop, spawn(listener, app, limits, done))
    }

    /// Bytes until the server closes the connection; panics if it is still open after `wait`.
    async fn until_closed(s: &mut TcpStream, wait: Duration) -> String {
        let mut out = Vec::new();
        tokio::time::timeout(wait, s.read_to_end(&mut out)).await.expect("the connection is still open").unwrap_or(0);
        String::from_utf8_lossy(&out).into_owned()
    }

    async fn ask(s: &mut TcpStream, addr: SocketAddr) -> String {
        s.write_all(format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes()).await.unwrap();
        let mut buf = [0u8; 1024];
        let n = s.read(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn the_open_file_limit_is_raised_and_never_lowered() {
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
        let low = libc::rlimit { rlim_cur: 256.min(lim.rlim_max), rlim_max: lim.rlim_max };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &low) }, 0);
        let now = raise_open_file_limit().unwrap();
        assert_eq!(now, OPEN_FILES.min(lim.rlim_max));
        assert_eq!(raise_open_file_limit().unwrap(), now, "asking again changes nothing");
        // Restore what the test process had, if it was higher.
        if lim.rlim_cur > now {
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) }, 0);
        }
    }

    #[tokio::test]
    async fn a_half_sent_request_is_closed_after_the_header_deadline() {
        let (addr, _stop, _task) = server(LIMITS).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\nHost: ").await.unwrap();
        let answer = until_closed(&mut s, Duration::from_secs(3)).await;
        assert!(!answer.contains("200 OK"), "{answer}");
    }

    #[tokio::test]
    async fn an_idle_kept_connection_is_closed_after_the_header_deadline() {
        let (addr, _stop, _task) = server(LIMITS).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        assert!(ask(&mut s, addr).await.contains("127.0.0.1"), "requests carry the peer address");
        until_closed(&mut s, Duration::from_secs(3)).await;
    }

    #[tokio::test]
    async fn connections_over_the_limit_are_closed_at_once() {
        let (addr, _stop, _task) = server(LIMITS).await;
        let mut a = TcpStream::connect(addr).await.unwrap();
        let mut b = TcpStream::connect(addr).await.unwrap();
        assert!(ask(&mut a, addr).await.contains("200 OK"));
        assert!(ask(&mut b, addr).await.contains("200 OK"));
        let mut c = TcpStream::connect(addr).await.unwrap();
        assert_eq!(until_closed(&mut c, Duration::from_secs(1)).await, "", "a third connection from one address");
        drop(a);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut d = TcpStream::connect(addr).await.unwrap();
        assert!(ask(&mut d, addr).await.contains("200 OK"), "a closed connection frees its place");
    }

    #[tokio::test]
    async fn stop_cuts_a_half_sent_request_and_closes_the_port() {
        let (addr, stop, task) = server(Limits { header_read: None, per_peer: usize::MAX, total: usize::MAX }).await;
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        stop.send(true).unwrap();
        task.await.unwrap();
        assert!(started.elapsed() < STOP_WAIT + Duration::from_secs(1), "{:?}", started.elapsed());
        let _ = s.write_all(format!("Host: {addr}\r\n\r\n").as_bytes()).await;
        assert!(!until_closed(&mut s, Duration::from_secs(1)).await.contains("200 OK"));
        assert!(TcpStream::connect(addr).await.is_err(), "the port is closed");
    }
}
