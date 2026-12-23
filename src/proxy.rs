//! `camera-viewer proxy`: the uploader's only way out. It runs in a container of its own,
//! with no secrets, and connects to Proton's hosts and nothing else.
//!
//! From an ordinary Docker network a container reaches the whole home network, and on
//! Docker Desktop even programs that listen only on the computer's own loopback address.
//! The uploader runs a program that is not ours, so it is on internal networks only and
//! has to ask here. What it sends stays encrypted between it and Proton.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::{sleep_until, timeout, Instant};

use crate::pages::one_line;

pub const PORT: u16 = 3128;
/// Where Proton's tool talks to Proton.
const API: &str = "drive-api.proton.me";
/// The rest of the names of the hosts that take the contents of files. Proton says
/// during an upload which one to use, such as `fra-storage.proton.me`.
const STORAGE: &str = "-storage.proton.me";
/// Refused and used hosts are logged once each, and no more of them than this.
const MAX_LOGGED: usize = 100;
/// Tries at most this many of a host's addresses.
const MAX_ADDRESSES: usize = 4;

#[derive(Clone, Copy)]
pub struct Limits {
    pub connections: usize,
    /// Bytes in a request.
    pub head: usize,
    /// Longest wait for a request, for an address, and for a connection to one.
    pub start: Duration,
    /// A connection is closed after this long without a byte in either direction.
    pub idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connections: 64,
            head: 4096,
            start: Duration::from_secs(10),
            idle: Duration::from_secs(5 * 60),
        }
    }
}

type Resolve = Box<dyn Fn(String) -> BoxFuture<'static, Vec<SocketAddr>> + Send + Sync>;

pub struct Proxy {
    limits: Limits,
    places: Arc<Semaphore>,
    resolve: Resolve,
    /// Replaced only in tests, which have no other address than loopback.
    may_reach: fn(IpAddr) -> bool,
    logged: Mutex<HashSet<String>>,
}

fn allowed_host(host: &str) -> bool {
    let storage = host.strip_suffix(STORAGE).is_some_and(|place| {
        !place.is_empty()
            && place
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    });
    host == API || storage
}

/// Whether an address is on the public internet, and not on this computer, the home
/// network, a Tailscale network, or in a range that means something special.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let special = ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        // Carriers' own networks, and Tailscale.
        || (a == 100 && (64..128).contains(&b))
        || (a, b, c) == (192, 0, 0)
        || (a, b, c) == (192, 88, 99)
        // For measuring networks.
        || (a == 198 && (18..20).contains(&b))
        // Multicast, reserved and broadcast.
        || a >= 224;
    !special
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // Only this part of all addresses is in public use. IPv4 addresses written as IPv6
    // are not in it, nor are loopback, link-local and private ones.
    let global = s[0] & 0xE000 == 0x2000;
    // Special uses, among them Teredo, and documentation. 6to4 has an IPv4 address in it.
    let special = (s[0] == 0x2001 && s[1] < 0x0200)
        || (s[0] == 0x2001 && s[1] == 0x0DB8)
        || s[0] == 0x2002
        || (s[0] == 0x3FFF && s[1] < 0x1000);
    global && !special
}

/// The host and port of a request to connect, or the status to refuse it with.
fn target(head: &[u8]) -> Result<(String, u16), &'static str> {
    const BAD: &str = "400 Bad Request";
    let head = std::str::from_utf8(head).map_err(|_| BAD)?;
    let line = head.lines().next().ok_or(BAD)?;
    let parts: Vec<&str> = line.split(' ').collect();
    let [method, target, version] = parts[..] else {
        return Err(BAD);
    };
    if method != "CONNECT" {
        return Err("405 Method Not Allowed");
    }
    if !version.starts_with("HTTP/1.") {
        return Err(BAD);
    }
    let (host, port) = target.rsplit_once(':').ok_or(BAD)?;
    let port = port.parse().map_err(|_| BAD)?;
    Ok((host.to_ascii_lowercase(), port))
}

impl Proxy {
    pub fn new(limits: Limits) -> Self {
        Proxy {
            limits,
            places: Arc::new(Semaphore::new(limits.connections)),
            resolve: Box::new(|host| {
                async move {
                    let found = tokio::net::lookup_host((host, 443)).await;
                    found.map(Iterator::collect).unwrap_or_default()
                }
                .boxed()
            }),
            may_reach: is_public,
            logged: Mutex::default(),
        }
    }

    /// Logs something about a host the first time.
    fn log(&self, what: &str, host: &str, port: u16) {
        let line = one_line(&format!("proxy: {what} {host}:{port}"));
        let mut logged = self.logged.lock().unwrap();
        if logged.len() < MAX_LOGGED && logged.insert(line.clone()) {
            eprintln!("{line}");
        }
    }

    pub async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // Out of file descriptors, say. Others may be freed in a moment.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            // One too many is closed at once.
            if let Ok(place) = self.places.clone().try_acquire_owned() {
                let proxy = self.clone();
                tokio::spawn(async move {
                    proxy.handle(stream).await;
                    drop(place);
                });
            }
        }
    }

    async fn handle(&self, mut client: TcpStream) {
        let opened = match timeout(self.limits.start, self.read_head(&mut client)).await {
            Ok(Some((head, rest))) => self.open(&head).await.map(|server| (server, rest)),
            Ok(None) => Err("400 Bad Request"),
            Err(_) => Err("408 Request Timeout"),
        };
        let (mut server, rest) = match opened {
            Ok(opened) => opened,
            Err(status) => {
                let answer = format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n");
                let write = client.write_all(answer.as_bytes());
                let _ = timeout(Duration::from_secs(1), write).await;
                return;
            }
        };
        let start = async {
            client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
            server.write_all(&rest).await
        };
        if matches!(timeout(self.limits.start, start).await, Ok(Ok(()))) {
            relay(&mut client, &mut server, self.limits.idle).await;
        }
    }

    /// Reads up to the empty line. Returns what came before it, and what came after.
    async fn read_head(&self, client: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
        let mut head = Vec::with_capacity(self.limits.head);
        loop {
            let room = self.limits.head - head.len();
            let read = (&mut *client).take(room as u64).read_buf(&mut head).await;
            if room == 0 || read.ok()? == 0 {
                return None;
            }
            if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let rest = head.split_off(at + 4);
                return Some((head, rest));
            }
        }
    }

    async fn open(&self, head: &[u8]) -> Result<TcpStream, &'static str> {
        const REFUSED: &str = "403 Forbidden";
        const FAILED: &str = "502 Bad Gateway";
        let (host, port) = target(head)?;
        if port != 443 || !allowed_host(&host) {
            self.log("refused", &host, port);
            return Err(REFUSED);
        }
        let found = timeout(self.limits.start, (self.resolve)(host.clone())).await;
        let found = found.map_err(|_| FAILED)?;
        if found.is_empty() {
            return Err(FAILED);
        }
        // Connected to by address, so a name cannot mean something else a moment later.
        let public: Vec<_> = found
            .into_iter()
            .filter(|a| (self.may_reach)(a.ip()))
            .collect();
        if public.is_empty() {
            self.log("refused, for its address is not public,", &host, port);
            return Err(REFUSED);
        }
        for address in public.iter().take(MAX_ADDRESSES) {
            let connecting = TcpStream::connect(address);
            if let Ok(Ok(server)) = timeout(self.limits.start, connecting).await {
                let _ = server.set_nodelay(true);
                self.log("used", &host, port);
                return Ok(server);
            }
        }
        Err(FAILED)
    }
}

/// Passes bytes on in both directions until both ends are done, or nothing has moved for
/// a while.
async fn relay(client: &mut TcpStream, server: &mut TcpStream, idle: Duration) {
    let moved = Mutex::new(Instant::now());
    let (mut from_client, mut to_client) = client.split();
    let (mut from_server, mut to_server) = server.split();
    let both = async {
        tokio::join!(
            pass(&mut from_client, &mut to_server, &moved),
            pass(&mut from_server, &mut to_client, &moved)
        )
    };
    let quiet = async {
        loop {
            let last = *moved.lock().unwrap();
            if last.elapsed() >= idle {
                return;
            }
            sleep_until(last + idle).await;
        }
    };
    tokio::select! {
        _ = both => {}
        () = quiet => {}
    }
}

async fn pass(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    moved: &Mutex<Instant>,
) {
    let mut buffer = vec![0; 32 << 10];
    while let Ok(n @ 1..) = from.read(&mut buffer).await {
        *moved.lock().unwrap() = Instant::now();
        if to.write_all(&buffer[..n]).await.is_err() {
            break;
        }
        *moved.lock().unwrap() = Instant::now();
    }
    let _ = to.shutdown().await;
}

pub async fn run() -> Result<(), String> {
    let listener = TcpListener::bind(("0.0.0.0", PORT)).await;
    let listener = listener.map_err(|e| format!("could not listen: {e}"))?;
    println!("proxy ready");
    tokio::select! {
        () = Arc::new(Proxy::new(Limits::default())).serve(listener) => {}
        () = crate::stop_signal() => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        connections: 3,
        head: 1000,
        start: Duration::from_millis(400),
        idle: Duration::from_millis(400),
    };

    /// A proxy whose names all lead to these addresses.
    async fn start(to: &[SocketAddr], may_reach: fn(IpAddr) -> bool) -> (Arc<Proxy>, SocketAddr) {
        let to = to.to_vec();
        let proxy = Arc::new(Proxy {
            resolve: Box::new(move |_| futures_util::future::ready(to.clone()).boxed()),
            may_reach,
            ..Proxy::new(LIMITS)
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(proxy.clone().serve(listener));
        (proxy, address)
    }

    /// Sends back whatever it gets, and counts its visitors.
    async fn echo() -> (SocketAddr, Arc<Mutex<u32>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let visits = Arc::new(Mutex::new(0));
        let count = visits.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                *count.lock().unwrap() += 1;
                tokio::spawn(async move {
                    let (mut from, mut to) = stream.split();
                    let _ = tokio::io::copy(&mut from, &mut to).await;
                });
            }
        });
        (address, visits)
    }

    async fn ask(proxy: SocketAddr, request: &str) -> (TcpStream, String) {
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = vec![0; 4096];
        let read = timeout(Duration::from_secs(3), stream.read(&mut answer)).await;
        let n = read.expect("an answer in time").unwrap_or(0);
        let answer = String::from_utf8_lossy(&answer[..n]).into_owned();
        (stream, answer)
    }

    const GOOD: &str = "CONNECT drive-api.proton.me:443 HTTP/1.1\r\nHost: x\r\n\r\n";

    #[tokio::test]
    async fn bytes_pass_both_ways_to_a_listed_host() {
        let (server, visits) = echo().await;
        let (_, proxy) = start(&[server], |_| true).await;
        // Something sent along with the request is not lost.
        let (mut stream, answer) = ask(proxy, &format!("{GOOD}first,")).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        stream.write_all(&[b'x'; 200_000]).await.unwrap();
        stream.shutdown().await.unwrap();
        let mut back = Vec::new();
        let read = timeout(Duration::from_secs(3), stream.read_to_end(&mut back)).await;
        read.expect("it ends").unwrap();
        let text = answer.into_bytes();
        let all = [&text[..], &back].concat();
        assert_eq!(all.iter().filter(|c| **c == b'x').count(), 200_000);
        assert!(all.windows(6).any(|w| w == b"first,"));
        assert_eq!(*visits.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn everything_else_is_refused_without_connecting() {
        let (server, visits) = echo().await;
        let (proxy, address) = start(&[server], |_| true).await;
        for (request, status) in [
            ("CONNECT example.com:443 HTTP/1.1", 403),
            ("CONNECT host.docker.internal:443 HTTP/1.1", 403),
            ("CONNECT 192.168.1.1:443 HTTP/1.1", 403),
            ("CONNECT [::1]:443 HTTP/1.1", 403),
            ("CONNECT drive-api.proton.me:80 HTTP/1.1", 403),
            ("CONNECT drive-api.proton.me:22 HTTP/1.1", 403),
            ("CONNECT drive-api.proton.me.example.com:443 HTTP/1.1", 403),
            ("CONNECT drive-api.proton.me HTTP/1.1", 400),
            ("CONNECT drive-api.proton.me:443:443 HTTP/1.1", 403),
            ("CONNECT drive-api.proton.me:99999 HTTP/1.1", 400),
            ("GET https://drive-api.proton.me/ HTTP/1.1", 405),
            ("POST / HTTP/1.1", 405),
            ("nonsense", 400),
            ("", 400),
        ] {
            let (_, answer) = ask(address, &format!("{request}\r\n\r\n")).await;
            let want = format!("HTTP/1.1 {status} ");
            assert!(answer.starts_with(&want), "{request}: {answer}");
        }
        assert_eq!(*visits.lock().unwrap(), 0);
        // A name cannot put a line of its own into the log.
        let bad = "CONNECT a\u{1b}[2J\u{202e}\rb.example:443 HTTP/1.1\r\n\r\n";
        ask(address, bad).await;
        let logged = proxy.logged.lock().unwrap();
        assert!(logged.contains("proxy: refused example.com:443"));
        assert!(logged.iter().all(|l| !l.chars().any(char::is_control)));
        assert!(logged.iter().all(|l| !l.contains('\u{202e}')));
    }

    #[tokio::test]
    async fn a_listed_name_with_an_address_at_home_is_refused() {
        let (server, visits) = echo().await;
        let (_, proxy) = start(&[server], is_public).await;
        let (_, answer) = ask(proxy, GOOD).await;
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        assert_eq!(*visits.lock().unwrap(), 0);
        // The one that may not be reached is left out, and the others are tried.
        let nobody = SocketAddr::from(([127, 0, 0, 2], server.port()));
        let only_one = |ip: IpAddr| ip == IpAddr::from([127, 0, 0, 1]);
        let (_, proxy) = start(&[nobody, server], only_one).await;
        assert!(ask(proxy, GOOD).await.1.starts_with("HTTP/1.1 200 "));
        assert_eq!(*visits.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn slow_long_idle_and_too_many_are_cut_off() {
        let (server, _) = echo().await;
        let (_, proxy) = start(&[server], |_| true).await;
        let (_, answer) = ask(proxy, "CONNECT drive-api").await;
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
        let long = format!("CONNECT {}:443 HTTP/1.1", "a".repeat(5000));
        let (_, answer) = ask(proxy, &long).await;
        assert!(answer.is_empty() || answer.starts_with("HTTP/1.1 400 "));

        // One that is used stays open for longer than an idle one may.
        let (mut stream, _) = ask(proxy, GOOD).await;
        let mut byte = [0];
        for _ in 0..8 {
            tokio::time::sleep(LIMITS.idle / 4).await;
            stream.write_all(b"x").await.unwrap();
            stream.read_exact(&mut byte).await.unwrap();
        }
        let started = Instant::now();
        let end = timeout(Duration::from_secs(3), stream.read(&mut byte)).await;
        assert!(matches!(end, Ok(Ok(0) | Err(_))), "closed when idle");
        assert!(started.elapsed() >= LIMITS.idle / 2);

        // All places are taken, so the next gets nothing until one is free.
        let mut held = Vec::new();
        for _ in 0..LIMITS.connections {
            let (stream, answer) = ask(proxy, GOOD).await;
            assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
            held.push(stream);
        }
        let mut extra = TcpStream::connect(proxy).await.unwrap();
        let _ = extra.write_all(GOOD.as_bytes()).await;
        let end = timeout(Duration::from_secs(3), extra.read(&mut byte)).await;
        assert!(matches!(end, Ok(Ok(0) | Err(_))));
        drop(held);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(ask(proxy, GOOD).await.1.starts_with("HTTP/1.1 200 "));
    }

    #[test]
    fn only_protons_hosts_are_listed() {
        for good in [API, "fra-storage.proton.me", "zrh-storage.proton.me"] {
            assert!(allowed_host(good), "{good}");
        }
        for bad in [
            "",
            "proton.me",
            "-storage.proton.me",
            "a.b-storage.proton.me",
            "evil.com/-storage.proton.me",
            "x-storage.proton.me.example",
            "xdrive-api.proton.me",
            "drive-api.proton.me.",
            "é-storage.proton.me",
        ] {
            assert!(!allowed_host(bad), "{bad}");
        }
    }

    #[test]
    fn only_public_addresses_may_be_reached() {
        for good in [
            "185.70.42.40",
            "1.1.1.1",
            "100.63.0.1",
            "100.128.0.1",
            "172.32.0.1",
            "223.255.255.1",
            "2a06:98c1:3120::1",
            "2001:4860:4860::8888",
        ] {
            assert!(is_public(good.parse().unwrap()), "{good}");
        }
        for bad in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.100.100.100",
            "127.0.0.1",
            "127.9.9.9",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.8",
            "192.0.2.1",
            "192.168.65.254",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:1.1.1.1",
            "::7f00:1",
            "64:ff9b::7f00:1",
            "fc00::1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "ff02::1",
            "2001::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff::1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad}");
        }
    }
}
