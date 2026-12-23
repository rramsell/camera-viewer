//! The server that the browser tests in `e2e/` start, one for each test: the real
//! site, with the fake DVR behind it and a synthetic clip in place of live video.
//!
//! It is told what to do by lines of JSON on its standard input, and answers each
//! with a line of JSON. It stops when its input closes.

use std::path::Path;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::config::Config;
use crate::dvr::clock::parse_date;
use crate::dvr::fake::{at, Fake, Search, Video, PASSWORD, USER};
use crate::dvr::Timing;
use crate::feed::Feeds;
use crate::uploader::fake::{self, FakeProton};
use crate::{router, serve, AppState};

const UI_PASSWORD: &str = "an-invented-password";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Command {
    /// Camera, start and end of each recording.
    recordings: Option<Vec<(u32, String, String)>>,
    /// `normal`, `slow`, `refuse` or `silent`.
    search: Option<String>,
    refused_days: Option<Vec<String>>,
    /// `normal`, `refuse`, `stall`, `stall_later`, `huge` or `gap`.
    video: Option<String>,
    login_ack: Option<u16>,
    /// Signs every device out.
    sign_out: bool,
    /// Takes all the places for viewers, or gives them back.
    busy: Option<bool>,
    /// How the next uploads go wrong, and whether Proton is signed out.
    uploads: Option<Vec<String>>,
    signed_out: Option<bool>,
    /// Makes every write to the data folder fail, as a full disk would.
    unwritable: bool,
    /// As if ten minutes had passed since the password was entered.
    forget_password: bool,
    /// Goes away, with every connection.
    stop: bool,
}

/// Splits an H.264 file into pictures, each starting with an access unit delimiter.
fn pictures(file: &Path) -> Vec<Vec<u8>> {
    let data = std::fs::read(file).expect("the media made by e2e/setup.mjs");
    // A start code may have three zeros or two, and the first has two.
    let marks: Vec<usize> = data
        .windows(4)
        .enumerate()
        .filter(|(_, w)| w[..3] == [0, 0, 1] && w[3] & 0x1F == 9)
        .map(|(at, _)| at - usize::from(at > 0 && data[at - 1] == 0))
        .collect();
    let ends = marks.iter().copied().skip(1).chain([data.len()]);
    let ranges = marks.iter().zip(ends);
    ranges.map(|(&from, to)| data[from..to].to_vec()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "started by the browser tests"]
async fn e2e_server() {
    let env = |key: &str| std::env::var(key).unwrap_or_else(|_| panic!("{key} is not set"));
    let media = env("E2E_MEDIA");
    let fake = Fake::start().await;
    let proton = FakeProton::start("e2e").await;
    let uploader = std::env::var("E2E_NO_UPLOADER").is_err();
    let dir = std::env::temp_dir().join(format!("cv-e2e-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("spool")).unwrap();
    let cfg = Arc::new(Config::from_lookup(|key| match key {
        "DVR_HOST" | "TLS_HOSTS" => Some("127.0.0.1".into()),
        "DVR_PORT" => Some(fake.port.to_string()),
        "DVR_USER" => Some(USER.into()),
        "DVR_PASS" => Some(PASSWORD.into()),
        "UI_PASSWORD" => Some(UI_PASSWORD.into()),
        "CAMERAS" => Some("1,2,3,4".into()),
        "NAMES" => Some(env("E2E_NAMES")),
        "PORT" => Some("0".into()),
        "DATA_DIR" => dir.to_str().map(Into::into),
        "UPLOADER" => Some(proton.host.clone()),
        "SPOOL_DIR" => dir.join("spool").to_str().map(Into::into),
        "UPLOADER_TOKEN" if uploader => Some(fake::TOKEN.into()),
        _ => None,
    }));

    let timing = Timing {
        login_spacing: Duration::from_millis(50),
        ..Timing::default()
    };
    let mut state = AppState::new(cfg.clone(), timing);
    let clips = media.clone();
    state.feeds = Feeds::with_input(
        cfg.clone(),
        Box::new(move |_, cam, _| {
            let clip = format!("{clips}/{cam}.mp4");
            let args = ["-re", "-stream_loop", "-1", "-i"];
            let mut args: Vec<String> = args.map(Into::into).to_vec();
            args.push(clip);
            args
        }),
    );
    let media = Path::new(&media);
    for cam in cfg.cameras.iter().copied() {
        let still = std::fs::read(media.join(format!("{cam}.jpg"))).unwrap();
        state.snapshots.put(cam, still);
        let pictures = pictures(&media.join(format!("{cam}.h264")));
        fake.set(|s| {
            s.recordings.clear();
            s.pictures.insert(cam, pictures);
        });
    }

    let handle = axum_server::Handle::new();
    tokio::spawn(state.saves.clone().run());
    let app = router(state.clone());
    let connections = state.connections.clone();
    let (server_cfg, server_handle) = (cfg.clone(), handle.clone());
    tokio::spawn(async move { serve(&server_cfg, app, connections, server_handle).await });
    let port = handle.listening().await.expect("the server starts").port();
    println!("{}", json!({"port": port, "password": UI_PASSWORD}));

    let mut places = Vec::new();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let c: Command = serde_json::from_str(&line).expect("a command");
        fake.set(|s| {
            if let Some(list) = &c.recordings {
                s.recordings = list.iter().map(|r| (r.0, at(&r.1), at(&r.2))).collect();
            }
            if let Some(days) = &c.refused_days {
                s.refused_days = days.iter().map(|d| parse_date(d).unwrap()).collect();
            }
            if let Some(ack) = c.login_ack {
                s.login_ack = ack;
            }
            match c.search.as_deref() {
                None => {}
                Some("normal") => s.search = Search::Normal,
                Some("slow") => s.search = Search::Slow(Duration::from_millis(400)),
                Some("refuse") => s.search = Search::Refuse(9),
                Some("silent") => s.search = Search::Silent,
                Some(other) => panic!("unknown search mode {other}"),
            }
            match c.video.as_deref() {
                None => {}
                Some("normal") => s.video = Video::Normal,
                Some("refuse") => s.video = Video::Refuse(9),
                Some("stall") => s.video = Video::StallAfter(0),
                Some("stall_later") => s.video = Video::StallAfter(60),
                Some("gap") => s.video = Video::Gap(5),
                Some("huge") => s.video = Video::HugeFrame,
                Some(other) => panic!("unknown video mode {other}"),
            }
        });
        if let Some(uploads) = &c.uploads {
            let uploads: Vec<_> = uploads.iter().map(String::as_str).collect();
            proton.uploads(&uploads);
        }
        if let Some(out) = c.signed_out {
            proton.set("signed_out", json!(out));
        }
        if c.unwritable {
            for file in ["devices", "cameras", "saves"] {
                std::fs::create_dir(dir.join(format!("{file}.json.tmp"))).unwrap();
            }
        }
        if c.forget_password {
            state.devices.forget_proofs();
        }
        if c.sign_out {
            state.devices.remove_others("");
        }
        match c.busy {
            Some(true) => {
                while let Ok(place) = state.recordings.dvr.viewer_slot().await {
                    places.push(place);
                }
            }
            Some(false) => places.clear(),
            None => {}
        }
        if c.stop {
            break;
        }
        let opened: Vec<_> = fake
            .opened
            .lock()
            .unwrap()
            .iter()
            .map(|(cam, t)| (*cam, crate::dvr::clock::format_time(*t)))
            .collect();
        println!(
            "{}",
            json!({"playbacks": fake.playbacks.load(SeqCst), "opened": opened, "files": proton.files()})
        );
    }
    handle.shutdown();
    state.devices.flush();
    state.saves.flush();
    state.names.flush();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fake DVR alone, for the test of the containers.
#[tokio::test]
#[ignore = "started by the test of the containers"]
async fn fake_dvr() {
    let fake = Fake::start_on("0.0.0.0:9000").await;
    // A long recording at the real DVR's rate, just under the largest part of a save.
    if std::env::var_os("FAKE_LONG").is_some() {
        fake.set(|s| {
            let (start, end) = (at("2026-12-10T11:00:00"), at("2026-12-10T11:08:20"));
            s.recordings.push((2, start, end));
            s.padding = 30_250;
        });
    }
    std::future::pending::<()>().await;
}
