//! The self-signed certificate, and the limits on connections that use it.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum_server::accept::Accept;
use axum_server::tls_rustls::RustlsConfig;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use crate::files::write_private;

const VALID_DAYS: i64 = 365;
const RENEW_DAYS: i64 = 30;
const MAX_CONNECTIONS: usize = 256;

/// Loads the certificate, creating it first if needed.
pub async fn load(dir: &str, hosts: &[String]) -> io::Result<RustlsConfig> {
    let (cert, key) = ensure_cert(dir, hosts, OffsetDateTime::now_utc())?;
    let config = RustlsConfig::from_pem_file(cert, key).await?;
    // The viewer needs nothing from HTTP/2, so it is not offered.
    let mut inner = (*config.get_inner()).clone();
    inner.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.reload_from_config(Arc::new(inner));
    Ok(config)
}

/// Checks daily whether the certificate is due for renewal, and swaps it in.
pub async fn keep_renewed(live: RustlsConfig, dir: String, hosts: Vec<String>) {
    loop {
        tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
        match load(&dir, &hosts).await {
            Ok(fresh) => live.reload_from_config(fresh.get_inner()),
            Err(e) => eprintln!("could not renew the TLS certificate: {e}"),
        }
    }
}

/// Returns paths to a self-signed certificate and key covering `hosts`, reusing
/// the stored pair unless the host list has changed or it expires soon.
fn ensure_cert(dir: &str, hosts: &[String], now: OffsetDateTime) -> io::Result<(String, String)> {
    let cert = format!("{dir}/cert.pem");
    let key = format!("{dir}/key.pem");
    // Written last, so an interrupted update is redone on the next start.
    let info_file = format!("{dir}/hosts.txt");
    let names = hosts.join(",");

    let info = std::fs::read_to_string(&info_file).unwrap_or_default();
    let current = info.split_once('\n').is_some_and(|(stored, expires)| {
        let renew_at = (now + time::Duration::days(RENEW_DAYS)).unix_timestamp();
        stored == names && expires.trim().parse().is_ok_and(|e: i64| e > renew_at)
    });
    if current && Path::new(&cert).exists() && Path::new(&key).exists() {
        return Ok((cert, key));
    }

    std::fs::create_dir_all(dir)?;
    let expires = now + time::Duration::days(VALID_DAYS);
    let mut params = rcgen::CertificateParams::new(hosts.to_vec()).map_err(io::Error::other)?;
    // Allows for clocks that are slightly behind.
    params.not_before = now - time::Duration::days(1);
    params.not_after = expires;
    let key_pair = rcgen::KeyPair::generate().map_err(io::Error::other)?;
    let signed = params.self_signed(&key_pair).map_err(io::Error::other)?;
    write_private(&key, &key_pair.serialize_pem())?;
    write_private(&cert, &signed.pem())?;
    write_private(
        &info_file,
        &format!("{names}\n{}\n", expires.unix_timestamp()),
    )?;
    println!("generated self-signed certificate for {names}");
    Ok((cert, key))
}

/// The open connections, by the address of the other end, and which of them were last used
/// by someone who is signed in. When there are too many, the oldest of the others makes
/// room for a new one, so that strangers can never keep out those who are signed in.
///
/// Tailscale Serve sends requests of several people over one connection, but never two at
/// once, so what counts is who sent the last one.
pub struct Connections {
    most: usize,
    open: Mutex<HashMap<SocketAddr, Open>>,
    count: AtomicU64,
}

struct Open {
    number: u64,
    signed_in: bool,
    /// Closes the connection when it is dropped.
    _close: oneshot::Sender<()>,
}

impl Default for Connections {
    fn default() -> Self {
        Connections::new(MAX_CONNECTIONS)
    }
}

impl Connections {
    fn new(most: usize) -> Self {
        Connections {
            most,
            open: Mutex::default(),
            count: AtomicU64::new(0),
        }
    }

    /// Notes who uses a connection now.
    pub fn used(&self, from: SocketAddr, signed_in: bool) {
        if let Some(open) = self.open.lock().unwrap().get_mut(&from) {
            open.signed_in = signed_in;
        }
    }

    /// A place for a new connection, or `None` if those signed in have all of them.
    fn enter(self: &Arc<Self>, from: SocketAddr) -> Option<Place> {
        let mut open = self.open.lock().unwrap();
        if open.len() >= self.most {
            let strangers = open.iter().filter(|(_, o)| !o.signed_in);
            let oldest = *strangers.min_by_key(|(_, o)| o.number)?.0;
            open.remove(&oldest);
        }
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        let (close, closed) = oneshot::channel();
        let entry = Open {
            number,
            signed_in: false,
            _close: close,
        };
        open.insert(from, entry);
        Some(Place {
            connections: self.clone(),
            from,
            number,
            closed,
        })
    }
}

/// Held by a connection until it closes.
struct Place {
    connections: Arc<Connections>,
    from: SocketAddr,
    number: u64,
    closed: oneshot::Receiver<()>,
}

impl Place {
    /// Fails once the place was given to someone else.
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        // Finished only when the sender is gone.
        if !self.closed.is_terminated() && Pin::new(&mut self.closed).poll(cx).is_pending() {
            return Ok(());
        }
        Err(io::ErrorKind::ConnectionAborted.into())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.connections.open.lock().unwrap();
        // The address may belong to a newer one by now.
        if open
            .get(&self.from)
            .is_some_and(|o| o.number == self.number)
        {
            open.remove(&self.from);
        }
    }
}

/// Gives each connection a place, or closes it at once.
#[derive(Clone)]
pub struct Limited(pub Arc<Connections>);

impl<S> Accept<TcpStream, S> for Limited {
    type Stream = Counted<TcpStream>;
    type Service = S;
    type Future = std::future::Ready<io::Result<(Self::Stream, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let accept = || {
            stream.set_nodelay(true)?;
            let place = self.0.enter(stream.peer_addr()?);
            let place = place.ok_or_else(|| io::Error::other("too many connections"))?;
            Ok((Counted { stream, place }, service))
        };
        std::future::ready(accept())
    }
}

/// A connection that holds its place until it closes.
pub struct Counted<T> {
    stream: T,
    place: Place,
}

impl<T: AsyncRead + Unpin> AsyncRead for Counted<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.place.check(cx)?;
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.place.check(cx)?;
        Pin::new(&mut self.stream).poll_write(cx, buf)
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

    #[test]
    fn certificate_is_reused_until_hosts_change_or_expiry_nears() {
        let dir = std::env::temp_dir().join(format!("cv-tls-{}", std::process::id()));
        let dir_str = dir.to_str().unwrap();
        let now = OffsetDateTime::now_utc();
        let day = time::Duration::days;
        let pem = |hosts: &[&str], at| {
            let hosts: Vec<String> = hosts.iter().map(ToString::to_string).collect();
            let (cert, key) = ensure_cert(dir_str, &hosts, at).unwrap();
            assert!(std::fs::read_to_string(key)
                .unwrap()
                .contains("PRIVATE KEY"));
            std::fs::read_to_string(cert).unwrap()
        };
        let first = pem(&["localhost"], now);
        assert_eq!(
            first,
            pem(&["localhost"], now + day(VALID_DAYS - RENEW_DAYS - 1))
        );
        let renewed = pem(&["localhost"], now + day(VALID_DAYS - RENEW_DAYS + 1));
        assert_ne!(first, renewed);
        assert_ne!(renewed, pem(&["localhost", "127.0.0.1"], now));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A listener with two places, and a way to connect to it: the client's end and the
    /// server's, if it was let in.
    async fn two_places() -> (
        Arc<Connections>,
        impl AsyncFn() -> (TcpStream, Option<Kept>),
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(Connections::new(2));
        let limited = Limited(connections.clone());
        let connect = async move || {
            let client = TcpStream::connect(address).await.unwrap();
            let (server, _) = listener.accept().await.unwrap();
            let kept = limited.accept(server, ()).await;
            (client, kept.ok().map(|(counted, ())| counted))
        };
        (connections, connect)
    }
    type Kept = Counted<TcpStream>;

    #[tokio::test]
    async fn connections_past_the_limit_are_closed_until_one_ends() {
        let (connections, connect) = two_places().await;
        let (one, first) = connect().await;
        let (two, second) = connect().await;
        for client in [&one, &two] {
            connections.used(client.local_addr().unwrap(), true);
        }
        assert!(connect().await.1.is_none());
        drop(first);
        assert!(connect().await.1.is_some());
        drop(second);
        assert!(connections.open.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_oldest_stranger_makes_room() {
        let (connections, connect) = two_places().await;
        let (known, mut kept) = connect().await;
        connections.used(known.local_addr().unwrap(), true);
        let mut held = connect().await;
        // Waiting to read, as a server is that waits for a request.
        let waiting = tokio::spawn(async move { held.1.as_mut().unwrap().read_u8().await });
        tokio::task::yield_now().await;
        for _ in 0..5 {
            assert!(connect().await.1.is_some());
        }
        let ended = tokio::time::timeout(Duration::from_secs(5), waiting).await;
        let error = ended.expect("closed at once").unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert!(kept.as_mut().unwrap().write_all(b"video").await.is_ok());

        // Whoever used it last counts.
        connections.used(known.local_addr().unwrap(), false);
        let (_a, _b) = (connect().await, connect().await);
        assert!(kept.as_mut().unwrap().write_all(b"video").await.is_err());
    }
}
