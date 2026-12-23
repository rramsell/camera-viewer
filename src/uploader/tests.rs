//! The uploader over HTTP, with real ffmpeg and a fake Proton.

use std::time::Duration;

use bytes::Bytes;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::cli::Limits;
use super::fake::{FakeProton, TOKEN};
use super::framing::{ending, length};
use crate::dvr::fake::h264::picture;
use crate::dvr::tests::eventually;

const NAME: &str = "2026-12-10_08-00-00_Front-door_0a1b2c3d.mp4";

/// Enough of an MP4 for the fake to see what it is and count its pictures, in pieces.
fn video(frames: u64) -> Vec<u8> {
    let count = u32::try_from(frames).unwrap().to_be_bytes();
    let head = [
        &b"\0\0\0\x08ftypmoovstsz\0\0\0\0\0\0\0\0"[..],
        &count,
        b"mdat",
    ]
    .concat();
    let pictures = (0..frames).map(|n| Bytes::from(picture(n, 0)));
    let pieces = std::iter::once(Bytes::from(head)).chain(pictures);
    pieces.flat_map(|p| [length(&p), p].concat()).collect()
}

fn whole(name: &str) -> Vec<u8> {
    [video(30), ending(name).to_vec()].concat()
}

fn head(token: &str, request: &str, len: usize) -> String {
    format!("{request} HTTP/1.1\r\nHost: uploader\r\nAuthorization: Bearer {token}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
}

/// Sends a request and returns the status and the body.
async fn ask(proton: &FakeProton, token: &str, request: &str, body: &[u8]) -> (u16, Value) {
    let mut stream = TcpStream::connect(&proton.host).await.unwrap();
    let head = head(token, request, body.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    let _ = stream.write_all(body).await;
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text).await;
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let body = serde_json::from_str(body).unwrap_or(Value::Null);
    (head[9..12].parse().unwrap(), body)
}

async fn save(proton: &FakeProton, name: &str) -> Value {
    let (status, answer) = ask(proton, TOKEN, "POST /save", &whole(name)).await;
    assert_eq!(status, 200);
    proton.assert_clean().await;
    answer
}

#[tokio::test]
async fn a_file_is_uploaded_once_and_checked() {
    let proton = FakeProton::start("once").await;
    assert!(proton.spool_is_empty(), "emptied at the start");
    let answer = save(&proton, NAME).await;
    let files = proton.files();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0, NAME);
    assert_eq!(answer, json!({"saved": files[0].1}));
    assert_eq!(proton.count("create-folder"), 1);

    // Again: Proton already has it, and says so.
    assert_eq!(save(&proton, NAME).await, answer);
    assert_eq!(proton.files(), files);
    assert_eq!(proton.count("create-folder"), 1);
}

#[tokio::test]
async fn a_file_whose_first_piece_is_tiny_is_still_an_mp4() {
    let proton = FakeProton::start("tiny").await;
    let all = whole(NAME);
    let first = u32::from_be_bytes(all[..4].try_into().unwrap()) as usize;
    let (start, rest) = all[4..].split_at(first);
    for (n, at) in [1, 3, 4, 7, 8].into_iter().enumerate() {
        let name = format!("{n}_tiny.mp4");
        let pieces = [&start[..at], &start[at..]].map(Bytes::copy_from_slice);
        let mut body = pieces.map(|p| [length(&p), p].concat()).concat();
        body.extend(&rest[..rest.len() - NAME.len()]);
        body.extend(name.as_bytes());
        let (_, answer) = ask(&proton, TOKEN, "POST /save", &body).await;
        assert!(answer["saved"].is_u64(), "after {at} bytes: {answer}");
    }
    // Too little to be anything.
    let body = [&length(&Bytes::from("\0\0"))[..], b"\0\0", &ending(NAME)].concat();
    let (_, answer) = ask(&proton, TOKEN, "POST /save", &body).await;
    assert_eq!(answer, json!({"problem": "processing"}));
    proton.assert_clean().await;
}

#[tokio::test]
async fn every_failure_of_the_tool_has_its_name() {
    let proton = FakeProton::start("failures").await;
    for (behaviour, problem) in [
        ("full", "full"),
        ("rate_limited", "rate_limited"),
        ("network", "network"),
        ("unknown", "unknown"),
        ("killed", "unknown"),
        ("wrong_size", "mismatch"),
        ("signed_out", "signed_out"),
    ] {
        proton.uploads(&[behaviour]);
        let name = format!("1_{behaviour}.mp4");
        let answer = save(&proton, &name).await;
        assert_eq!(answer, json!({"problem": problem}), "{behaviour}");
    }
    let (_, status) = ask(&proton, TOKEN, "GET /status", b"").await;
    assert_eq!(status, json!({"proton": "signed_out"}));
    proton.set("signed_out", json!(false));
    let (_, status) = ask(&proton, TOKEN, "GET /status", b"").await;
    assert_eq!(status, json!({"proton": "connected"}), "noticed at once");
}

/// The tool only says "skipped" when another file has the name.
#[tokio::test]
async fn another_file_with_the_name_is_not_taken_for_ours() {
    let proton = FakeProton::start("other").await;
    proton.set("folder", json!(true));
    proton.set("files", json!({NAME: {"size": 5, "sha1": "other"}}));
    assert_eq!(save(&proton, NAME).await, json!({"problem": "mismatch"}));
    assert_eq!(proton.files(), [(NAME.to_string(), 5)], "left alone");
}

#[tokio::test]
async fn an_upload_that_finished_before_a_crash_is_found() {
    let proton = FakeProton::start("crash").await;
    proton.uploads(&["crash_after"]);
    assert_eq!(save(&proton, NAME).await, json!({"problem": "unknown"}));
    let files = proton.files();
    assert_eq!(save(&proton, NAME).await, json!({"saved": files[0].1}));
    assert_eq!(proton.files(), files);
}

#[tokio::test]
async fn a_tool_that_hangs_is_stopped() {
    let limits = Limits {
        command: Duration::from_secs(20),
        upload: Duration::from_millis(1500),
    };
    let proton = FakeProton::with_limits("hang", limits).await;
    proton.uploads(&["hang"]);
    assert_eq!(save(&proton, NAME).await, json!({"problem": "timeout"}));
}

/// The viewer cancels, or is killed, while the video arrives and while it is uploaded.
#[tokio::test]
async fn nothing_is_left_when_the_viewer_goes_away() {
    let proton = FakeProton::start("away").await;
    let all = whole(NAME);
    let half = &all[..all.len() / 2];
    for (body, uploading) in [(half, false), (&all[..], true)] {
        proton.uploads(&["hang"]);
        let mut stream = TcpStream::connect(&proton.host).await.unwrap();
        let head = head(TOKEN, "POST /save", all.len());
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        eventually("the file is being made", || !proton.spool_is_empty()).await;
        if uploading {
            let asked = || proton.state()["uploads"] == json!([]);
            eventually("the tool runs", asked).await;
        }
        drop(stream);
        proton.assert_clean().await;
        assert_eq!(proton.files(), []);
    }
    // And the next save has its turn.
    proton.uploads(&[]);
    assert!(save(&proton, NAME).await["saved"].is_u64());
}

#[tokio::test]
async fn video_that_was_cut_short_is_never_uploaded() {
    let proton = FakeProton::start("short").await;
    let answer = ask(&proton, TOKEN, "POST /save", &video(30)).await;
    assert_eq!(answer, (200, json!({"problem": "short"})));
    let hostile = [&video(3)[..], &ending("../../session/x.mp4")].concat();
    let answer = ask(&proton, TOKEN, "POST /save", &hostile).await;
    assert_eq!(answer.1, json!({"problem": "short"}));
    let junk = [
        &length(&Bytes::from(vec![9; 5000]))[..],
        &[9; 5000],
        &ending(NAME),
    ]
    .concat();
    let answer = ask(&proton, TOKEN, "POST /save", &junk).await;
    assert_eq!(answer.1, json!({"problem": "processing"}));
    assert_eq!(proton.count("upload"), 0);
    proton.assert_clean().await;
}

#[tokio::test]
async fn nothing_works_without_the_token() {
    let proton = FakeProton::start("token").await;
    let longer = format!("{TOKEN}x");
    for token in ["", "wrong", &TOKEN[1..], &longer] {
        for request in ["GET /status", "POST /save", "GET /", "GET /nowhere"] {
            let answer = ask(&proton, token, request, b"").await;
            assert_eq!(answer, (401, Value::Null), "{request}");
        }
    }
    assert_eq!(proton.state(), json!({}), "the tool was never run");
    for (request, status) in [("GET /nowhere", 404), ("GET /save", 405)] {
        assert_eq!(
            ask(&proton, TOKEN, request, b"").await.0,
            status,
            "{request}"
        );
    }
}
