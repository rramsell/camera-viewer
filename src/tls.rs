//! The self-signed certificate, and the limits on connections that use it.

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum_server::accept::Accept;
use axum_server::tls_rustls::RustlsConfig;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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

/// Accepts at most `MAX_CONNECTIONS` at a time; further ones are closed at once.
#[derive(Clone)]
pub struct Limited(Arc<Semaphore>);

impl Limited {
    pub fn new() -> Self {
        Limited(Arc::new(Semaphore::new(MAX_CONNECTIONS)))
    }
}

impl<S> Accept<TcpStream, S> for Limited {
    type Stream = Counted<TcpStream>;
    type Service = S;
    type Future = std::future::Ready<io::Result<(Self::Stream, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        std::future::ready(match self.0.clone().try_acquire_owned() {
            Ok(permit) => stream.set_nodelay(true).map(|()| {
                let counted = Counted {
                    stream,
                    _permit: permit,
                };
                (counted, service)
            }),
            Err(_) => Err(io::Error::other("too many connections")),
        })
    }
}

/// A connection that holds its place in the limit until it closes.
pub struct Counted<T> {
    stream: T,
    _permit: OwnedSemaphorePermit,
}

impl<T: AsyncRead + Unpin> AsyncRead for Counted<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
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

    #[tokio::test]
    async fn connections_past_the_limit_are_closed_until_one_ends() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let limited = Limited(Arc::new(Semaphore::new(2)));
        let accept = async || {
            let _client = TcpStream::connect(address).await.unwrap();
            let (server, _) = listener.accept().await.unwrap();
            limited
                .accept(server, ())
                .await
                .map(|(counted, ())| counted)
        };
        let first = accept().await.unwrap();
        let _second = accept().await.unwrap();
        assert!(accept().await.is_err());
        drop(first);
        assert!(accept().await.is_ok());
    }
}
