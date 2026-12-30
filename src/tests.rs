//! The recordings API from outside: the real routes, a real WebSocket client and
//! ffmpeg, with a fake DVR behind them.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, Message};
use tokio_tungstenite::WebSocketStream;

use crate::config::Config;
use crate::dvr::fake::{at, quick, Fake, Search, Video};
use crate::dvr::tests::eventually;
use crate::dvr::Timing;
use crate::mp4::{Segment, Splitter};
use crate::{router, AppState};

pub const TOKEN: &str = "an-invented-token";
pub const FIRST: &str = "start=2026-12-10T08:00:00&end=2026-12-10T08:00:20";

pub struct Site {
    pub fake: Arc<Fake>,
    pub state: AppState,
    pub host: String,
    pub dir: std::path::PathBuf,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.state.devices.flush();
        self.state.saves.flush();
        self.state.names.flush();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Site {
    pub async fn start(name: &str, timing: Timing) -> Self {
        Self::start_with(name, timing, None, |_| {}).await
    }

    /// `uploader` is the host and token of one, and `change` can replace parts.
    pub async fn start_with(
        name: &str,
        timing: Timing,
        uploader: Option<(&str, &str)>,
        change: impl FnOnce(&mut AppState),
    ) -> Self {
        let fake = Fake::start().await;
        let dir = std::env::temp_dir().join(format!("cv-site-{}-{name}", std::process::id()));
        std::fs::create_dir_all(dir.join("spool")).unwrap();
        let port = fake.port.to_string();
        let cfg = Config::from_lookup(|key| match key {
            "DVR_HOST" => Some("127.0.0.1".into()),
            "DVR_PORT" => Some(port.clone()),
            "DVR_USER" => Some(crate::dvr::fake::USER.into()),
            "DVR_PASS" => Some(crate::dvr::fake::PASSWORD.into()),
            "UI_PASSWORD" => Some("an-invented-password".into()),
            "CAMERAS" => Some("1,2".into()),
            "DATA_DIR" => dir.to_str().map(Into::into),
            "NAMES" => Some("1=Front door,2=../../--help; rm -rf $HOME".into()),
            "UPLOADER" => uploader.map(|u| u.0.into()),
            "SPOOL_DIR" => dir.join("spool").to_str().map(Into::into),
            "UPLOADER_TOKEN" => uploader.map(|u| u.1.into()),
            _ => None,
        });
        let mut state = AppState::new(Arc::new(cfg), timing);
        change(&mut state);
        tokio::spawn(state.saves.clone().run());
        state.devices.add(TOKEN, "test".into(), false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let app = router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Site {
            fake,
            state,
            host,
            dir,
        }
    }

    /// A plain GET. Returns the status, headers in lower case, and body.
    pub async fn get(&self, path: &str, token: Option<&str>) -> (u16, String, String) {
        let mut stream = TcpStream::connect(&self.host).await.unwrap();
        let cookie = token.map_or(String::new(), |t| format!("Cookie: __Host-session={t}\r\n"));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{cookie}Connection: close\r\n\r\n",
            self.host
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        // Icons are not text.
        let text = String::from_utf8_lossy(&answer);
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let status = head[9..12].parse().unwrap();
        (status, head.to_lowercase(), body.to_string())
    }

    /// Sends JSON. Returns the status and the answer, or null if that is not JSON.
    pub async fn post(
        &self,
        path: &str,
        token: Option<&str>,
        origin: &str,
        body: &str,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.host).await.unwrap();
        let cookie = token.map_or(String::new(), |t| format!("Cookie: __Host-session={t}\r\n"));
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{cookie}Origin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host,
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text).await;
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let body = serde_json::from_str(body).unwrap_or(Value::Null);
        (head[9..12].parse().unwrap(), body)
    }

    /// Sends a form, as the pages do. Returns the status.
    pub async fn post_form(&self, path: &str, token: &str, origin: &str, body: &str) -> u16 {
        self.send_form(path, token, origin, body).await.0
    }

    /// The same, but returns the head and body of the answer too.
    pub async fn send_form(
        &self,
        path: &str,
        token: &str,
        origin: &str,
        body: &str,
    ) -> (u16, String, String) {
        let mut stream = TcpStream::connect(&self.host).await.unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nCookie: __Host-session={token}\r\nOrigin: {origin}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host,
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).await.unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head[9..12].parse().unwrap(), head.into(), body.into())
    }

    pub async fn json(&self, path: &str) -> Value {
        let (status, head, body) = self.get(path, Some(TOKEN)).await;
        assert_eq!(status, 200, "{path}");
        assert!(head.contains("cache-control: no-store"));
        serde_json::from_str(&body).unwrap()
    }

    pub async fn connect(&self, path: &str, token: &str, origin: &str) -> Result<Page, u16> {
        let url = format!("ws://{}{path}", self.host);
        let mut request = url.into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert("Origin", origin.parse().unwrap());
        let cookie = format!("__Host-session={token}");
        headers.insert("Cookie", cookie.parse().unwrap());
        let stream = TcpStream::connect(&self.host).await.unwrap();
        match tokio_tungstenite::client_async(request, stream).await {
            Ok((socket, _)) => Ok(Page {
                socket,
                splitter: Splitter::default(),
                notes: Vec::new(),
                bytes: 0,
                samples: 0,
                video: Vec::new(),
            }),
            Err(tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("{e}"),
        }
    }

    pub async fn play(&self, range: &str) -> Page {
        let origin = format!("https://{}", self.host);
        let path = format!("/ws/playback/1?{range}");
        self.connect(&path, TOKEN, &origin).await.unwrap()
    }

    pub async fn all_closed(&self) {
        let open = || self.fake.playbacks.load(SeqCst);
        eventually("the playback closed", || open() == 0).await;
    }
}

/// The browser's side of a playback.
pub struct Page {
    socket: WebSocketStream<TcpStream>,
    splitter: Splitter,
    notes: Vec<Value>,
    bytes: usize,
    pub samples: u32,
    video: Vec<u8>,
}

impl Page {
    pub async fn credit(&mut self, until: f64) {
        let text = json!({"type": "credit", "until": until}).to_string();
        self.socket.send(Message::text(text)).await.unwrap();
    }

    /// Reads until the socket closes, and returns the close code.
    pub async fn finish(&mut self) -> u16 {
        loop {
            match self.next(Duration::from_secs(10)).await {
                Some(None) => {}
                Some(Some(code)) => return code,
                None => panic!("the server went quiet; notes so far: {:?}", self.notes),
            }
        }
    }

    /// Reads until nothing arrives for a while.
    pub async fn drain(&mut self) {
        while let Some(message) = self.next(Duration::from_millis(400)).await {
            assert_eq!(message, None, "closed early: {:?}", self.notes);
        }
    }

    /// `None` if nothing came, or `Some(close code)` once closed.
    async fn next(&mut self, wait: Duration) -> Option<Option<u16>> {
        let message = tokio::time::timeout(wait, self.socket.next()).await.ok()?;
        match message.expect("a close message first").expect("no error") {
            Message::Binary(b) => {
                self.bytes += b.len();
                self.splitter.buffer().extend_from_slice(&b);
                while let Some(segment) = self.splitter.next_segment().unwrap() {
                    if let Segment::Fragment { bytes, .. } = segment {
                        // The sample count is the first field of the `trun` box.
                        let trun = bytes.windows(4).position(|w| w == b"trun").unwrap();
                        let count = bytes[trun + 8..trun + 12].try_into().unwrap();
                        self.samples += u32::from_be_bytes(count);
                    }
                }
                self.video.extend_from_slice(&b);
            }
            Message::Text(t) => self.notes.push(serde_json::from_str(&t).unwrap()),
            Message::Close(frame) => return Some(Some(frame.map_or(0, |f| f.code.into()))),
            _ => {}
        }
        Some(None)
    }
}

#[tokio::test]
async fn every_answer_has_the_security_headers() {
    let site = Site::start("headers", Timing::default()).await;
    let paths = [
        ("/", Some(TOKEN), 200),
        ("/recordings", Some(TOKEN), 200),
        ("/admin", Some(TOKEN), 200),
        ("/", None, 303),
        ("/admin", None, 303),
        ("/login", None, 200),
        ("/devices", None, 303),
        ("/api/devices", None, 401),
        ("/api/devices", Some(TOKEN), 200),
        ("/static/old/app.js", None, 200),
        ("/static/old/Cargo.toml", None, 404),
        ("/static/old/..%2Findex.html", None, 404),
        ("/nowhere", None, 404),
        ("/snap/1", None, 401),
    ];
    for (path, token, expected) in paths {
        let (status, head, body) = site.get(path, token).await;
        assert_eq!(status, expected, "{path}");
        assert!(head.contains("content-security-policy: default-src 'none'; script-src 'self';"));
        assert!(head.contains("frame-ancestors 'none'") && !head.contains("unsafe-"));
        assert!(head.contains("x-content-type-options: nosniff"));
        assert!(head.contains("referrer-policy: same-origin"));
        assert!(head.contains("cross-origin-resource-policy: same-origin"));
        if head.contains("text/html") {
            assert!(head.contains("cache-control: no-store"), "{path}");
            assert!(!body.contains("{{") && !body.contains("<style") && !body.contains("style="));
        }
    }
    let list = site.json("/api/devices").await;
    assert_eq!(list[0]["label"], "test");
    assert_eq!(list[0]["me"], true);
    assert!(!list.to_string().contains(TOKEN));
}

#[tokio::test]
async fn every_route_needs_a_sign_in() {
    let site = Site::start("auth", quick()).await;
    let origin = format!("https://{}", site.host);
    for path in [
        "/api/recordings?date=2026-12-10",
        "/api/recordings/days?month=2026-12",
        "/api/recordings?nonsense",
    ] {
        for token in [None, Some("wrong")] {
            let (status, head, body) = site.get(path, token).await;
            assert_eq!((status, body.as_str()), (401, ""), "{path}");
            assert!(head.contains("cache-control: no-store"));
        }
    }
    let path = format!("/ws/playback/1?{FIRST}");
    assert_eq!(site.connect(&path, "wrong", &origin).await.err(), Some(401));
    let elsewhere = "https://other.example";
    assert_eq!(site.connect(&path, TOKEN, elsewhere).await.err(), Some(403));
    assert_eq!(site.fake.received.lock().unwrap().len(), 0, "DVR untouched");
}

#[tokio::test]
async fn bad_requests_never_reach_the_dvr() {
    let site = Site::start("bad", quick()).await;
    let origin = format!("https://{}", site.host);
    for path in [
        "/api/recordings",
        "/api/recordings?date=2026-02-30",
        "/api/recordings?date=2026-12-10&more=1",
        "/api/recordings/days?month=2026-13",
        "/api/recordings/days?month=1970-01",
    ] {
        assert_eq!(site.get(path, Some(TOKEN)).await.0, 400, "{path}");
    }
    for (path, want) in [
        ("/ws/playback/1", 400),
        ("/ws/playback/1?start=2026-12-10T08:00:00", 400),
        (
            "/ws/playback/1?start=2026-12-10T08:00:00&end=2026-12-10T07:00:00",
            400,
        ),
        (
            "/ws/playback/1?start=2026-12-10T08:00:00&end=2026-12-12T08:00:00",
            400,
        ),
        (
            "/ws/playback/1?start=2026-12-10T08:00:00Z&end=2026-12-10T08:01:00Z",
            400,
        ),
        (
            "/ws/playback/3?start=2026-12-10T08:00:00&end=2026-12-10T08:01:00",
            404,
        ),
        (
            "/ws/playback/0?start=2026-12-10T08:00:00&end=2026-12-10T08:01:00",
            404,
        ),
    ] {
        let got = site.connect(path, TOKEN, &origin).await;
        assert_eq!(got.err(), Some(want), "{path}");
    }
    assert_eq!(site.fake.received.lock().unwrap().len(), 0, "DVR untouched");
}

#[tokio::test]
async fn days_and_lists() {
    let site = Site::start("list", quick()).await;
    let month = "/api/recordings/days?month=2026-12";
    let first = site.json(month).await;
    assert_eq!(first["pending"], true);
    let mut reply = first;
    while reply["pending"] == true {
        tokio::time::sleep(Duration::from_millis(20)).await;
        reply = site.json(month).await;
    }
    assert_eq!(reply["month"], "2026-12");
    assert_eq!(reply["error"], Value::Null);
    assert_eq!(reply["days"].as_array().unwrap().len(), 31);
    assert_eq!(
        reply["days"][9],
        json!({"date": "2026-12-10", "cameras": {"1": "yes", "2": "yes"}})
    );
    assert_eq!(
        reply["days"][10],
        json!({"date": "2026-12-11", "cameras": {"1": "no", "2": "no"}})
    );

    let list = site.json("/api/recordings?date=2026-12-10").await;
    assert_eq!(
        list,
        json!({"date": "2026-12-10", "cameras": [
            {"id": 1, "error": null, "recordings": [
                {"start": "2026-12-10T08:00:00", "end": "2026-12-10T08:00:20", "size": 1_000_000},
                {"start": "2026-12-10T09:30:00", "end": "2026-12-10T09:31:00", "size": 1_000_000}]},
            {"id": 2, "error": null, "recordings": [
                {"start": "2026-12-10T10:00:00", "end": "2026-12-10T10:00:05", "size": 1_000_000}]}]})
    );

    // An empty day and a day that could not be read look different.
    let empty = site.json("/api/recordings?date=2020-01-01").await;
    assert_eq!(empty["cameras"][0]["recordings"], json!([]));
    site.fake.set(|s| s.search = Search::Refuse(50));
    let failed = site.json("/api/recordings?date=2020-01-02").await;
    assert_eq!(failed["cameras"][0]["recordings"], Value::Null);
    assert_eq!(failed["cameras"][0]["error"], "failed");
}

/// Decodes video with ffmpeg, to show that it is more than well-formed boxes.
/// Returns when each frame is shown, in milliseconds.
async fn decoded_times(video: Vec<u8>) -> Vec<u32> {
    let mut child = tokio::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i", "pipe:0"])
        .args(["-fps_mode", "passthrough", "-enc_time_base", "1:1000"])
        .args(["-f", "framemd5", "pipe:1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let write = async move { stdin.write_all(&video).await };
    let (written, output) = tokio::join!(write, child.wait_with_output());
    written.unwrap();
    let output = output.unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    // Lines are: stream, dts, pts, duration, size, hash.
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split(',').nth(2).unwrap().trim().parse().unwrap())
        .collect()
}

#[tokio::test]
async fn a_recording_plays_to_its_end() {
    let site = Site::start("play", quick()).await;
    let mut page = site
        .play("start=2026-12-10T08:00:05&end=2026-12-10T08:00:20")
        .await;
    page.credit(1000.0).await;
    assert_eq!(page.finish().await, 1000);
    assert_eq!(
        page.notes,
        [
            json!({"type": "start", "time": "2026-12-10T08:00:05", "codec": "avc1.42C01E", "frame_rate": 15}),
            json!({"type": "end"}),
        ]
    );
    assert_eq!(page.samples, 15 * 15, "every frame arrives");
    site.all_closed().await;

    let times = decoded_times(std::mem::take(&mut page.video)).await;
    assert_eq!(times.len(), 15 * 15);
    for (n, ms) in (0u32..).zip(times) {
        let want = n * 1000 / 15;
        assert!(
            ms.abs_diff(want) <= 2,
            "frame {n} is at {ms} ms, not {want}"
        );
    }
}

/// Video stops when credit runs out and carries on, complete, when more is granted.
/// The DVR's connection is let go meanwhile.
#[tokio::test]
async fn a_paused_viewer_resumes_without_a_gap() {
    let timing = Timing {
        release: Duration::from_millis(100),
        ..quick()
    };
    let site = Site::start("pause", timing).await;
    let mut page = site.play(FIRST).await;
    page.drain().await;
    let before = page.samples;
    assert!((9 * 15..=10 * 15).contains(&before), "{before} samples");
    site.all_closed().await;

    page.credit(12.0).await;
    page.drain().await;
    let more = page.samples - before;
    assert!((15..=3 * 15).contains(&more), "{more} more samples");

    page.credit(1000.0).await;
    assert_eq!(page.finish().await, 1000);
    assert_eq!(page.samples, 20 * 15, "no frame is lost or repeated");
}

/// A pause that has let go of the DVR also lets go of its place, so others can play.
/// Resuming needs a place again, and says so if there is none.
#[tokio::test]
async fn a_long_pause_gives_its_place_to_others() {
    let timing = Timing {
        release: Duration::from_millis(100),
        ..quick()
    };
    let site = Site::start("place", timing).await;
    let mut paused = [site.play(FIRST).await, site.play(FIRST).await];
    for page in &mut paused {
        page.drain().await;
    }
    site.all_closed().await;

    // Both places are free, and one of these keeps playing.
    make_huge(&site);
    let mut others = [site.play(HUGE).await, site.play(HUGE).await];
    for page in &mut others {
        page.credit(1e9).await;
        page.next(Duration::from_secs(5)).await;
        assert_eq!(page.notes[0]["type"], "start");
    }
    let [mut first, mut second] = paused;
    first.credit(1000.0).await;
    let reading = async {
        for page in &mut others {
            for _ in 0..20 {
                page.next(Duration::from_secs(5)).await;
            }
        }
    };
    let (code, ()) = tokio::join!(first.finish(), reading);
    assert_eq!(code, 4002);
    let last = first.notes.last().unwrap();
    assert_eq!(*last, json!({"type": "error", "code": "busy"}));

    drop(others);
    second.credit(1000.0).await;
    assert_eq!(second.finish().await, 1000);
}

#[tokio::test]
async fn a_viewer_paused_for_too_long_is_closed() {
    let timing = Timing {
        release: Duration::from_millis(50),
        paused: Duration::from_millis(50),
        ..quick()
    };
    let site = Site::start("forgotten", timing).await;
    let mut page = site.play(FIRST).await;
    assert_eq!(page.finish().await, 4002);
    let last = page.notes.last().unwrap();
    assert_eq!(*last, json!({"type": "error", "code": "paused"}));
}

/// A long recording with 3 MB in every second of video: 1.8 GB in all.
fn make_huge(site: &Site) {
    site.fake.set(|s| {
        s.padding = 200_000;
        let (start, end) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:10:00"));
        s.recordings = vec![(1, start, end)];
    });
}

const HUGE: &str = "start=2026-12-10T08:00:00&end=2026-12-10T08:10:00";

/// Waits for the DVR to stop sending, and returns how much it sent.
async fn settled(site: &Site) -> u64 {
    let mut sent = 0;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = site.fake.video_bytes.load(SeqCst);
        if now == sent && now > 0 {
            return sent;
        }
        sent = now;
    }
    panic!("the DVR was never made to wait; it sent {sent} bytes");
}

#[tokio::test]
async fn a_viewer_out_of_credit_costs_no_memory() {
    let site = Site::start("credit", quick()).await;
    make_huge(&site);
    let mut page = site.play(HUGE).await;
    page.drain().await;
    let sent = settled(&site).await;
    let held = sent - page.bytes as u64;
    // What lies between the DVR and the page: a frame, ffmpeg's current fragment
    // and the operating system's buffers.
    assert!(held < 20_000_000, "{held} bytes are held somewhere");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(site.fake.video_bytes.load(SeqCst), sent, "and it stays so");
    drop(page);
    site.all_closed().await;
}

/// Granting credit without reading must not make the server hold the video either.
#[tokio::test]
async fn a_viewer_that_stops_reading_is_dropped() {
    let site = Site::start("stuck", quick()).await;
    make_huge(&site);
    let mut page = site.play(HUGE).await;
    page.credit(1e9).await;
    let started = Instant::now();
    site.all_closed_after_playing().await;
    assert!(started.elapsed() < Duration::from_secs(20));
    let sent = site.fake.video_bytes.load(SeqCst);
    assert!(sent < 60_000_000, "{sent} bytes were read for nobody");
    drop(page);
}

impl Site {
    async fn all_closed_after_playing(&self) {
        let open = || self.fake.playbacks.load(SeqCst);
        eventually("the playback opened", || open() > 0).await;
        for _ in 0..4 {
            if open() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        self.all_closed().await;
    }
}

#[tokio::test]
async fn leaving_or_signing_out_closes_everything() {
    let site = Site::start("leave", quick()).await;
    make_huge(&site);
    let playing = || site.fake.playbacks.load(SeqCst);

    let mut page = site.play(HUGE).await;
    page.next(Duration::from_secs(5)).await;
    assert_eq!(playing(), 1);
    page.socket.close(None).await.unwrap();
    site.all_closed().await;

    // Without a goodbye, as when a phone loses its connection.
    let mut page = site.play(HUGE).await;
    page.next(Duration::from_secs(5)).await;
    assert_eq!(playing(), 1);
    drop(page);
    site.all_closed().await;

    // Both while video flows and while the viewer is paused.
    for paused in [false, true] {
        site.state.devices.add(TOKEN, "test".into(), false);
        let mut page = site.play(HUGE).await;
        if paused {
            page.drain().await;
        } else {
            page.next(Duration::from_secs(5)).await;
        }
        assert_eq!(playing(), 1);
        site.state.devices.remove_token(TOKEN);
        assert_eq!(page.finish().await, 4001, "paused: {paused}");
        site.all_closed().await;
    }
}

#[tokio::test]
async fn two_viewers_at_once_and_no_more() {
    let site = Site::start("limit", quick()).await;
    make_huge(&site);
    let mut pages = Vec::new();
    for _ in 0..2 {
        let mut page = site.play(HUGE).await;
        page.next(Duration::from_secs(5)).await;
        pages.push(page);
    }
    let mut third = site.play(HUGE).await;
    assert_eq!(third.finish().await, 4002);
    assert_eq!(third.notes, [json!({"type": "error", "code": "busy"})]);
    // A seek closes one playback just before opening the next.
    drop(pages.pop());
    let mut next = site.play(HUGE).await;
    next.next(Duration::from_secs(5)).await;
    assert_eq!(next.notes[0]["type"], "start");
}

/// The DVR goes on past the end, sends nothing that can be shown, or sends it a byte at
/// a time. Each ends by itself, and gives the DVR back.
#[tokio::test]
async fn no_playback_goes_on_for_ever() {
    for (name, video, code) in [
        ("endless", Video::Endless, 1000),
        ("frozen", Video::Frozen, 4002),
        ("nokey", Video::NoKeyframe, 4002),
        ("trickle", Video::Trickle(0), 4002),
        ("trickle-later", Video::Trickle(45), 4002),
    ] {
        let site = Site::start(&format!("for-ever-{name}"), quick()).await;
        site.fake.set(|s| s.video = video);
        let mut page = site.play(FIRST).await;
        page.credit(1e6).await;
        let ended = tokio::time::timeout(Duration::from_secs(20), page.finish());
        assert_eq!(ended.await.expect(name), code, "{name}");
        let most = (20 + 3) * 15;
        assert!(code != 1000 || (20 * 15..=most).contains(&page.samples));
        site.all_closed().await;
    }
}

#[tokio::test]
async fn failures_are_explained() {
    let site = Site::start("fail", quick()).await;
    for (video, range, code) in [
        (
            Video::Normal,
            "start=2026-12-11T08:00:00&end=2026-12-11T08:01:00",
            "empty",
        ),
        (Video::Refuse(9), FIRST, "failed"),
        (Video::StallAfter(0), FIRST, "lost"),
        (Video::HugeFrame, FIRST, "failed"),
    ] {
        site.fake.set(|s| s.video = video);
        let mut page = site.play(range).await;
        assert_eq!(page.finish().await, 4002, "{video:?}");
        let want = [json!({"type": "error", "code": code})];
        assert_eq!(page.notes, want, "{video:?}");
        site.all_closed().await;
    }

    site.fake.set(|s| s.video = Video::Normal);
    let mut page = site.play(FIRST).await;
    page.socket.send(Message::text("reboot")).await.unwrap();
    assert_eq!(page.finish().await, 4002);
    let last = page.notes.last().unwrap();
    assert_eq!(*last, json!({"type": "error", "code": "bad_request"}));
}

#[tokio::test]
async fn a_dropped_dvr_connection_is_picked_up_again() {
    let site = Site::start("drop", quick()).await;
    // The second leaves off just after a whole second but before that second's
    // keyframe, where reopening at the whole second would lose a frame.
    for frames in [100, 149] {
        site.fake.set(|s| s.video = Video::DropAt(frames));
        let mut page = site.play(FIRST).await;
        page.credit(1000.0).await;
        assert_eq!(page.finish().await, 1000);
        assert_eq!(page.samples, 20 * 15, "after {frames} frames");
        assert_eq!(page.notes.len(), 2, "no break: {:?}", page.notes);
    }
}

/// A fake DVR to point a real server or container at. Runs until stopped.
#[tokio::test]
#[ignore = "runs until stopped"]
async fn fake_dvr_server() {
    let fake = Fake::start_on("127.0.0.1:19000").await;
    let end = at("2026-12-10T08:10:00");
    fake.set(|s| {
        s.recordings.push((1, at("2026-12-10T08:00:00"), end));
        s.recordings.remove(0);
        s.padding = 200_000;
    });
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let count = |n: &std::sync::atomic::AtomicUsize| n.load(SeqCst);
        println!(
            "connections {} playbacks {} video MB {}",
            count(&fake.connections),
            count(&fake.playbacks),
            fake.video_bytes.load(SeqCst) >> 20
        );
    }
}

/// The real routes in front of the real DVR.
async fn live_site() -> Site {
    let (dvr, cameras) = crate::dvr::live::real();
    let mut site = Site::start("live", quick()).await;
    let mut cfg = Config::from_lookup(|_| None);
    cfg.cameras.clone_from(&cameras);
    site.state.cfg = Arc::new(cfg);
    site.state.recordings = crate::recordings::Recordings::new(dvr, &cameras);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    site.host = listener.local_addr().unwrap().to_string();
    let app = router(site.state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    site
}

/// Where the time goes before a recording starts. Logs in once, then opens six.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_startup() {
    let site = live_site().await;
    let origin = format!("https://{}", site.host);
    let begun = Instant::now();
    let mut day = time::OffsetDateTime::now_utc().date();
    let mut ranges = Vec::new();
    while ranges.len() < 6 {
        let date = crate::dvr::clock::format_date(day);
        let list = site.json(&format!("/api/recordings?date={date}")).await;
        for camera in list["cameras"].as_array().unwrap() {
            for r in camera["recordings"].as_array().unwrap().iter().take(2) {
                let (start, end) = (r["start"].as_str().unwrap(), r["end"].as_str().unwrap());
                ranges.push(format!("{}?start={start}&end={end}", camera["id"]));
            }
        }
        day = day.previous_day().unwrap();
    }
    println!(
        "logged in and listed after {} ms",
        begun.elapsed().as_millis()
    );
    for busy in [false, true] {
        let mut all = Vec::new();
        for (n, range) in ranges[..6].iter().enumerate() {
            if busy {
                // As when someone opens the calendar and quickly picks a recording.
                let month = format!("/api/recordings/days?month=20{}-0{}", 20 + n, n + 1);
                site.json(&month).await;
            }
            let started = Instant::now();
            let path = format!("/ws/playback/{range}");
            let mut page = site.connect(&path, TOKEN, &origin).await.unwrap();
            while page.samples == 0 {
                page.next(Duration::from_secs(10)).await.expect("video");
            }
            all.push(started.elapsed().as_millis());
            drop(page);
            site_settles().await;
        }
        all.sort_unstable();
        println!("calendar loading: {busy}; first video, in ms: {all:?}");
    }
}

/// Whether the length of a recording, or the calendar loading just before, delays the
/// first video. The log line of each playback says where its time went.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_start_times() {
    let site = live_site().await;
    let origin = format!("https://{}", site.host);
    let today = time::OffsetDateTime::now_utc().date();
    let mut found: Vec<(i64, u32, String, String, i64)> = Vec::new();
    for back in [0, 1, 2, 7, 14, 21, 28, 35, 42] {
        let date = crate::dvr::clock::format_date(today - time::Duration::days(back));
        let list = site.json(&format!("/api/recordings?date={date}")).await;
        for camera in list["cameras"].as_array().unwrap() {
            assert_ne!(camera["error"], "login_refused");
            let id = u32::try_from(camera["id"].as_u64().unwrap()).unwrap();
            for r in camera["recordings"].as_array().into_iter().flatten() {
                let (from, to) = (r["start"].as_str().unwrap(), r["end"].as_str().unwrap());
                let length = crate::dvr::clock::parse_time(to).unwrap()
                    - crate::dvr::clock::parse_time(from).unwrap();
                found.push((back, id, from.into(), to.into(), length.whole_seconds()));
            }
        }
    }
    found.sort_by_key(|r| r.4);
    // The longest and a short one of each age.
    let pick = |new: bool, long: bool| {
        let mut list: Vec<_> = found.iter().filter(|r| (r.0 < 3) == new).collect();
        if long {
            list.reverse();
        } else {
            list.retain(|r| r.4 >= 5);
        }
        list.into_iter().take(4).cloned().collect::<Vec<_>>()
    };
    let groups = [
        ("new, long", pick(true, true)),
        ("new, short", pick(true, false)),
        ("old, long", pick(false, true)),
        ("old, short", pick(false, false)),
    ];
    let mut month = today;
    for calendar in [true, false] {
        for (kind, list) in &groups {
            for (back, id, from, to, length) in list {
                if calendar {
                    // A month that was not asked for before, to its end, as a person sees it.
                    month = month.replace_day(1).unwrap().previous_day().unwrap();
                    let text = crate::dvr::clock::format_month(month);
                    let path = format!("/api/recordings/days?month={text}");
                    while site.json(&path).await["pending"] == true {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
                let begun = Instant::now();
                let path = format!("/ws/playback/{id}?start={from}&end={to}");
                let mut page = site.connect(&path, TOKEN, &origin).await.unwrap();
                while page.samples == 0 {
                    page.next(Duration::from_secs(15)).await.expect("video");
                }
                println!(
                    "RESULT {kind} ({length} s, {back} days ago), after a calendar: {calendar}: {} ms",
                    begun.elapsed().as_millis()
                );
                drop(page);
                site_settles().await;
            }
        }
    }
}

/// Whether saving would call real recordings incomplete. Reads the longest, the shortest
/// and a middling one of each camera in the last week to the end, as a save does, and keeps
/// nothing.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_gaps() {
    use crate::saves::Gaps;
    use crate::source::{Place, Source};
    let (dvr, cameras) = crate::dvr::live::real();
    let today = time::OffsetDateTime::now_utc().date();
    for (n, cam) in cameras.into_iter().enumerate() {
        let channel = crate::dvr::Channel::of_camera(cam).unwrap();
        let mut found = Vec::new();
        for back in 1..8 {
            let day = today - time::Duration::days(back);
            found.extend(dvr.search(channel, day).await.expect("a search"));
        }
        found.sort_by_key(|r| r.end - r.start);
        found.retain(|r| r.end - r.start >= time::Duration::seconds(3));
        let picks = [0, found.len() / 2, found.len().saturating_sub(1)];
        for r in picks.iter().filter_map(|&n| found.get(n)) {
            let mut source = Source::new(dvr.clone(), Place::Save, channel, r.start, r.end);
            let (mut gaps, mut frames, mut counted, mut widest) = (Gaps::default(), 0, 0, 0);
            while let Some(frame) = source.frame().await.expect("video") {
                let last = gaps.reached.unwrap_or(frame.time);
                widest = widest.max(frame.time.saturating_sub(last) / 1000);
                counted += u32::from(gaps.next(frame.time, &[]).is_err());
                frames += 1;
            }
            println!(
                "RESULT camera number {n}, {} s: {frames} frames, widest gap {widest} ms, {} ms missing, {counted} breaks",
                (r.end - r.start).whole_seconds(),
                gaps.missing()
            );
            drop(source);
            site_settles().await;
        }
    }
}

/// The DVR is given a moment between playbacks.
async fn site_settles() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// The whole path with the real DVR: search, playback, ffmpeg and socket. Reads
/// only, logs in once, and decodes the video in memory without keeping it.
#[tokio::test]
#[ignore = "needs the real DVR"]
async fn live_playback() {
    let site = live_site().await;

    // The previous month is over, so it is loaded completely.
    let started = Instant::now();
    let now = time::OffsetDateTime::now_utc().date();
    let last = now.replace_day(1).unwrap().previous_day().unwrap();
    let month = crate::dvr::clock::format_month(last);
    let path = format!("/api/recordings/days?month={month}");
    let mut reply = site.json(&path).await;
    while reply["pending"] == true {
        tokio::time::sleep(Duration::from_millis(200)).await;
        reply = site.json(&path).await;
    }
    let text = reply.to_string();
    let count = |state: &str| text.matches(&format!("\"{state}\"")).count();
    println!(
        "a month took {} ms: {} yes, {} no, {} unknown, error {}",
        started.elapsed().as_millis(),
        count("yes"),
        count("no"),
        count("unknown"),
        reply["error"]
    );

    let days = reply["days"].as_array().unwrap();
    let day = days
        .iter()
        .rev()
        .find(|d| d["cameras"].to_string().contains("yes"));
    let date = day.expect("a day with recordings")["date"]
        .as_str()
        .unwrap();
    let list = site.json(&format!("/api/recordings?date={date}")).await;
    let camera = list["cameras"].as_array().unwrap().iter();
    let camera = camera.max_by_key(|c| c["recordings"].as_array().map_or(0, Vec::len));
    let camera = camera.unwrap();
    let r = &camera["recordings"][0];
    let path = format!(
        "/ws/playback/{}?start={}&end={}",
        camera["id"],
        r["start"].as_str().unwrap(),
        r["end"].as_str().unwrap()
    );
    let origin = format!("https://{}", site.host);
    let started = Instant::now();
    let mut page = site.connect(&path, TOKEN, &origin).await.unwrap();
    while page.samples == 0 {
        page.next(Duration::from_secs(10)).await;
    }
    println!("first video after {} ms", started.elapsed().as_millis());
    page.credit(1e6).await;
    let code = page.finish().await;
    let notes: Vec<_> = page
        .notes
        .iter()
        .map(|n| (&n["type"], &n["codec"], &n["frame_rate"], &n["code"]))
        .collect();
    println!(
        "closed with {code} after {} ms: {} frames, {} KB, {notes:?}",
        started.elapsed().as_millis(),
        page.samples,
        page.bytes / 1024
    );
    let times = decoded_times(std::mem::take(&mut page.video)).await;
    let last = times.last().unwrap();
    println!(
        "{} frames decode without errors; the last is at {last} ms",
        times.len()
    );
    assert_eq!(times.len(), page.samples as usize);
}
