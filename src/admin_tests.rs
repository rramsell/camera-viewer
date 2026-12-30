//! The Admin view's routes from outside, and the rules that hold for every route.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::dvr::fake::{quick, PASSWORD, USER};
use crate::feed::Feeds;
use crate::tests::{Site, FIRST, TOKEN};

const UI_PASSWORD: &str = "an-invented-password";

struct Admin {
    site: Site,
    own: String,
}

impl Admin {
    async fn new(name: &str) -> Self {
        let site = Site::start(name, quick()).await;
        let own = format!("https://{}", site.host);
        Admin { site, own }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let body = body.to_string();
        self.site.post(path, Some(TOKEN), &self.own, &body).await
    }

    async fn rename(&self, name: &str) -> (u16, Value) {
        self.post("/api/cameras/1/name", json!({ "name": name }))
            .await
    }

    async fn prove(&self, password: &str) -> (u16, Value) {
        self.post("/api/password", json!({ "password": password }))
            .await
    }
}

/// Every route there is, read from where they are made, so that none can be forgotten.
fn routes() -> Vec<(String, bool)> {
    let source = include_str!("main.rs");
    let router = &source[source.find("fn router(").unwrap()..source.find("async fn main").unwrap()];
    let routes = router.split(".route(").skip(1).map(|text| {
        let path = text.split('"').nth(1).unwrap();
        let id = if path.starts_with("/api/saves") {
            "00000000"
        } else {
            "1"
        };
        let path = path.replace("{id}", id).replace("{cam}", "1");
        let path = path.replace("{version}", "x").replace("{file}", "app.js");
        (path, text.contains("post("))
    });
    routes.collect()
}

#[tokio::test]
async fn every_route_there_is_needs_a_sign_in_and_this_origin() {
    // What a page needs before anyone has signed in. None of it says anything private.
    const PUBLIC: [&str; 8] = [
        "/static/x/app.js",
        "/login",
        "/manifest.webmanifest",
        "/icon.svg",
        "/icon-192.png",
        "/icon-512.png",
        "/apple-touch-icon.png",
        "/healthz",
    ];
    let a = Admin::new("routes").await;
    let all = routes();
    assert!(all.len() > 20, "{all:?}");
    for (path, posts) in &all {
        for token in [None, Some("wrong")] {
            let (status, head, _) = a.site.get(path, token).await;
            let refused = match status {
                401 | 405 => true,
                303 | 307 => head.contains("location: /login") || path == "/devices",
                // A WebSocket asks for more before it looks at the sign-in.
                400 | 426 => path.starts_with("/ws/"),
                _ => false,
            };
            assert!(
                refused || PUBLIC.contains(&path.as_str()),
                "GET {path}: {status}"
            );
            if !posts {
                continue;
            }
            if !path.starts_with("/api/") {
                let status = a
                    .site
                    .post_form(path, token.unwrap_or("none"), &a.own, "")
                    .await;
                let harmless = path == "/login" || path == "/logout";
                assert!(
                    harmless || [401, 303].contains(&status),
                    "POST {path}: {status}"
                );
                continue;
            }
            let answer = a.site.post(path, token, &a.own, "{}").await;
            assert_eq!(answer, (401, Value::Null), "POST {path}");
        }
        if *posts {
            for origin in ["https://other.example", "null"] {
                let (status, _) = a.site.post(path, Some(TOKEN), origin, "{}").await;
                assert_eq!(status, 403, "POST {path} from {origin}");
            }
        }
    }
    assert_eq!(a.site.fake.connections.load(SeqCst), 0, "DVR untouched");
}

#[tokio::test]
async fn looking_at_health_starts_nothing() {
    let started = Arc::new(AtomicUsize::new(0));
    let count = started.clone();
    let site = Site::start_with("health", quick(), None, |state| {
        // Fails at once, with an error that has the whole address in it.
        let input = move |cfg: &_, cam, quality| {
            count.fetch_add(1, SeqCst);
            let url = crate::stream::rtsp_url(cfg, cam, quality);
            vec!["-i".to_string(), format!("nothing/{url}")]
        };
        state.feeds = Feeds::with_input(state.cfg.clone(), Box::new(input));
    })
    .await;
    let mut health = Value::Null;
    for _ in 0..20 {
        health = site.json("/api/health").await;
    }
    assert_eq!(site.fake.connections.load(SeqCst), 0, "DVR untouched");
    assert_eq!(started.load(SeqCst), 0, "no stream");
    assert_eq!(health["recorder"]["live"]["state"], "unknown");
    assert_eq!(health["recorder"]["recordings"]["state"], "unknown");
    assert_eq!(health["recorder"]["playing"], 0);
    assert_eq!(health["cameras"][0]["state"], "unknown");
    assert_eq!(health["cameras"][1]["name"], "../../--help; rm -rf $HOME");
    assert_eq!(health["saves"]["proton"], "not_set_up");
    assert_eq!(health["saves"]["waiting"], 0);
    assert_eq!(health["saves"]["oldest_ago"], Value::Null);

    // Asking to restart what is not running starts nothing either.
    let own = format!("https://{}", site.host);
    let restart = |id: u32| format!("/api/cameras/{id}/restart");
    let answer = site.post(&restart(1), Some(TOKEN), &own, "").await;
    assert_eq!(answer, (200, json!({"restarted": 0})));
    assert_eq!(site.post(&restart(7), Some(TOKEN), &own, "").await.0, 404);
    assert_eq!(started.load(SeqCst), 0);

    // A stream that fails says so, without the login.
    let mut sub = site
        .state
        .feeds
        .join(1, crate::config::Quality::Sub, "a")
        .unwrap();
    assert!(sub.rx.recv().await.is_err());
    drop(sub);
    let health = site.json("/api/health").await;
    assert_eq!(health["cameras"][0]["state"], "trouble", "{health}");
    assert_eq!(health["recorder"]["live"]["state"], "trouble");
    assert_eq!(health["cameras"][1]["state"], "unknown");
    let text = health.to_string();
    for secret in [USER, PASSWORD, TOKEN, UI_PASSWORD] {
        assert!(!text.contains(&format!("\"{secret}")) && !text.contains(&format!("{secret}@")));
    }
    assert!(!text.contains(PASSWORD));
    let trouble = health["cameras"][0]["trouble"].as_str().unwrap();
    assert!(trouble.contains("***"), "{trouble}");
}

#[tokio::test]
async fn health_follows_the_recorder_without_logging_in() {
    let a = Admin::new("health-dvr").await;
    let recordings = async || a.site.json("/api/health").await["recorder"]["recordings"].clone();
    a.site.json("/api/recordings?date=2026-12-10").await;
    let now = recordings().await;
    assert_eq!(
        (&now["state"], &now["error"]),
        (&json!("connected"), &Value::Null)
    );

    let b = Admin::new("health-refused").await;
    b.site.fake.set(|s| s.login_ack = 12);
    b.site.json("/api/recordings?date=2026-12-10").await;
    let logins = b.site.fake.count(0x1F);
    let mut now = Value::Null;
    for _ in 0..20 {
        now = b.site.json("/api/health").await["recorder"]["recordings"].clone();
    }
    assert_eq!(now["state"], "trouble");
    assert_eq!(now["error"], "login_refused");
    assert!(now["retry_in"].as_u64().unwrap() > 50);
    assert!(now["detail"].as_str().unwrap().contains("wrong password"));
    assert_eq!(
        b.site.fake.count(0x1F),
        logins,
        "no login is tried for this"
    );
}

#[tokio::test]
async fn changes_need_the_password_again_after_a_while() {
    let a = Admin::new("proof").await;
    let devices = &a.site.state.devices;
    devices.add("other-token", "other".into(), false);
    let other = a.site.json("/api/devices").await;
    let other = other.as_array().unwrap().iter().find(|d| d["me"] == false);
    let remove = format!("id={}", other.unwrap()["id"].as_str().unwrap());

    // Just signed in, so it is not asked for again.
    assert_eq!(
        a.rename("Porch").await,
        (200, json!({"id": 1, "name": "Porch"}))
    );

    devices.forget_proofs();
    let needed = (403, json!({"error": "password_needed"}));
    assert_eq!(a.rename("Yard").await, needed);
    let answer = a.site.post_form("/devices", TOKEN, &a.own, &remove).await;
    assert_eq!(answer, 403);
    assert_eq!(
        a.site
            .post_form("/devices", TOKEN, &a.own, "others=1")
            .await,
        403
    );
    assert!(devices.check("other-token").is_some());
    assert_eq!(
        a.site.json("/api/health").await["cameras"][0]["name"],
        "Porch"
    );

    let wrong = (403, json!({"error": "wrong_password"}));
    assert_eq!(a.prove("wrong").await, wrong);
    assert_eq!(a.rename("Yard").await, needed);
    assert_eq!(a.prove(UI_PASSWORD).await.0, 204);
    assert_eq!(a.rename("Yard").await.0, 200);
    // That was for this device only.
    let body = json!({"name": "x"}).to_string();
    let theirs = a
        .site
        .post("/api/cameras/1/name", Some("other-token"), &a.own, &body)
        .await;
    assert_eq!(theirs, needed);
    assert_eq!(
        a.site.post_form("/devices", TOKEN, &a.own, &remove).await,
        303
    );
    assert!(devices.check("other-token").is_none());
}

#[tokio::test]
async fn others_guessing_never_keeps_the_owner_from_removing_a_lost_phone() {
    let a = Admin::new("guess").await;
    let devices = &a.site.state.devices;
    devices.add("lost-phone", "lost".into(), true);
    devices.forget_proofs();
    let list = a.site.json("/api/devices").await;
    let lost = list.as_array().unwrap().iter().find(|d| d["me"] == false);
    let remove = format!("id={}", lost.unwrap()["id"].as_str().unwrap());

    // Someone on the network guesses at the sign-in page until it takes no more, and
    // whoever has the phone guesses there.
    for n in 0..12 {
        let status = a.site.post_form("/login", "none", &a.own, "password=x");
        assert_eq!(status.await, if n < 10 { 401 } else { 429 });
    }
    let theirs = async |password: &str| {
        let body = json!({ "password": password }).to_string();
        let path = "/api/password";
        a.site.post(path, Some("lost-phone"), &a.own, &body).await
    };
    let wait = (429, json!({"error": "wait"}));
    for n in 0..12 {
        let answer = theirs("wrong").await;
        assert_eq!(answer.0, if n < 10 { 403 } else { 429 });
    }
    assert_eq!(theirs(UI_PASSWORD).await, wait, "the right one waits too");

    assert_eq!(a.prove(UI_PASSWORD).await.0, 204);
    let answer = a.site.post_form("/devices", TOKEN, &a.own, &remove).await;
    assert_eq!(answer, 303);
    assert!(devices.check("lost-phone").is_none());

    // New sign-ins have to wait, but signing out never does.
    let sign_in = format!("password={UI_PASSWORD}");
    let status = a.site.post_form("/login", "none", &a.own, &sign_in).await;
    assert_eq!(status, 429);
    assert_eq!(a.site.post_form("/logout", TOKEN, &a.own, "").await, 303);
    assert_eq!(a.site.get("/api/health", Some(TOKEN)).await.0, 401);
}

/// Keeps a file in the data folder from being written, as a full or broken disk would.
fn break_file(a: &Admin, name: &str) {
    std::fs::create_dir(a.site.dir.join(format!("{name}.tmp"))).unwrap();
}

#[tokio::test]
async fn a_change_that_is_not_on_disk_is_not_called_done() {
    let a = Admin::new("unsaved").await;
    let devices = &a.site.state.devices;
    for token in ["one", "two", "three"] {
        devices.add(token, token.into(), true);
    }
    devices.flush();
    break_file(&a, "devices.json");
    break_file(&a, "cameras.json");
    let unsaved = (500, json!({"error": "not_saved"}));

    let list = a.site.json("/api/devices").await;
    let one = list
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["label"] == "one");
    let form = format!("id={}", one.unwrap()["id"].as_str().unwrap());
    let status = a.site.post_form("/devices", TOKEN, &a.own, &form).await;
    assert_eq!(status, 500);
    assert!(devices.check("one").is_none(), "signed out all the same");
    let (_, head, _) = a.site.send_form("/logout", "two", &a.own, "").await;
    assert!(head.contains("location: /login?unsaved"), "{head}");
    assert!(devices.check("two").is_none());
    let status = a
        .site
        .post_form("/devices", TOKEN, &a.own, "others=1")
        .await;
    assert_eq!(status, 500);
    assert!(devices.check("three").is_none());
    assert_eq!(a.rename("Porch").await, unsaved);
    assert_eq!(a.site.state.names.get(1), "Porch");

    // Once there is room again it is done, and so is what failed before.
    for name in ["devices.json", "cameras.json"] {
        std::fs::remove_dir(a.site.dir.join(format!("{name}.tmp"))).unwrap();
    }
    let status = a
        .site
        .post_form("/devices", TOKEN, &a.own, "others=1")
        .await;
    assert_eq!(status, 303);
    let text = std::fs::read_to_string(a.site.dir.join("devices.json")).unwrap();
    assert!(!text.contains("\"one\"") && !text.contains("\"three\""));
    assert_eq!(a.rename("Porch").await.0, 200);
}

/// Sends the start of a body and no more, and says what came back and after how long.
async fn trickle(a: &Admin, path: &str, token: &str) -> (String, Duration) {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nCookie: __Host-session={token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 100\r\n\r\n",
        a.site.host, a.own
    );
    let started = std::time::Instant::now();
    let mut stream = TcpStream::connect(&a.site.host).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let mut read = Box::pin(async {
        let (mut from, mut to) = stream.split();
        let write = async {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = to.write_all(b"a").await;
            }
        };
        tokio::select! {
            _ = from.read_to_string(&mut answer) => {}
            () = write => {}
        }
    });
    let _ = tokio::time::timeout(Duration::from_secs(3), &mut read).await;
    drop(read);
    (answer, started.elapsed())
}

#[tokio::test]
async fn a_stranger_cannot_hold_a_connection_with_a_slow_body() {
    let a = Admin::new("trickle").await;
    for path in ["/login", "/devices", "/log", "/api/password"] {
        let (answer, took) = trickle(&a, path, "nobody").await;
        assert!(!answer.is_empty(), "{path}: held for {took:?}");
        assert!(
            took < Duration::from_secs(2),
            "{path}: closed after {took:?}"
        );
    }
    let (answer, _) = trickle(&a, "/log", TOKEN).await;
    assert_eq!(answer, "", "someone signed in has longer");
}

/// One request on a connection that is already open, and its answer without the body.
async fn next_answer(stream: &mut TcpStream, token: &str) -> String {
    let head =
        format!("HEAD /healthz HTTP/1.1\r\nHost: x\r\nCookie: __Host-session={token}\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let mut answer = Vec::new();
    while !answer.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => answer.push(byte),
            Err(_) => break,
        }
    }
    String::from_utf8(answer).unwrap().to_lowercase()
}

#[tokio::test]
async fn strangers_cannot_hold_every_connection() {
    let a = Admin::new("crowd").await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let app = crate::router(a.site.state.clone());
    let limited = crate::tls::Limited(a.site.state.connections.clone());
    let server = axum_server::from_tcp(listener).unwrap().acceptor(limited);
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(server.serve(service));

    // As Tailscale Serve does it, several people one after another on one connection.
    let mut shared = TcpStream::connect(address).await.unwrap();
    for _ in 0..3 {
        let answer = next_answer(&mut shared, TOKEN).await;
        assert!(answer.starts_with("http/1.1 200") && !answer.contains("close"));
    }
    let answer = next_answer(&mut shared, "nobody").await;
    assert!(answer.starts_with("http/1.1 200") && answer.contains("connection: close"));
    let end = tokio::time::timeout(Duration::from_secs(2), shared.read_u8()).await;
    assert!(end.expect("closed after the answer").is_err());

    let mut device = TcpStream::connect(address).await.unwrap();
    assert!(next_answer(&mut device, TOKEN).await.contains("200"));
    let mut crowd = Vec::new();
    for _ in 0..300 {
        crowd.push(TcpStream::connect(address).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = next_answer(&mut device, TOKEN).await;
    assert!(answer.contains("200"), "an open connection stays: {answer}");
    let mut new = TcpStream::connect(address).await.unwrap();
    let answer = next_answer(&mut new, TOKEN).await;
    assert!(answer.contains("200"), "and a new one gets in: {answer}");
}

#[tokio::test]
async fn names_are_checked_and_shown_at_once() {
    let a = Admin::new("names").await;
    let long = "x".repeat(41);
    for bad in [long.as_str(), "a\nb", "a\u{202e}b"] {
        assert_eq!(a.rename(bad).await, (400, json!({"error": "bad_name"})));
    }
    for body in [json!({}), json!({"name": 1}), json!({"name": "x", "id": 2})] {
        assert_eq!(a.post("/api/cameras/1/name", body).await.0, 400);
    }
    assert_eq!(
        a.post("/api/cameras/9/name", json!({"name": "x"})).await.0,
        404
    );

    let (status, _) = a.rename(&"x".repeat(5000)).await;
    assert_eq!(status, 400, "a body past the limit is not read");
    let big = format!("password={UI_PASSWORD}&next={}", "x".repeat(5000));
    for path in ["/login", "/devices", "/log"] {
        let status = a.site.post_form(path, TOKEN, &a.own, &big).await;
        assert_eq!(status, 413, "{path}, although the password is right");
    }

    let hostile = "</script><img src=x onerror=1>";
    assert_eq!(a.rename(hostile).await.1["name"], hostile);
    let (_, _, page) = a.site.get("/", Some(TOKEN)).await;
    assert!(!page.contains(hostile) && page.contains("\\u003cimg src=x onerror=1\\u003e"));
    // Nothing goes back to the name from `.env`.
    assert_eq!(a.rename(" ").await.1["name"], "Front door");
    let mut page = a.site.play(FIRST).await;
    page.credit(1000.0).await;
    assert_eq!(page.finish().await, 1000);
}
