use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use crate::config::{Config, Quality};
use crate::devices::id_of;
use crate::pages::one_line;
use crate::{auth, AppState};

/// Skips ffmpeg's multi-second stream analysis so video starts sooner.
pub const FAST_PROBE: [&str; 4] = ["-probesize", "32768", "-analyzeduration", "0"];

/// RTSP over TCP, giving up if the DVR sends nothing for 10 s (in microseconds).
pub const RTSP_INPUT: [&str; 4] = ["-rtsp_transport", "tcp", "-timeout", "10000000"];

/// A viewer whose browser accepts no data for this long has gone away, even if
/// its TCP connection has not closed yet.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

/// Tells the page its sign-in ended, so it shows the sign-in page instead of retrying.
pub const CLOSE_SIGNED_OUT: u16 = 4001;

pub fn rtsp_url(cfg: &Config, cam: u32, quality: Quality) -> String {
    format!(
        "rtsp://{}:{}@{}:554/ch{:02}/{}",
        percent_encode(&cfg.dvr_user),
        percent_encode(&cfg.dvr_pass),
        cfg.dvr_host,
        cam,
        quality.path_index()
    )
}

/// Removes the DVR password from text that may contain the RTSP URL, such as
/// ffmpeg error messages.
pub fn redact(text: &str, cfg: &Config) -> String {
    let mut out = text.replace(
        &format!(
            "{}:{}@",
            percent_encode(&cfg.dvr_user),
            percent_encode(&cfg.dvr_pass)
        ),
        "***@",
    );
    // A very short password would match unrelated text; the URL form above covers it.
    if cfg.dvr_pass.len() >= 4 {
        out = out.replace(&cfg.dvr_pass, "***");
    }
    out
}

/// What ffmpeg said, fit for the log: without the DVR password, and on one line, since
/// some of it was sent by the DVR.
pub fn loggable(text: &str, cfg: &Config) -> String {
    one_line(&redact(text, cfg))
}

/// Copies ffmpeg's stderr to the log line by line, prefixed, and made fit for it by
/// `clean`. Reads until ffmpeg closes it, so ffmpeg never fails writing to a closed pipe.
/// Ends with the last few lines.
pub fn log_stderr(
    stderr: impl AsyncRead + Unpin + Send + 'static,
    prefix: String,
    clean: impl Fn(&str) -> String + Send + 'static,
) -> JoinHandle<String> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        let mut last = VecDeque::new();
        while matches!(reader.read_until(b'\n', &mut line).await, Ok(n) if n > 0) {
            let text = String::from_utf8_lossy(&line);
            let text = clean(text.trim_end());
            eprintln!("{prefix}: ffmpeg: {text}");
            last.push_back(text);
            if last.len() > 3 {
                last.pop_front();
            }
            line.clear();
        }
        Vec::from(last).join("; ")
    })
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub async fn ws_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cam): Path<u32>,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some((token, _)) = auth::current_device(&state, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !state.cfg.cameras.contains(&cam) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let quality = query
        .get("q")
        .and_then(|q| Quality::parse(q))
        .unwrap_or(state.cfg.default_quality);
    // Viewers only ever send control frames.
    let ws = ws.max_message_size(4096).max_frame_size(4096);
    ws.on_upgrade(move |socket| relay(state, token, cam, quality, socket))
}

/// Relays the camera's shared fragmented-MP4 feed to the browser, which plays
/// it with Media Source Extensions. See `feed.rs`.
async fn relay(state: AppState, token: String, cam: u32, quality: Quality, socket: WebSocket) {
    let label = quality.label();
    let started = Instant::now();
    let Some(mut sub) = state.feeds.join(cam, quality, &id_of(&token)) else {
        eprintln!("camera {cam} ({label}): viewer refused; too many are watching");
        return;
    };
    let shared = if sub.shared { ", shared stream" } else { "" };
    eprintln!("camera {cam}: viewer connected ({label}{shared})");

    let (mut sink, mut incoming) = socket.split();
    let mut sent: u64 = 0;
    let mut deliver = async |bytes: Bytes| -> Result<(), &'static str> {
        if sent == 0 {
            eprintln!(
                "camera {cam} ({label}): first video byte after {} ms{shared}",
                started.elapsed().as_millis()
            );
        }
        sent += bytes.len() as u64;
        match tokio::time::timeout(SEND_TIMEOUT, sink.send(Message::Binary(bytes))).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("browser connection dropped"),
            Err(_) => Err("browser stopped receiving for 10 s"),
        }
    };

    let play = async {
        // A viewer must start at a keyframe; until one arrives, fragments are skipped.
        let mut waiting_for_key = !sub.has_keyframe;
        for bytes in std::mem::take(&mut sub.backlog) {
            if let Err(e) = deliver(bytes).await {
                return e;
            }
        }
        loop {
            tokio::select! {
                chunk = sub.rx.recv() => match chunk {
                    Ok(chunk) => {
                        if waiting_for_key && !chunk.key {
                            continue;
                        }
                        waiting_for_key = false;
                        if let Err(e) = deliver(chunk.bytes).await {
                            return e;
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        eprintln!("camera {cam} ({label}): viewer fell {n} fragments behind; skipping to the next keyframe");
                        waiting_for_key = true;
                    }
                    Err(RecvError::Closed) => return "stream stopped",
                },
                msg = incoming.next() => match msg {
                    Some(Ok(Message::Close(_))) | None => return "browser closed",
                    Some(Err(_)) => return "browser connection error",
                    _ => {}
                },
            }
        }
    };
    // Signing a device out interrupts even a send that is in progress.
    let (reason, signed_out) = tokio::select! {
        () = state.devices.signed_out(&token) => ("signed out", true),
        reason = play => (reason, false),
    };
    if signed_out {
        let close = Message::Close(Some(CloseFrame {
            code: CLOSE_SIGNED_OUT,
            reason: "signed out".into(),
        }));
        let _ = tokio::time::timeout(Duration::from_secs(1), sink.send(close)).await;
    }
    drop(sub);
    eprintln!(
        "camera {cam} ({label}): viewer disconnected after {:.0}s, {} KB sent: {reason}",
        started.elapsed().as_secs_f64(),
        sent / 1024
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(user: &str, pass: &str) -> Config {
        Config::from_lookup(|k| match k {
            "DVR_HOST" => Some("10.0.0.9".into()),
            "DVR_USER" => Some(user.into()),
            "DVR_PASS" => Some(pass.into()),
            _ => None,
        })
    }

    #[test]
    fn rtsp_url_percent_encodes_credentials() {
        let c = cfg("ad min", "p@ss:w/rd%");
        assert_eq!(
            rtsp_url(&c, 2, Quality::Sub),
            "rtsp://ad%20min:p%40ss%3Aw%2Frd%25@10.0.0.9:554/ch02/1"
        );
        assert_eq!(
            rtsp_url(&cfg("admin", "x"), 12, Quality::Main),
            "rtsp://admin:x@10.0.0.9:554/ch12/0"
        );
    }

    #[test]
    fn redact_removes_password() {
        let c = cfg("admin", "p@ss:word");
        let msg = format!("{}: Connection refused", rtsp_url(&c, 1, Quality::Main));
        assert_eq!(
            redact(&msg, &c),
            "rtsp://***@10.0.0.9:554/ch01/0: Connection refused"
        );
        assert_eq!(redact("bad p@ss:word here", &c), "bad *** here");
    }

    #[tokio::test]
    async fn what_ffmpeg_says_is_made_fit_for_the_log() {
        let c = cfg("admin", "p@ss:word");
        let url = rtsp_url(&c, 1, Quality::Main);
        let said = format!("first\n{url}: \u{1b}[2Jgone\rforged\u{202e}\n");
        let clean = move |text: &str| loggable(text, &c);
        let last = log_stderr(std::io::Cursor::new(said), "test".into(), clean);
        assert_eq!(
            last.await.unwrap(),
            "first; rtsp://***@10.0.0.9:554/ch01/0:  [2Jgone forged "
        );
    }

    #[test]
    fn redact_leaves_text_alone_for_short_passwords() {
        let c = cfg("admin", "a1");
        assert_eq!(
            redact("rtsp://admin:a1@h/x: a1 failed", &c),
            "rtsp://***@h/x: a1 failed"
        );
    }
}
